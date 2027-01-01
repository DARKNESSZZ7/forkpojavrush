//! The action queue in the queue file: work for the server, in order per Message.
//!
//! A new action merges with the unsent jobs of its Message, so the server gets the net
//! change and no job names a Message by an id that an earlier job changes:
//! - flags + flags: one flag change (the later one wins per flag);
//! - move + move: the net move (nothing, when it cancels out);
//! - move + trash: only the trash (flag jobs stay in front);
//! - flags after a move or trash: done before them, while the old `remote_id` is still good;
//! - a permanent delete merges with nothing: it waits for the jobs in front of it, and no later
//!   job goes ahead of it.
//!
//! An IMAP move can give the Message a new `remote_id`. When the source says which, the later
//! jobs take it ([`Queue::rename`]). When it cannot (no COPYUID), they are held
//! ([`Queue::hold`]) and the engine syncs at once. At the end of that sync run, they go on only
//! with the one new Message that has the same Message-ID and is in the move's destination
//! Folder ([`Queue::release`]); with none or several, they are dropped and reported
//! ([`Queue::drop_held`]). While that Folder does not open, they wait.
//!
//! A job that the server took and whose end this file cannot save (a full disk) stays `sending`.
//! In this run it never goes out again: each batch tries to save its end ([`Taken`]). A job whose
//! try ended without a known end counts as one that the server failed.
//!
//! A job that the server fails without a reason to wait for the whole account (an IMAP
//! `[SERVERBUG]`, a 5xx without `Retry-After`) waits on its own: each such error counts, the
//! job waits longer after each ([`wait_after`]), and after [`MAX_ATTEMPTS`] it is `failed`
//! until the person retries or discards it. Offline tries do not count.
//!
//! Jobs that make the same change of different Messages go to the source in one call
//! ([`Queue::claim_group`]). A server error that the whole group gets counts for none of them.
//!
//! Order: a job waits while an earlier job of the same Message is in the queue (in any state,
//! also `failed`), because each job names the Message by the `remote_id` that the jobs before
//! it leave, and a later flag or move must not overtake an earlier one. Sent copies (no
//! Message) keep their order among themselves, so the Sent folder gets them in the order they
//! were sent. Jobs of other Messages go on: a provider applies each job to one Message, so
//! their order does not change what the server has at the end, and one Message that the server
//! cannot change does not stop the account's other changes.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use hyperbox_core::contract::model::{AccountId, Flags};
use hyperbox_core::contract::source::Action;
use hyperbox_core::contract::{Error, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::account::SMALL_GROUP;
use crate::delta;
use crate::edits::AfterMove;
use crate::progress::{self, Ended};
use crate::queue::{Db, Queue, json, parse};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Job {
    /// A user action, already done in the store.
    Apply(Action),
    /// The Sent copy of a Message whose source keeps none (IMAP). The bytes are in the row.
    Append { folder: String, flags: Flags },
    /// Never sent: the server moved the Message to `folder` and did not say its new
    /// `remote_id`. While this marker is there, the Message's jobs are held. `found`: a page showed
    /// the Message, and the marker has its new id ([`Queue::found_held`]).
    Moved {
        folder: Option<String>,
        #[serde(default)]
        found: bool,
    },
}

impl Job {
    /// Whether `other` makes the same change of another Message, so both can go in one call.
    fn joins(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Apply(a), Self::Apply(b)) => same_change(a, b),
            _ => false,
        }
    }
}

/// Whether two actions differ only in their Message.
pub(crate) fn same_change(a: &Action, b: &Action) -> bool {
    match (a, b) {
        (Action::SetFlags { changes: a, .. }, Action::SetFlags { changes: b, .. }) => a == b,
        (
            Action::Move { add, remove, .. },
            Action::Move {
                add: to,
                remove: from,
                ..
            },
        ) => add == to && remove == from,
        (Action::Trash { .. }, Action::Trash { .. })
        | (Action::Delete { .. }, Action::Delete { .. }) => true,
        _ => false,
    }
}

/// The Message a job is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub remote_id: String,
    /// The Message-ID header, to find the Message again after a move.
    pub header: Option<String>,
    /// The large change that the job belongs to ([`crate::progress`]).
    pub change: Option<i64>,
}

/// A hold: the moved Message's old `remote_id`, its Message-ID header and the move's
/// destination Folder (a `remote_id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    pub id: i64,
    pub remote_id: String,
    pub header: Option<String>,
    pub folder: Option<String>,
    /// `remote_id` is the new one already.
    pub found: bool,
}

/// Server errors that a job gets before it is `failed`. With [`wait_after`], 20 to 40 minutes of
/// tries.
pub const MAX_ATTEMPTS: u32 = 10;
/// As the account's back-off (`hyperbox_net::Backoff`): a lost answer is sent again soon.
const FIRST_WAIT: Duration = Duration::from_secs(5);
const MAX_WAIT: Duration = Duration::from_secs(60 * 60);

/// The wait after a job's `attempts`-th server error: 5 s doubled per error, up to an hour.
/// Half of it is random, so the jobs that failed together do not come back together.
pub fn wait_after(attempts: u32) -> Duration {
    let wait = FIRST_WAIT
        .saturating_mul(1 << attempts.saturating_sub(1).min(16))
        .min(MAX_WAIT);
    let half = wait.as_millis() as u64 / 2;
    Duration::from_millis(half + fastrand::u64(0..=half))
}

/// A queued job that may go: no earlier job of the same Message is in the queue, and for a
/// Sent copy no earlier Sent copy (module doc). `?1` is the account.
///
/// `IS` also compares two NULLs, and unlike an `OR` for them it lets SQLite look the Message up
/// in `actions_by_message`. The queue can hold thousands of jobs, and this runs for each.
const READY: &str = "a.account = ?1 AND a.state = 'queued' AND NOT EXISTS (
    SELECT 1 FROM actions b
    WHERE b.account = a.account AND b.remote_id IS a.remote_id AND b.id < a.id)";

/// For a group, [`Queue::claim_group`] looks at this many times its size of the waiting jobs.
const LOOK: usize = 4;

/// The small changes of an Account, at most [`SMALL_GROUP`]: they came after the jobs that the
/// first claim saw. When more wait, they are a large change too, and all go in the order of the
/// queue.
#[derive(Debug)]
pub(crate) struct Small {
    /// The newest job that a claim saw.
    seen: i64,
    ids: Vec<i64>,
}

impl Small {
    /// All the jobs of now wait in the order of the queue.
    fn from_now(conn: &Connection) -> Result<Self> {
        let seen = conn
            .query_row("SELECT coalesce(max(id), 0) FROM actions", [], |r| r.get(0))
            .db()?;
        Ok(Self {
            seen,
            ids: Vec::new(),
        })
    }

    /// Adds the jobs since the last look, when they are few, and forgets those that ended.
    fn look(&mut self, conn: &Connection, account: AccountId) -> Result<()> {
        let ids = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> Result<Vec<i64>> {
            conn.prepare_cached(sql)
                .db()?
                .query_map(params, |r| r.get(0))
                .db()?
                .collect::<rusqlite::Result<_>>()
                .db()
        };
        if !self.ids.is_empty() {
            self.ids = ids(
                "SELECT a.id FROM json_each(?) j CROSS JOIN actions a ON a.id = j.value",
                &[&json(&self.ids)?],
            )?;
        }
        let new = ids(
            "SELECT id FROM actions WHERE account = ? AND state = 'queued' AND id > ?
             ORDER BY id LIMIT ?",
            &[&account.0, &self.seen, &(SMALL_GROUP as i64 + 1)],
        )?;
        let Some(&last) = new.last() else {
            return Ok(());
        };
        if self.ids.len() + new.len() <= SMALL_GROUP {
            self.seen = last;
            self.ids.extend(new);
        } else {
            *self = Self::from_now(conn)?;
        }
        Ok(())
    }
}

/// A job that failed for good, for the person to retry or discard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedJob {
    pub id: i64,
    pub account: AccountId,
    /// `None`: the Sent copy of a sent Message.
    pub action: Option<Action>,
    pub error: Error,
}

/// A job taken for sending.
#[derive(Clone)]
pub struct Queued {
    pub id: i64,
    pub job: Job,
    pub raw: Vec<u8>,
    pub header: Option<String>,
}

/// A change that the server took, and what is left to save of it.
#[derive(Clone)]
pub(crate) struct Taken {
    pub account: AccountId,
    /// Without its bytes.
    pub job: Queued,
    pub after: Option<AfterMove>,
}

impl Queue {
    /// The Account's changes that wait for their end to be saved.
    pub(crate) fn taken(&self, account: AccountId) -> Vec<i64> {
        let of_account = self.taken.values().filter(|t| t.account == account);
        let mut ids: Vec<i64> = of_account.map(|t| t.job.id).collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn has_job(&self, id: i64) -> Result<bool> {
        self.conn
            .prepare_cached("SELECT 1 FROM actions WHERE id = ?")
            .db()?
            .exists([id])
            .db()
    }

    /// The Account's jobs that are `sending` while its loop sends none, and that no server is known
    /// to have taken: what became of the last try could not be saved. Such a try counts as a server
    /// error, so the job waits, and it is `failed` in the end. Of a group no job counts it: they
    /// only wait. Returns the jobs that are `failed` now, without the permanent deletes
    /// ([`Self::stuck_deletes`]).
    pub(crate) fn count_cut_jobs(
        &mut self,
        account: AccountId,
        now_ms: i64,
        error: &Error,
    ) -> Result<usize> {
        let mut cut: Vec<(i64, bool)> = self
            .conn
            .prepare_cached(&format!(
                "SELECT id, {} FROM actions WHERE account = ? AND state = 'sending'",
                crate::deletes::JOBS
            ))
            .db()?
            .query_map([account.0], |r| Ok((r.get(0)?, r.get(1)?)))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        cut.retain(|(id, _)| !self.taken.contains_key(id));
        if cut.len() > 1 {
            let ids: Vec<i64> = cut.iter().map(|(id, _)| *id).collect();
            let next_at = now_ms + wait_after(1).as_millis() as i64;
            self.retry_jobs(&ids, next_at, error)?;
            return Ok(0);
        }
        let mut failed = 0;
        for (id, delete) in cut {
            failed += usize::from(self.count_failure(id, now_ms, error)? && !delete);
        }
        Ok(failed)
    }

    /// Adds the action for one Message (merged with its unsent jobs) and runs `then`, the local
    /// change, in one transaction of this file: when `then` fails, the queue stays as it was.
    #[cfg(test)]
    pub fn push_action(
        &mut self,
        account: AccountId,
        target: &Target,
        action: Action,
        then: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let tx = self.conn.transaction().db()?;
        add_action(&tx, account, target, action)?;
        then()?;
        tx.commit().db()
    }

    /// The Account's oldest job that may go at `now_ms` (module doc), now `sending`.
    #[cfg(test)]
    pub fn claim_job(&mut self, account: AccountId, now_ms: i64) -> Result<Option<Queued>> {
        Ok(self.claim_group(account, now_ms, 1)?.pop())
    }

    /// The Account's oldest job that may go at `now_ms` (module doc), and the next jobs that make
    /// the same change of other Messages: at most `limit` jobs, now `sending`. A job that the
    /// server failed before goes alone.
    ///
    /// The oldest of the small changes goes first ([`Small`]): the person waits for it, and not
    /// for each part of a large change.
    ///
    /// It looks at a few times `limit` of the waiting jobs, not at all of them: the queue can hold
    /// thousands.
    pub fn claim_group(
        &mut self,
        account: AccountId,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<Queued>> {
        let tx = self.conn.transaction().db()?;
        let small = match self.small.entry(account) {
            Entry::Occupied(small) => {
                let small = small.into_mut();
                small.look(&tx, account)?;
                small
            }
            Entry::Vacant(entry) => entry.insert(Small::from_now(&tx)?),
        };
        let columns = "a.id, a.job, a.raw, a.header, a.attempts";
        let row = |r: &rusqlite::Row| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<Vec<u8>>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, u32>(4)?,
            ))
        };
        let mut first = None;
        let mut limit = limit;
        if !small.ids.is_empty() {
            // CROSS JOIN: SQLite reads only these jobs, not all that wait.
            first = tx
                .prepare_cached(&format!(
                    "SELECT {columns} FROM json_each(?3) j CROSS JOIN actions a ON a.id = j.value
                     WHERE {READY} AND a.next_at <= ?2 ORDER BY a.id LIMIT 1"
                ))
                .db()?
                .query_row(params![account.0, now_ms, json(&small.ids)?], row)
                .optional()
                .db()?;
            if first.is_some() {
                limit = limit.min(SMALL_GROUP);
            }
        }
        if first.is_none() {
            first = tx
                .prepare_cached(&format!(
                    "SELECT {columns} FROM actions a
                     WHERE {READY} AND a.next_at <= ?2 ORDER BY a.id LIMIT 1"
                ))
                .db()?
                .query_row(params![account.0, now_ms], row)
                .optional()
                .db()?;
        }
        let Some((id, job, raw, header, attempts)) = first else {
            return Ok(Vec::new());
        };
        let mut group = vec![Queued {
            id,
            job: parse(&job)?,
            raw: raw.unwrap_or_default(),
            header,
        }];
        if attempts == 0 && limit > 1 {
            let mut near = tx
                .prepare_cached(&format!(
                    "SELECT a.id, a.job, a.header FROM (
                         SELECT id, account, remote_id, state, job, header, next_at, attempts
                         FROM actions WHERE account = ?1 AND state = 'queued' AND id > ?3
                         ORDER BY id LIMIT ?4) a
                     WHERE {READY} AND a.next_at <= ?2 AND a.attempts = 0 ORDER BY a.id"
                ))
                .db()?;
            let look = i64::try_from(limit.saturating_mul(LOOK)).unwrap_or(i64::MAX);
            let mut rows = near.query(params![account.0, now_ms, id, look]).db()?;
            while group.len() < limit
                && let Some(row) = rows.next().db()?
            {
                let job: Job = parse(&row.get::<_, String>(1).db()?)?;
                if group[0].job.joins(&job) {
                    group.push(Queued {
                        id: row.get(0).db()?,
                        job,
                        raw: Vec::new(),
                        header: row.get(2).db()?,
                    });
                }
            }
        }
        let ids: Vec<i64> = group.iter().map(|job| job.id).collect();
        tx.execute(
            "UPDATE actions SET state = 'sending' WHERE id IN (SELECT value FROM json_each(?))",
            [json(&ids)?],
        )
        .db()?;
        tx.commit().db()?;
        Ok(group)
    }

    /// Jobs that wait for the account (offline, sign-in, a server that asked to wait), not for
    /// themselves: they go again at `next_at_ms` and their count stays.
    pub fn retry_jobs(&self, ids: &[i64], next_at_ms: i64, error: &Error) -> Result<()> {
        let (kind, text) = stored(error);
        self.conn
            .execute(
                "UPDATE actions SET state = 'queued', next_at = ?,
                     error_kind = coalesce(?, error_kind), error = coalesce(?, error)
                 WHERE id IN (SELECT value FROM json_each(?))",
                params![next_at_ms, kind, text, json(&ids)?],
            )
            .db()
            .map(drop)
    }

    /// The server failed this job: one more error counts. Below [`MAX_ATTEMPTS`] it waits
    /// ([`wait_after`]) and goes again; then it is `failed`. True when it is `failed` now.
    pub fn count_failure(&mut self, id: i64, now_ms: i64, error: &Error) -> Result<bool> {
        let tx = self.conn.transaction().db()?;
        let attempts: u32 = tx
            .query_row(
                "UPDATE actions SET attempts = attempts + 1 WHERE id = ? RETURNING attempts",
                [id],
                |r| r.get(0),
            )
            .db()?;
        let failed = attempts >= MAX_ATTEMPTS;
        let next_at = now_ms + wait_after(attempts).as_millis() as i64;
        let (kind, text) = stored(error);
        if failed {
            // Only the person can try it again: the large change does not wait for it.
            let change = tx
                .query_row("SELECT change FROM actions WHERE id = ?", [id], |r| {
                    r.get(0)
                })
                .db()?;
            progress::count(&tx, change, Ended::Refused)?;
            tx.execute("UPDATE actions SET change = NULL WHERE id = ?", [id])
                .db()?;
        }
        tx.execute(
            "UPDATE actions SET state = ?, next_at = ?, error_kind = ?, error = ? WHERE id = ?",
            params![
                if failed { "failed" } else { "queued" },
                next_at,
                kind,
                text,
                id
            ],
        )
        .db()?;
        tx.commit().db()?;
        Ok(failed)
    }

    /// When the Account's next job may go (Unix milliseconds), for the loop's wait. Most jobs have
    /// no wait of their own (0, the smallest time): the first one of them ends the search.
    pub fn next_job_due(&self, account: AccountId) -> Result<Option<i64>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT coalesce(
                         (SELECT a.next_at FROM actions a WHERE {READY} AND a.next_at = 0 LIMIT 1),
                         (SELECT min(a.next_at) FROM actions a WHERE {READY}))"
                ),
                [account.0],
                |r| r.get(0),
            )
            .db()
    }

    /// The Account's `failed` jobs, in queue order.
    pub fn failed_jobs(&self, account: AccountId) -> Result<Vec<FailedJob>> {
        let rows: Vec<(i64, String, Option<String>, Option<String>)> = self
            .conn
            .prepare_cached(
                "SELECT id, job, error_kind, error FROM actions
                 WHERE account = ? AND state = 'failed' ORDER BY id",
            )
            .db()?
            .query_map([account.0], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        rows.into_iter()
            .map(|(id, job, kind, text)| {
                Ok(FailedJob {
                    id,
                    account,
                    action: match parse(&job)? {
                        Job::Apply(action) => Some(action),
                        _ => None,
                    },
                    error: restored(kind.as_deref(), text.unwrap_or_default()),
                })
            })
            .collect()
    }

    /// The Account's permanent deletes that are `failed`, or that wait behind a `failed` job of
    /// their Message, with the error of that job: none of them goes out on its own any more.
    ///
    /// `CROSS JOIN` makes SQLite start from the failed jobs, which are few.
    pub(crate) fn stuck_deletes(&self, account: AccountId) -> Result<Vec<(Queued, Error)>> {
        type Row = (i64, String, Option<String>, Option<String>, Option<String>);
        let rows: Vec<Row> = self
            .conn
            .prepare_cached(&format!(
                "SELECT d.id, d.job, d.header, f.error_kind, f.error FROM actions f
                 CROSS JOIN actions d ON d.account = f.account AND d.remote_id = f.remote_id
                     AND d.id >= f.id AND d.{}
                 WHERE f.account = ? AND f.state = 'failed' GROUP BY d.id ORDER BY d.id",
                crate::deletes::JOBS
            ))
            .db()?
            .query_map([account.0], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        rows.into_iter()
            .map(|(id, job, header, kind, text)| {
                let job = Queued {
                    id,
                    job: parse(&job)?,
                    raw: Vec::new(),
                    header,
                };
                Ok((job, restored(kind.as_deref(), text.unwrap_or_default())))
            })
            .collect()
    }

    /// The person retries a `failed` job: it goes once more at once, and a server error makes
    /// it `failed` again. Returns its Account; `NotFound` when it is not `failed`.
    pub fn retry_failed(&self, id: i64) -> Result<AccountId> {
        self.conn
            .query_row(
                "UPDATE actions SET state = 'queued', next_at = 0, attempts = ?
                 WHERE id = ? AND state = 'failed' RETURNING account",
                params![MAX_ATTEMPTS - 1, id],
                |r| r.get(0),
            )
            .optional()
            .db()?
            .map(AccountId)
            .ok_or_else(|| Error::NotFound(format!("no failed change {id}")))
    }

    /// A `failed` job, to discard it ([`Queue::settle_action`]). `NotFound` when it is not
    /// `failed`.
    pub fn failed_job(&self, id: i64) -> Result<(AccountId, Queued)> {
        let (account, job, raw, header) = self
            .conn
            .query_row(
                "SELECT account, job, raw, header FROM actions WHERE id = ? AND state = 'failed'",
                [id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<Vec<u8>>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()
            .db()?
            .ok_or_else(|| Error::NotFound(format!("no failed change {id}")))?;
        Ok((
            AccountId(account),
            Queued {
                id,
                job: parse(&job)?,
                raw: raw.unwrap_or_default(),
                header,
            },
        ))
    }

    #[cfg(test)]
    pub fn finish_job(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM actions WHERE id = ?", [id])
            .db()
            .map(drop)
    }

    /// The server gave the Message the `remote_id` `new`: its later jobs use it.
    pub fn rename(&mut self, account: AccountId, old: &str, new: &str) -> Result<()> {
        let tx = self.conn.transaction().db()?;
        let deletes = rename_jobs(&tx, account, old, new)?;
        tx.commit().db()?;
        self.deletes_pending |= deletes;
        Ok(())
    }

    /// [`hold_jobs`] for the end of a move, in a transaction of its own.
    #[cfg(test)]
    pub fn hold(
        &mut self,
        account: AccountId,
        remote_id: &str,
        header: Option<&str>,
        folder: Option<String>,
    ) -> Result<()> {
        let tx = self.conn.transaction().db()?;
        hold_jobs(&tx, account, remote_id, header, folder)?;
        crate::edits::clear(&tx, account, remote_id)?;
        tx.commit().db()?;
        self.deletes_pending = true;
        Ok(())
    }

    /// The Account's holds. A sync run reads them when it starts and decides only these: a
    /// hold made during the run waits for the next one.
    pub fn markers(&self, account: AccountId) -> Result<Vec<Marker>> {
        self.read_markers("account = ?1", params![account.0])
    }

    /// The Account's holds of Messages with one of these Message-ID headers.
    pub fn markers_of(&self, account: AccountId, headers: &[&str]) -> Result<Vec<Marker>> {
        self.read_markers(
            "account = ?1 AND header IN (SELECT value FROM json_each(?2))",
            params![account.0, json(&headers)?],
        )
    }

    fn read_markers(&self, which: &str, params: impl rusqlite::Params) -> Result<Vec<Marker>> {
        let rows: Vec<(i64, String, Option<String>, String)> = self
            .conn
            .prepare_cached(&format!(
                "SELECT id, remote_id, header, job FROM actions
                 WHERE {which} AND state = 'held' AND job LIKE '{{\"Moved\":%'
                 ORDER BY id"
            ))
            .db()?
            .query_map(params, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        rows.into_iter()
            .map(|(id, remote_id, header, job)| match parse(&job)? {
                Job::Moved { folder, found } => Ok(Marker {
                    id,
                    remote_id,
                    header,
                    folder,
                    found,
                }),
                other => Err(Error::Storage(format!("not a marker: {other:?}"))),
            })
            .collect()
    }

    /// The moved Message was found as `new`: its held jobs go on with that id. Returns them.
    pub fn release(
        &mut self,
        account: AccountId,
        marker: &Marker,
        new: &str,
    ) -> Result<Vec<Action>> {
        let tx = self.conn.transaction().db()?;
        let (moved, deletes) = release(&tx, account, marker, new)?;
        tx.commit().db()?;
        self.deletes_pending |= deletes;
        Ok(moved)
    }

    /// [`Queue::release`] of Messages that pages gave their new id, in one transaction: a change
    /// of a whole Folder can hold thousands.
    pub fn release_found(&mut self, account: AccountId, markers: &[&Marker]) -> Result<()> {
        if markers.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction().db()?;
        let mut deletes = false;
        for marker in markers {
            deletes |= release(&tx, account, marker, &marker.remote_id)?.1;
        }
        tx.commit().db()?;
        self.deletes_pending |= deletes;
        Ok(())
    }

    /// The moved Message was not found for sure: its held jobs are dropped and returned. `gone`: the
    /// server has no such Message any more.
    pub fn drop_held(
        &mut self,
        account: AccountId,
        marker: &Marker,
        gone: bool,
    ) -> Result<Vec<Action>> {
        let ended = if gone { Ended::Done } else { Ended::Refused };
        let tx = self.conn.transaction().db()?;
        tx.execute("DELETE FROM actions WHERE id = ?", [marker.id])
            .db()?;
        let mut dropped = Vec::new();
        for (id, job) in rows(&tx, account, &marker.remote_id, &["held"])? {
            end(&tx, id, ended)?;
            if let Job::Apply(action) = job {
                dropped.push(action);
            }
        }
        let ended = crate::deletes::forget(&tx, account, &marker.remote_id)?;
        crate::edits::prune(&tx, account, &marker.remote_id)?;
        tx.commit().db()?;
        self.deletes_pending |= ended;
        Ok(dropped)
    }

    /// The actions of these Messages not yet done on the server, per Message, in order.
    pub fn pending_actions(
        &self,
        account: AccountId,
        remotes: &[&str],
    ) -> Result<HashMap<String, Vec<Action>>> {
        let rows: Vec<(String, String)> = self
            .conn
            .prepare_cached(
                "SELECT remote_id, job FROM actions
                 WHERE account = ? AND remote_id IN (SELECT value FROM json_each(?))
                 ORDER BY id",
            )
            .db()?
            .query_map(params![account.0, json(&remotes)?], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        let mut pending: HashMap<String, Vec<Action>> = HashMap::new();
        for (remote_id, job) in rows {
            if let Job::Apply(action) = parse(&job)? {
                pending.entry(remote_id).or_default().push(action);
            }
        }
        Ok(pending)
    }

    /// Those of these Messages with a change on its way: the server perhaps has it already.
    pub fn sending(&self, account: AccountId, remotes: &[&str]) -> Result<HashSet<String>> {
        self.conn
            .prepare_cached(
                "SELECT DISTINCT remote_id FROM actions
                 WHERE account = ? AND state = 'sending'
                 AND remote_id IN (SELECT value FROM json_each(?))",
            )
            .db()?
            .query_map(params![account.0, json(&remotes)?], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
    }

    /// Those of these Messages with any job not yet done (held ones too).
    pub fn pending(&self, account: AccountId, remotes: &[String]) -> Result<HashSet<String>> {
        self.conn
            .prepare_cached(
                "SELECT DISTINCT remote_id FROM actions
                 WHERE account = ? AND remote_id IN (SELECT value FROM json_each(?))",
            )
            .db()?
            .query_map(params![account.0, json(&remotes)?], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
    }
}

/// The server answered a job: it leaves the queue, and its large change counts it.
pub(crate) fn end(conn: &Connection, id: i64, ended: Ended) -> Result<()> {
    let change: Option<Option<i64>> = conn
        .prepare_cached("DELETE FROM actions WHERE id = ? RETURNING change")
        .db()?
        .query_row([id], |r| r.get(0))
        .optional()
        .db()?;
    progress::count(conn, change.flatten(), ended)
}

/// The server has no such Message any more: every job of it is done.
pub(crate) fn end_all(conn: &Connection, account: AccountId, remote: &str) -> Result<()> {
    let ids: Vec<i64> = conn
        .prepare_cached("SELECT id FROM actions WHERE account = ? AND remote_id = ?")
        .db()?
        .query_map(params![account.0, remote], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    ids.into_iter()
        .try_for_each(|id| end(conn, id, Ended::Done))
}

/// The Message-ID of a Message that the store did not have when its jobs were queued.
pub(crate) fn name(
    conn: &Connection,
    account: AccountId,
    remote: &str,
    header: &str,
) -> Result<()> {
    conn.prepare_cached(
        "UPDATE actions SET header = ? WHERE account = ? AND remote_id = ? AND header IS NULL",
    )
    .db()?
    .execute(params![header, account.0, remote])
    .db()
    .map(drop)
}

pub fn message_actions(
    conn: &Connection,
    account: AccountId,
    remotes: &[&str],
) -> Result<Vec<Action>> {
    let mut pending = Vec::new();
    for remote in remotes {
        pending.extend(rows(
            conn,
            account,
            remote,
            &["queued", "held", "sending", "failed"],
        )?);
    }
    pending.sort_by_key(|(id, _)| *id);
    Ok(pending
        .into_iter()
        .filter_map(|(_, job)| match job {
            Job::Apply(action) => Some(action),
            _ => None,
        })
        .collect())
}

/// Adds the action for one Message, merged with the Message's unsent jobs (module doc). A job of a
/// large change that merges with a small one still counts for the large one, and with another large
/// one for the newer.
pub fn add_action(
    conn: &Connection,
    account: AccountId,
    target: &Target,
    action: Action,
) -> Result<()> {
    let all = rows(
        conn,
        account,
        &target.remote_id,
        &["queued", "held", "failed"],
    )?;
    let state = if all.iter().any(|(_, job)| matches!(job, Job::Moved { .. })) {
        "held"
    } else {
        "queued"
    };
    // A new action on the Message is the person's retry of its waiting and failed jobs: they
    // merge with it as unsent jobs, and start their count again. (The merge below also moves
    // jobs from row to row, so a count could not stay with its job.)
    conn.prepare_cached(
        "UPDATE actions SET attempts = 0, next_at = 0, error_kind = NULL, error = NULL,
             state = CASE state WHEN 'failed' THEN ? ELSE state END
         WHERE account = ? AND remote_id = ? AND state IN ('queued', 'held', 'failed')",
    )
    .db()?
    .execute(params![state, account.0, target.remote_id])
    .db()?;
    let mut unsent: Vec<(i64, Action)> = all
        .into_iter()
        .filter_map(|(id, job)| match job {
            Job::Apply(action) => Some((id, action)),
            _ => None,
        })
        .collect();
    let is_delete = |(_, action): &(i64, Action)| matches!(action, Action::Delete { .. });
    if let Some(last) = unsent.iter().rposition(is_delete) {
        unsent.drain(..=last);
    }
    let add = |action: Action| {
        insert(conn, account, Some(target), &Job::Apply(action), &[], state).map(drop)
    };
    match action {
        Action::Trash { .. } => {
            // Flag jobs stay: they are in front, while the old remote_id is still good.
            for (id, _) in unsent
                .iter()
                .filter(|(_, a)| !matches!(a, Action::SetFlags { .. }))
            {
                conn.execute("DELETE FROM actions WHERE id = ?", [id])
                    .db()?;
            }
            add(action)
        }
        Action::SetFlags { changes, .. } => {
            // The last one: a job that was on its way when the next one came, and went back, is in
            // front of it.
            let flags = |(_, a): &&(i64, Action)| matches!(a, Action::SetFlags { .. });
            if let Some((
                id,
                Action::SetFlags {
                    changes: earlier,
                    remote_id,
                },
            )) = unsent.iter().rfind(flags)
            {
                let merged = Action::SetFlags {
                    remote_id: remote_id.clone(),
                    changes: delta::merge_changes(*earlier, changes),
                };
                return update(conn, *id, &merged, target.change);
            }
            // Ahead of the first move or trash, which can give the Message a new remote_id:
            // the jobs from there on move one row later.
            let mut actions: Vec<Action> = unsent.iter().map(|(_, a)| a.clone()).collect();
            let Some(last) = actions.last().cloned() else {
                return add(action);
            };
            let new_row = insert(conn, account, Some(target), &Job::Apply(last), &[], state)?;
            actions.insert(0, action);
            let ids: Vec<i64> = (unsent.iter().map(|(id, _)| *id))
                .chain([new_row])
                .collect();
            let mut change = target.change;
            for (id, action) in ids.into_iter().zip(&actions) {
                let moved = set_change(conn, id, change)?;
                update(conn, id, action, None)?;
                change = moved;
            }
            Ok(())
        }
        Action::Move {
            add: to,
            remove: from,
            remote_id,
        } => match unsent.last() {
            Some((id, Action::Move { add, remove, .. })) => {
                let (add, remove) = delta::merge_moves((add.clone(), remove.clone()), (to, from));
                if add.is_empty() && remove.is_empty() {
                    conn.execute("DELETE FROM actions WHERE id = ?", [id])
                        .db()
                        .map(drop)
                } else {
                    update(
                        conn,
                        *id,
                        &Action::Move {
                            remote_id,
                            add,
                            remove,
                        },
                        target.change,
                    )
                }
            }
            _ => add(Action::Move {
                remote_id,
                add: to,
                remove: from,
            }),
        },
        Action::Delete { .. } => add(action),
    }
}

/// The server gave the Message the `remote_id` `new`: its later jobs use it, and the journal has
/// no row of the old one any more. Returns whether its permanent delete goes on with the new id.
pub(crate) fn rename_jobs(
    conn: &Connection,
    account: AccountId,
    old: &str,
    new: &str,
) -> Result<bool> {
    for (id, job) in rows(conn, account, old, &["queued", "held", "failed"])? {
        let job = match job {
            Job::Apply(action) => Job::Apply(with_remote_id(action, new)),
            other => other,
        };
        conn.execute(
            "UPDATE actions SET remote_id = ?, job = ? WHERE id = ?",
            params![new, json(&job)?, id],
        )
        .db()?;
    }
    crate::edits::rename_base(conn, account, old, new)?;
    let deletes = crate::deletes::rename(conn, account, old, new)?;
    crate::edits::prune(conn, account, new)?;
    keep_in_full_sync(conn, account, new)?;
    crate::edits::clear(conn, account, old)?;
    Ok(deletes)
}

/// Holds the jobs of a Message whose `remote_id` is no longer known, behind a `Moved` marker
/// with the Folder to look in: an IMAP move that the source could not give a new `remote_id` for
/// (no COPYUID). It holds the Message's later jobs, and new jobs for the old id. The engine syncs
/// at once; the end of that sync run decides ([`Queue::markers`], [`Queue::release`],
/// [`Queue::drop_held`]).
pub(crate) fn hold_jobs(
    conn: &Connection,
    account: AccountId,
    remote_id: &str,
    header: Option<&str>,
    folder: Option<String>,
) -> Result<()> {
    conn.execute(
        "UPDATE actions SET state = 'held', header = coalesce(?, header)
         WHERE account = ? AND remote_id = ? AND state IN ('queued', 'sending')",
        params![header, account.0, remote_id],
    )
    .db()?;
    if let Some(folder) = &folder {
        crate::deletes::look_in(conn, account, remote_id, folder)?;
    }
    let marker = Target {
        remote_id: remote_id.into(),
        header: header.map(str::to_string),
        change: None,
    };
    insert(
        conn,
        account,
        Some(&marker),
        &Job::Moved {
            folder,
            found: false,
        },
        &[],
        "held",
    )
    .map(drop)
}

/// The held jobs of `marker` go on as jobs of `new`. Returns them, and whether a permanent delete
/// waits for the store.
fn release(
    conn: &Connection,
    account: AccountId,
    marker: &Marker,
    new: &str,
) -> Result<(Vec<Action>, bool)> {
    conn.execute("DELETE FROM actions WHERE id = ?", [marker.id])
        .db()?;
    let mut moved = Vec::new();
    for (id, job) in rows(conn, account, &marker.remote_id, &["held"])? {
        if let Job::Apply(action) = job {
            let action = with_remote_id(action, new);
            conn.execute(
                "UPDATE actions SET remote_id = ?, job = ?, state = 'queued' WHERE id = ?",
                params![new, json(&Job::Apply(action.clone()))?, id],
            )
            .db()?;
            moved.push(action);
        }
    }
    crate::edits::rename_base(conn, account, &marker.remote_id, new)?;
    let deletes = crate::deletes::rename(conn, account, &marker.remote_id, new)?;
    crate::edits::prune(conn, account, new)?;
    Ok((moved, deletes))
}

/// The `remote_id` of the marker is the new one from now on.
pub(crate) fn mark_found(conn: &Connection, marker: &Marker) -> Result<()> {
    let job = Job::Moved {
        folder: marker.folder.clone(),
        found: true,
    };
    conn.execute(
        "UPDATE actions SET job = ? WHERE id = ?",
        params![json(&job)?, marker.id],
    )
    .db()
    .map(drop)
}

pub fn insert(
    conn: &Connection,
    account: AccountId,
    target: Option<&Target>,
    job: &Job,
    raw: &[u8],
    state: &str,
) -> Result<i64> {
    conn.prepare_cached(
        "INSERT INTO actions (account, remote_id, header, job, raw, state, change)
         VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .db()?
    .query_row(
        params![
            account.0,
            target.map(|t| &t.remote_id),
            target.and_then(|t| t.header.as_ref()),
            json(job)?,
            (!raw.is_empty()).then_some(raw),
            state,
            target.and_then(|t| t.change)
        ],
        |r| r.get(0),
    )
    .db()
}

/// A full sync in progress counts the Message as seen, so its sweep keeps it. A move that kept the
/// `remote_id` needs this too: the sync may have read the destination before the move and the
/// origin after it, so no page gives the Message.
pub(crate) fn keep_in_full_sync(
    conn: &Connection,
    account: AccountId,
    remote_id: &str,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT OR IGNORE INTO seen (account, remote_id)
         SELECT account, ? FROM full_sync WHERE account = ?",
    )
    .db()?
    .execute(params![remote_id, account.0])
    .db()
    .map(drop)
}

/// `change`: the large change that the job belongs to now. `None`: the one from before.
fn update(conn: &Connection, id: i64, action: &Action, change: Option<i64>) -> Result<()> {
    conn.prepare_cached("UPDATE actions SET job = ?, change = coalesce(?, change) WHERE id = ?")
        .db()?
        .execute(params![json(&Job::Apply(action.clone()))?, change, id])
        .db()
        .map(drop)
}

/// Gives the row another large change, and returns the one from before.
fn set_change(conn: &Connection, id: i64, change: Option<i64>) -> Result<Option<i64>> {
    let before = conn
        .prepare_cached("SELECT change FROM actions WHERE id = ?")
        .db()?
        .query_row([id], |r| r.get(0))
        .db()?;
    conn.prepare_cached("UPDATE actions SET change = ? WHERE id = ?")
        .db()?
        .execute(params![change, id])
        .db()?;
    Ok(before)
}

/// The Message's jobs in these states, in order.
fn rows(
    conn: &Connection,
    account: AccountId,
    remote_id: &str,
    states: &[&str],
) -> Result<Vec<(i64, Job)>> {
    let rows: Vec<(i64, String, String)> = conn
        .prepare_cached(
            "SELECT id, job, state FROM actions WHERE account = ? AND remote_id = ? ORDER BY id",
        )
        .db()?
        .query_map(params![account.0, remote_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    rows.into_iter()
        .filter(|(_, _, state)| states.contains(&state.as_str()))
        .map(|(id, job, _)| Ok((id, parse(&job)?)))
        .collect()
}

/// The kind and text of an error that keeps a job, as the queue saves them.
fn stored(error: &Error) -> (Option<&'static str>, Option<&str>) {
    match error {
        Error::Offline(text) => (Some("offline"), Some(text)),
        Error::Server { message, .. } => (Some("server"), Some(message)),
        _ => (None, None),
    }
}

fn restored(kind: Option<&str>, text: String) -> Error {
    match kind {
        Some("offline") => Error::Offline(text),
        _ => Error::Server {
            message: text,
            retry_after: None,
        },
    }
}

fn with_remote_id(action: Action, new: &str) -> Action {
    let remote_id = new.to_string();
    match action {
        Action::SetFlags { changes, .. } => Action::SetFlags { remote_id, changes },
        Action::Move { add, remove, .. } => Action::Move {
            remote_id,
            add,
            remove,
        },
        Action::Trash { .. } => Action::Trash { remote_id },
        Action::Delete { .. } => Action::Delete { remote_id },
    }
}

#[cfg(test)]
mod tests {
    use hyperbox_core::contract::model::FlagChanges;

    use super::*;

    const A: AccountId = AccountId(1);

    fn queue() -> (tempfile::TempDir, Queue) {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(&dir.path().join("q.sqlite3")).unwrap();
        (dir, q)
    }

    fn target(id: &str) -> Target {
        Target {
            remote_id: id.into(),
            header: Some(format!("{id}@example.com")),
            change: None,
        }
    }

    fn push(q: &mut Queue, id: &str, action: Action) {
        q.push_action(A, &target(id), action, || Ok(())).unwrap();
    }

    fn flags(id: &str, seen: Option<bool>, starred: Option<bool>) -> Action {
        Action::SetFlags {
            remote_id: id.into(),
            changes: FlagChanges {
                seen,
                starred,
                answered: None,
            },
        }
    }

    fn star(id: &str, on: bool) -> Action {
        flags(id, None, Some(on))
    }

    fn seen(id: &str) -> Action {
        flags(id, Some(true), None)
    }

    fn mv(id: &str, add: &[&str], remove: &[&str]) -> Action {
        Action::Move {
            remote_id: id.into(),
            add: add.iter().map(|s| s.to_string()).collect(),
            remove: remove.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// A flag job goes in front of a move, and each job keeps its own large change.
    #[test]
    fn a_job_keeps_its_large_change_when_it_goes_back_a_row() {
        let (_dir, mut q) = queue();
        let mut add = |action: Action, change| {
            let target = Target {
                change,
                ..target("m1")
            };
            q.push_action(A, &target, action, || Ok(())).unwrap();
            let mut select = q
                .conn
                .prepare("SELECT job LIKE '%SetFlags%', change FROM actions ORDER BY id")
                .unwrap();
            let rows = select.query_map([], |r| Ok((r.get(0)?, r.get(1)?)));
            rows.unwrap()
                .collect::<rusqlite::Result<Vec<(bool, Option<i64>)>>>()
        };
        add(mv("m1", &["Travel"], &["INBOX"]), Some(7)).unwrap();
        let rows = add(star("m1", true), None).unwrap();
        assert_eq!(rows, [(true, None), (false, Some(7))]);
        let rows = add(seen("m1"), Some(8)).unwrap();
        assert_eq!(rows, [(true, Some(8)), (false, Some(7))]);
        let rows = add(star("m1", false), None).unwrap();
        assert_eq!(rows, [(true, Some(8)), (false, Some(7))]);
    }

    /// Every job, in the order the loop takes them (claimed and finished).
    fn drain(q: &mut Queue) -> Vec<Action> {
        let mut out = Vec::new();
        while let Some(job) = q.claim_job(A, 0).unwrap() {
            q.finish_job(job.id).unwrap();
            if let Job::Apply(action) = job.job {
                out.push(action);
            }
        }
        out
    }

    #[test]
    fn flag_changes_merge_and_the_later_one_wins() {
        let (_d, mut q) = queue();
        push(&mut q, "m1", star("m1", true));
        push(&mut q, "m2", star("m2", true));
        push(&mut q, "m1", seen("m1"));
        push(&mut q, "m1", star("m1", false));
        assert_eq!(
            drain(&mut q),
            vec![flags("m1", Some(true), Some(false)), star("m2", true)]
        );
    }

    #[test]
    fn moves_merge_to_the_net_move_or_to_nothing() {
        let (_d, mut q) = queue();
        push(&mut q, "m1", mv("m1", &[], &["INBOX"]));
        push(&mut q, "m1", mv("m1", &["Travel"], &[]));
        push(&mut q, "m2", mv("m2", &[], &["INBOX"]));
        push(&mut q, "m2", mv("m2", &["INBOX"], &[]));
        assert_eq!(drain(&mut q), vec![mv("m1", &["Travel"], &["INBOX"])]);
    }

    #[test]
    fn trash_replaces_the_moves_and_keeps_the_flags_in_front() {
        let (_d, mut q) = queue();
        push(&mut q, "m1", star("m1", true));
        push(&mut q, "m1", mv("m1", &["Travel"], &[]));
        let trash = Action::Trash {
            remote_id: "m1".into(),
        };
        push(&mut q, "m1", trash.clone());
        assert_eq!(drain(&mut q), vec![star("m1", true), trash]);
    }

    #[test]
    fn flags_after_a_move_go_before_it() {
        let (_d, mut q) = queue();
        push(&mut q, "m1", mv("m1", &["Archive"], &["INBOX"]));
        push(&mut q, "m2", seen("m2"));
        push(&mut q, "m1", star("m1", true));
        push(&mut q, "m1", seen("m1"));
        let order = drain(&mut q);
        let m1: Vec<&Action> = order
            .iter()
            .filter(|a| match a {
                Action::SetFlags { remote_id, .. } | Action::Move { remote_id, .. } => {
                    remote_id == "m1"
                }
                Action::Trash { .. } | Action::Delete { .. } => false,
            })
            .collect();
        assert_eq!(
            m1,
            vec![
                &flags("m1", Some(true), Some(true)),
                &mv("m1", &["Archive"], &["INBOX"])
            ]
        );
    }

    #[test]
    fn a_job_being_sent_is_not_merged_and_comes_back_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.sqlite3");
        let mut q = Queue::open(&path).unwrap();
        push(&mut q, "m1", mv("m1", &[], &["INBOX"]));
        q.claim_job(A, 0).unwrap().unwrap();
        push(&mut q, "m1", mv("m1", &["INBOX"], &[]));
        drop(q);
        let mut q = Queue::open(&path).unwrap();
        assert_eq!(
            drain(&mut q),
            vec![mv("m1", &[], &["INBOX"]), mv("m1", &["INBOX"], &[])]
        );
    }

    #[test]
    fn a_failed_local_change_leaves_the_queue_as_it_was() {
        let (_d, mut q) = queue();
        push(&mut q, "m1", star("m1", true));
        let failed = q.push_action(A, &target("m1"), seen("m1"), || {
            Err(Error::Storage("disk full".into()))
        });
        assert!(failed.is_err());
        assert_eq!(drain(&mut q), vec![star("m1", true)]);
    }

    #[test]
    fn a_rename_moves_the_later_jobs_to_the_new_id() {
        let (_d, mut q) = queue();
        push(&mut q, "m1", mv("m1", &[], &["INBOX"]));
        let first = q.claim_job(A, 0).unwrap().unwrap();
        push(&mut q, "m1", star("m1", true));
        q.finish_job(first.id).unwrap();
        q.rename(A, "m1", "u9").unwrap();
        assert_eq!(drain(&mut q), vec![star("u9", true)]);
    }

    /// A queue of two Accounts: several jobs for one Message, jobs without an id, every state.
    fn random_queue(q: &Queue, rng: &mut fastrand::Rng) {
        q.conn.execute_batch("DELETE FROM actions").unwrap();
        for _ in 0..rng.u32(0..40) {
            let id = rng.u32(0..8);
            let remote = (id > 0).then(|| format!("m{id}"));
            let state = ["queued", "queued", "queued", "sending", "held", "failed"];
            let job = match &remote {
                Some(remote) => Job::Apply(star(remote, rng.bool())),
                None => Job::Append {
                    folder: "Sent".into(),
                    flags: Flags::default(),
                },
            };
            q.conn
                .execute(
                    "INSERT INTO actions (account, remote_id, job, state, next_at)
                     VALUES (?, ?, ?, ?, ?)",
                    params![
                        rng.i64(1..=2),
                        remote,
                        json(&job).unwrap(),
                        state[rng.usize(..state.len())],
                        rng.i64(0..5) * 10
                    ],
                )
                .unwrap();
        }
    }

    /// `next_job_due`, `claim_job` and the reads of a page against a plain reading of the rules.
    #[test]
    fn the_queue_answers_the_same_for_each_order_of_jobs() {
        const PLAIN: &str = "a.account = ?1 AND a.state = 'queued' AND NOT EXISTS (
            SELECT 1 FROM actions b WHERE b.account = a.account AND b.id < a.id
            AND (b.remote_id = a.remote_id OR (a.remote_id IS NULL AND b.remote_id IS NULL)))";
        let (_d, mut q) = queue();
        let mut rng = fastrand::Rng::with_seed(7);
        for _ in 0..300 {
            random_queue(&q, &mut rng);
            let all: Vec<(String, String)> = q
                .conn
                .prepare("SELECT remote_id, job FROM actions WHERE account = 1 AND remote_id NOT NULL ORDER BY id")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let asked = ["m1", "m2", "m3", "m9"];
            let mut waiting: HashMap<String, Vec<Action>> = HashMap::new();
            for (remote, job) in all.iter().filter(|(r, _)| asked.contains(&r.as_str())) {
                if let Job::Apply(action) = parse(job).unwrap() {
                    waiting.entry(remote.clone()).or_default().push(action);
                }
            }
            assert_eq!(q.pending_actions(A, &asked).unwrap(), waiting);
            assert_eq!(
                q.pending(A, &asked.map(String::from)).unwrap(),
                waiting.into_keys().collect()
            );
            loop {
                let due: Option<i64> = q
                    .conn
                    .query_row(
                        &format!("SELECT min(a.next_at) FROM actions a WHERE {PLAIN}"),
                        [A.0],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(q.next_job_due(A).unwrap(), due);
                let now = rng.i64(0..60);
                let next: Option<i64> = q
                    .conn
                    .query_row(
                        &format!(
                            "SELECT min(a.id) FROM actions a WHERE {PLAIN} AND a.next_at <= ?2"
                        ),
                        [A.0, now],
                        |r| r.get(0),
                    )
                    .unwrap();
                let job = q.claim_job(A, now).unwrap();
                assert_eq!(job.as_ref().map(|j| j.id), next);
                match job {
                    Some(job) => q.finish_job(job.id).unwrap(),
                    None if due.is_none_or(|due| due <= now) => break,
                    None => {}
                }
            }
        }
    }

    /// A lookup by Account alone reads the whole queue again for each job.
    #[test]
    fn an_earlier_job_is_looked_up_by_its_message() {
        let (_d, q) = queue();
        let plan: Vec<String> = q
            .conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN SELECT min(a.next_at) FROM actions a WHERE {READY}"
            ))
            .unwrap()
            .query_map([A.0], |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let earlier = plan.iter().find(|step| step.contains(" b ")).unwrap();
        assert!(
            earlier.ends_with("(account=? AND remote_id=? AND rowid<?)"),
            "{plan:?}"
        );
    }

    fn claimed(q: &mut Queue, now: i64, limit: usize) -> Vec<String> {
        let group = q.claim_group(A, now, limit).unwrap();
        let id = |queued: Queued| match queued.job {
            Job::Apply(Action::SetFlags { remote_id, .. })
            | Job::Apply(Action::Move { remote_id, .. })
            | Job::Apply(Action::Trash { remote_id })
            | Job::Apply(Action::Delete { remote_id }) => remote_id,
            other => format!("{other:?}"),
        };
        group.into_iter().map(id).collect()
    }

    #[test]
    fn a_group_has_one_change_of_different_messages() {
        let (_d, mut q) = queue();
        let archive = |id: &str| mv(id, &["Archive"], &["INBOX"]);
        for id in ["m1", "m2", "m3", "m4"] {
            push(&mut q, id, star(id, true));
            push(&mut q, id, archive(id));
        }
        push(&mut q, "m5", star("m5", false));
        push(&mut q, "m6", archive("m6"));
        push(&mut q, "m7", mv("m7", &["Archive"], &["Travel"]));
        push(&mut q, "m8", star("m8", true));
        // The archives of m1 to m4 wait for the stars.
        assert_eq!(claimed(&mut q, 0, 3), ["m1", "m2", "m3"]);
        assert_eq!(claimed(&mut q, 0, 9), ["m4", "m8"]);
        assert_eq!(claimed(&mut q, 0, 9), ["m5"]);
        assert_eq!(claimed(&mut q, 0, 9), ["m6"]);
        assert_eq!(claimed(&mut q, 0, 9), ["m7"]);
        assert!(claimed(&mut q, 0, 9).is_empty());
    }

    #[test]
    fn a_failed_job_and_a_job_that_waits_join_no_group() {
        let (_d, mut q) = queue();
        for id in ["m1", "m2", "m3", "m4"] {
            push(&mut q, id, star(id, true));
        }
        let first = q.claim_job(A, 0).unwrap().unwrap();
        q.count_failure(first.id, 0, &bug()).unwrap();
        let second = q.claim_job(A, 0).unwrap().unwrap();
        q.retry_jobs(&[second.id], 500, &bug()).unwrap();
        assert_eq!(claimed(&mut q, 499, 9), ["m3", "m4"]);
        let later = i64::MAX;
        assert_eq!(claimed(&mut q, later, 9), ["m1"]);
        assert_eq!(claimed(&mut q, later, 9), ["m2"]);
    }

    #[test]
    fn permanent_deletes_go_together_and_with_nothing_else() {
        let (_d, mut q) = queue();
        for id in ["m1", "m2", "m3", "m4"] {
            let remote_id = id.into();
            push(&mut q, id, Action::Delete { remote_id });
        }
        for id in ["m3", "m5"] {
            let remote_id = id.into();
            push(&mut q, id, Action::Trash { remote_id });
        }
        assert_eq!(claimed(&mut q, 0, 3), ["m1", "m2", "m3"]);
        assert_eq!(claimed(&mut q, 0, 9), ["m4"]);
        assert_eq!(claimed(&mut q, 0, 9), ["m5"]);
    }

    /// 50,000 changes wait, and no other one is like the first: a claim looks at a few of them.
    #[test]
    fn a_claim_does_not_read_the_whole_queue() {
        let mut steps = Vec::new();
        for waiting in [5_000, 50_000] {
            let (_d, mut q) = queue();
            let tx = q.conn.transaction().unwrap();
            for n in 0..waiting {
                let id = format!("m{n}");
                let job = Job::Apply(star(&id, n > 0));
                insert(&tx, A, Some(&target(&id)), &job, &[], "queued").unwrap();
            }
            tx.commit().unwrap();
            let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = std::sync::Arc::clone(&count);
            let tick = move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                false
            };
            q.conn.progress_handler(100, Some(tick)).unwrap();
            assert_eq!(claimed(&mut q, 0, 1000), ["m0"]);
            steps.push(count.load(std::sync::atomic::Ordering::Relaxed));
        }
        assert!(steps[1] <= steps[0] + 1, "{steps:?}");
    }

    /// A star was on its way when the next change came, and it went back: a third change must not
    /// go in front of the second one.
    #[test]
    fn a_flag_change_merges_with_the_last_one() {
        for moved in [false, true] {
            let (_d, mut q) = queue();
            if moved {
                push(&mut q, "m1", mv("m1", &["Archive"], &["INBOX"]));
            } else {
                push(&mut q, "m1", star("m1", true));
            }
            let first = q.claim_job(A, 0).unwrap().unwrap();
            push(&mut q, "m1", star("m1", false));
            q.retry_jobs(&[first.id], 0, &bug()).unwrap();
            push(&mut q, "m1", star("m1", true));
            assert_eq!(drain(&mut q).last(), Some(&star("m1", true)));
        }
    }

    /// Moves m1 (in flight), queues a star after it, and holds the star (no new id).
    fn held_star(q: &mut Queue, header: Option<&str>) {
        push(q, "m1", mv("m1", &["Archive"], &["INBOX"]));
        let first = q.claim_job(A, 0).unwrap().unwrap();
        push(q, "m1", star("m1", true));
        q.finish_job(first.id).unwrap();
        q.hold(A, "m1", header, Some("Archive".into())).unwrap();
    }

    #[test]
    fn held_jobs_wait_and_go_on_with_the_new_id() {
        let (_d, mut q) = queue();
        held_star(&mut q, Some("m1@example.com"));
        // A new action on the old id waits too.
        push(&mut q, "m1", seen("m1"));
        push(&mut q, "m2", seen("m2"));
        assert_eq!(drain(&mut q), vec![seen("m2")]);
        assert!(q.pending(A, &["m1".into()]).unwrap().contains("m1"));

        let markers = q.markers(A).unwrap();
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].folder.as_deref(), Some("Archive"));
        let both = flags("u9", Some(true), Some(true));
        assert_eq!(q.release(A, &markers[0], "u9").unwrap(), vec![both.clone()]);
        assert_eq!(drain(&mut q), vec![both]);
        assert!(
            q.pending(A, &["m1".into()]).unwrap().is_empty(),
            "the marker is gone"
        );
    }

    fn bug() -> Error {
        Error::Server {
            message: "[SERVERBUG] internal error".into(),
            retry_after: None,
        }
    }

    /// Claims the next job at `now` and counts a server error for it.
    fn fail_next(q: &mut Queue, now: i64) -> (Action, bool) {
        let job = q.claim_job(A, now).unwrap().expect("a job may go");
        let failed = q.count_failure(job.id, now, &bug()).unwrap();
        match job.job {
            Job::Apply(action) => (action, failed),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_failing_job_waits_alone_and_the_later_jobs_of_its_message_wait_behind_it() {
        let (_d, mut q) = queue();
        push(&mut q, "m1", star("m1", true));
        push(&mut q, "m1", mv("m1", &["Archive"], &["INBOX"]));
        push(&mut q, "m2", seen("m2"));
        assert_eq!(fail_next(&mut q, 1_000), (star("m1", true), false));
        // The move of m1 does not overtake its flag change; m2 goes on.
        assert_eq!(drain(&mut q), vec![seen("m2")]);
        let due = q.next_job_due(A).unwrap().unwrap();
        assert!((1_000 + 2_500..=1_000 + 5_000).contains(&due), "{due}");
        assert!(q.claim_job(A, due - 1).unwrap().is_none());
        let job = q.claim_job(A, due).unwrap().unwrap();
        assert_eq!(job.job, Job::Apply(star("m1", true)));
        q.finish_job(job.id).unwrap();
        assert_eq!(drain(&mut q), vec![mv("m1", &["Archive"], &["INBOX"])]);
    }

    #[test]
    fn sent_copies_keep_their_order() {
        let (_d, mut q) = queue();
        for folder in ["Sent", "Sent"] {
            let job = Job::Append {
                folder: folder.into(),
                flags: Flags::default(),
            };
            insert(&q.conn, A, None, &job, b"raw", "queued").unwrap();
        }
        let first = q.claim_job(A, 0).unwrap().unwrap();
        q.count_failure(first.id, 0, &bug()).unwrap();
        assert!(
            q.claim_job(A, 0).unwrap().is_none(),
            "the second copy waits"
        );
    }

    /// The worst interrupted case: Hyperbox stops while a job waits, and while it is sent.
    #[test]
    fn the_count_and_the_wait_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.sqlite3");
        let mut q = Queue::open(&path).unwrap();
        push(&mut q, "m1", star("m1", true));
        let mut now = 0;
        for _ in 0..3 {
            now = q.next_job_due(A).unwrap().unwrap();
            assert!(!fail_next(&mut q, now).1);
        }
        let due = q.next_job_due(A).unwrap().unwrap();
        // Stopped while it is sent: the try did not end, so it does not count.
        q.claim_job(A, due).unwrap().unwrap();
        drop(q);
        let mut q = Queue::open(&path).unwrap();
        assert_eq!(q.next_job_due(A).unwrap(), Some(due), "the wait stays");
        assert!(q.claim_job(A, now).unwrap().is_none());
        let mut failed = false;
        for attempt in 4..=MAX_ATTEMPTS {
            assert!(!failed, "failed before attempt {attempt}");
            let due = q.next_job_due(A).unwrap().unwrap();
            failed = fail_next(&mut q, due).1;
        }
        assert!(
            failed,
            "failed at attempt {MAX_ATTEMPTS}, with the 3 before the restart"
        );
        assert!(q.claim_job(A, i64::MAX).unwrap().is_none());
        assert_eq!(q.next_job_due(A).unwrap(), None);
        assert_eq!(
            q.failed_jobs(A).unwrap(),
            vec![FailedJob {
                id: 1,
                account: A,
                action: Some(star("m1", true)),
                error: bug(),
            }]
        );
        assert!(
            q.pending(A, &["m1".into()]).unwrap().contains("m1"),
            "its local change stays"
        );
    }

    fn failed_star(q: &mut Queue) -> i64 {
        push(q, "m1", star("m1", true));
        for _ in 0..MAX_ATTEMPTS {
            let due = q.next_job_due(A).unwrap().unwrap();
            fail_next(q, due);
        }
        q.failed_jobs(A).unwrap()[0].id
    }

    #[test]
    fn a_retry_of_a_failed_job_is_one_try() {
        let (_d, mut q) = queue();
        let id = failed_star(&mut q);
        assert_eq!(q.retry_failed(id).unwrap(), A);
        assert!(matches!(q.retry_failed(id), Err(Error::NotFound(_))));
        assert_eq!(fail_next(&mut q, 0), (star("m1", true), true));
        q.retry_failed(id).unwrap();
        assert_eq!(drain(&mut q), vec![star("m1", true)]);
    }

    #[test]
    fn a_new_action_on_the_message_merges_with_its_failed_job_and_retries_it() {
        let (_d, mut q) = queue();
        failed_star(&mut q);
        push(&mut q, "m1", seen("m1"));
        assert!(q.failed_jobs(A).unwrap().is_empty());
        let merged = flags("m1", Some(true), Some(true));
        assert_eq!(fail_next(&mut q, 0), (merged, false), "a new count");
    }

    #[test]
    fn the_wait_doubles_with_jitter_up_to_an_hour() {
        for (attempts, full) in [(1, 5), (2, 10), (3, 20), (10, 2560), (11, 3600), (40, 3600)] {
            let wait = wait_after(attempts);
            let full = Duration::from_secs(full);
            assert!(
                wait >= full / 2 && wait <= full,
                "{wait:?} after {attempts}"
            );
        }
    }

    #[test]
    fn dropped_held_jobs_are_returned() {
        let (_d, mut q) = queue();
        held_star(&mut q, None);
        push(&mut q, "m1", seen("m1"));
        let marker = q.markers(A).unwrap().remove(0);
        assert_eq!(
            q.drop_held(A, &marker, true).unwrap(),
            vec![flags("m1", Some(true), Some(true))]
        );
        assert!(drain(&mut q).is_empty());
        assert!(q.pending(A, &["m1".into()]).unwrap().is_empty());
    }
}
