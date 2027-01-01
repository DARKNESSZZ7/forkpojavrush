//! Permanent deletes ("Delete forever"): gone for good on the server, with no Undo.
//!
//! The Message leaves the store at once, so no list, search or older Undo can reach it, and a full
//! copy waits here beside its job ([`Action::Delete`]). The answer of the server decides: the copy
//! goes, or the Message comes back to the store (refused, or it had left the trash before). A copy
//! that it has in another Folder stays in the store all the time.
//!
//! The store is another file, so the state of a row says what is left to do there: a stop between
//! the two writes is repaired before the store is used again ([`Queue::recover_deletes`]).
//!
//! An IMAP Message can have a new `remote_id` when its delete goes out. The source then answers
//! `Unknown`, and the job is held as after a move ([`crate::jobs`]). A Message of a page with the
//! same Message-ID in the same Folder is perhaps the deleted one: it waits here as `found`, not in
//! the store, until the end of a sync run decides (`Worker::decide`).

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use hyperbox_core::contract::model::{AccountId, FolderId, MessageBody, MessageId, MessageMeta};
use hyperbox_core::contract::source::Action;
use hyperbox_core::contract::store::Store;
use hyperbox_core::contract::{Error, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::delta::{self, Places};
use crate::edits::{self, AfterMove, Intent, Journal, Resolution};
use crate::finished;
use crate::jobs::{self, Job, Marker, Queued, Target};
use crate::local::Mailbox;
use crate::progress::Ended;
use crate::queue::{Db, Queue, json, parse};

pub const SCHEMA: &str = "
-- state: 'hide' (confirmed, but the store can still show the Message), 'wait' (its job is on the
-- way), 'found' (perhaps a chosen Message under a new id), 'show' (goes back to the store).
CREATE TABLE deletes (
    account INTEGER NOT NULL, remote_id TEXT NOT NULL, state TEXT NOT NULL,
    header TEXT,
    place TEXT NOT NULL, -- the Folder to look in when the id is gone
    message TEXT,        -- NULL: the server has no such Message any more, it never comes back
    PRIMARY KEY (account, remote_id)
);
";

/// The jobs of permanent deletes in `actions`.
pub(crate) const JOBS: &str = "job LIKE '{\"Apply\":{\"Delete\":%'";

/// A Message as the store had it.
type Kept = (MessageMeta, MessageBody);

/// A copy that this version cannot read counts as none: an error here would stop every use of the
/// store.
fn read(text: &str) -> Option<Kept> {
    parse(text)
        .inspect_err(|e| log::warn!("the copy of a deleted message: {e}"))
        .ok()
}

/// What [`Queue::delete_forever`] did.
#[derive(Default)]
pub struct Deleted {
    pub count: usize,
    pub accounts: Vec<AccountId>,
    /// The store stopped here. The Messages after `count` stay.
    pub error: Option<Error>,
}

/// What a permanent delete has to know of an Account.
struct Facts {
    places: Places,
    /// Folders are labels: the whole Message goes.
    labels: bool,
    /// Each Folder has its own copy, and a delete can leave some.
    copies: bool,
}

impl Facts {
    fn of(store: &dyn Store, account: AccountId) -> Result<Self> {
        let mailbox = Mailbox::of(store, account)?;
        Ok(Self {
            places: mailbox.places(),
            labels: mailbox.account.semantics.no_folder,
            copies: edits::keeps_copies(store, account)?,
        })
    }
}

/// Takes the Message out of the trash and Spam in the store. Without another Folder it leaves the
/// store.
fn hide(store: &mut dyn Store, facts: &Facts, account: AccountId, remote: &str) -> Result<()> {
    let Some((_, folders)) = store.message_state(account, remote)? else {
        return Ok(());
    };
    let left = facts.places.outside_bins(folders);
    if facts.labels || left.is_empty() {
        store.delete_message(account, remote)
    } else {
        store.set_message_folders(account, remote, &left)
    }
}

/// Puts the Message back in the store, in the Folders that the Account still has.
fn show(store: &mut dyn Store, facts: &Facts, remote: &str, copy: Kept) -> Result<()> {
    let (mut meta, body) = copy;
    meta.remote_id = remote.into();
    meta.folders = facts.places.known(meta.folders);
    store.upsert_message(&meta, &body).map(drop)
}

/// Whether a permanent delete of the Message is not finished yet.
fn waits(conn: &Connection, account: AccountId, remote: &str) -> Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM actions WHERE account = ? AND remote_id = ? AND {JOBS})"
        ),
        params![account.0, remote],
        |r| r.get(0),
    )
    .db()
}

fn set_state(conn: &Connection, account: AccountId, remote: &str, state: &str) -> Result<()> {
    conn.execute(
        "UPDATE deletes SET state = ? WHERE account = ? AND remote_id = ?",
        params![state, account.0, remote],
    )
    .db()
    .map(drop)
}

/// Takes back the newest delete of a Message that could not leave the store.
fn cancel(conn: &Connection, account: AccountId, remote: &str) -> Result<()> {
    conn.execute(
        &format!(
            "DELETE FROM actions WHERE id =
             (SELECT max(id) FROM actions WHERE account = ? AND remote_id = ? AND {JOBS})"
        ),
        params![account.0, remote],
    )
    .db()?;
    if waits(conn, account, remote)? {
        set_state(conn, account, remote, "wait")?;
    } else {
        forget(conn, account, remote)?;
    }
    edits::prune(conn, account, remote)
}

/// The Folder where a sync looks for the Message when its id is gone.
pub(crate) fn look_in(
    conn: &Connection,
    account: AccountId,
    remote: &str,
    folder: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE deletes SET place = ?
         WHERE account = ? AND remote_id = ? AND state IN ('hide', 'wait')",
        params![folder, account.0, remote],
    )
    .db()
    .map(drop)
}

/// Drops the copy. Returns whether there was one.
pub(crate) fn forget(conn: &Connection, account: AccountId, remote: &str) -> Result<bool> {
    conn.execute(
        "DELETE FROM deletes WHERE account = ? AND remote_id = ?",
        params![account.0, remote],
    )
    .db()
    .map(|gone| gone > 0)
}

/// The Message has a new `remote_id`, and its deletes go on with it. Returns whether the store has
/// to follow: a page can have saved the new id before.
pub(crate) fn rename(conn: &Connection, account: AccountId, old: &str, new: &str) -> Result<bool> {
    if old == new {
        return Ok(false);
    }
    let copy = |remote: &str| -> Result<Option<Option<String>>> {
        conn.query_row(
            "SELECT message FROM deletes WHERE account = ? AND remote_id = ?",
            params![account.0, remote],
            |r| r.get(0),
        )
        .optional()
        .db()
    };
    if copy(old)?.is_none() {
        return Ok(false);
    }
    if let Some(text) = copy(new)?.flatten()
        && let Some((found, _)) = read(&text)
    {
        conn.execute(
            "INSERT OR REPLACE INTO action_bases VALUES (?, ?, ?, ?)",
            params![account.0, new, json(&found.flags)?, json(&found.folders)?],
        )
        .db()?;
        conn.execute(
            "UPDATE deletes SET message = ? WHERE account = ? AND remote_id = ?",
            params![text, account.0, old],
        )
        .db()?;
    }
    forget(conn, account, new)?;
    conn.execute(
        "UPDATE deletes SET remote_id = ?, state = 'hide' WHERE account = ? AND remote_id = ?",
        params![new, account.0, old],
    )
    .db()?;
    Ok(true)
}

/// Rows by Message-ID, for the decisions at the end of a sync run ([`Queue::alike`]). A decision
/// gives a row another `remote_id` or deletes it, so each use reads the row itself again.
#[derive(Default)]
pub(crate) struct Alike {
    /// `found` rows of `deletes`.
    found: HashMap<String, Vec<i64>>,
    /// Rows of `actions`.
    jobs: HashMap<String, Vec<i64>>,
}

/// The Messages of a page that it does not save as usual.
#[derive(Default)]
pub(crate) struct Waiting {
    chosen: HashSet<String>,
    found: HashSet<String>,
    /// Where to look for the chosen ones under a new id, by Message-ID.
    places: HashMap<String, Vec<String>>,
}

impl Waiting {
    /// The person deleted it, and the server did not answer yet.
    pub fn waits(&self, remote: &str) -> bool {
        self.chosen.contains(remote)
    }

    /// It is kept out of the store ([`Self::keep`]).
    pub fn found(&self, remote: &str) -> bool {
        self.found.contains(remote)
    }

    /// The Folder that makes `meta` perhaps a deleted Message under a new id.
    pub fn place_of(&self, meta: &MessageMeta, places: &Places) -> Option<&str> {
        let chosen = self.places.get(meta.message_id.as_ref()?)?;
        let there = |place: &&String| {
            let folder = places.ids.get(place.as_str());
            folder.is_some_and(|id| meta.folders.contains(id))
        };
        chosen.iter().find(there).map(String::as_str)
    }

    /// Keeps a Message of a page out of the store: it is perhaps one that the person deleted from
    /// `place`.
    pub fn keep(
        &mut self,
        conn: &Connection,
        place: &str,
        meta: &MessageMeta,
        body: &MessageBody,
    ) -> Result<()> {
        conn.execute(
            "INSERT OR REPLACE INTO deletes VALUES (?, ?, 'found', ?, ?, ?)",
            params![
                meta.account.0,
                meta.remote_id,
                meta.message_id,
                place,
                json(&(meta, body))?
            ],
        )
        .db()?;
        self.found.insert(meta.remote_id.clone());
        Ok(())
    }

    /// The page saves the Message as usual: it is not the deleted one.
    pub fn release(&mut self, conn: &Connection, account: AccountId, remote: &str) -> Result<()> {
        self.found.remove(remote);
        forget(conn, account, remote).map(drop)
    }

    /// Changes a Message that is kept out of the store. Outside its `place` it is not the deleted
    /// one, so it goes to the store next: `true`.
    pub fn change(
        &self,
        conn: &Connection,
        account: AccountId,
        remote: &str,
        places: &Places,
        change: impl FnOnce(&mut MessageMeta),
    ) -> Result<bool> {
        let (place, text): (String, String) = conn
            .query_row(
                "SELECT place, message FROM deletes WHERE account = ? AND remote_id = ?",
                params![account.0, remote],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .db()?;
        let Some((mut meta, body)) = read(&text) else {
            set_state(conn, account, remote, "show")?;
            return Ok(true);
        };
        change(&mut meta);
        let there = places.ids.get(&place);
        let left = there.is_none_or(|place| !meta.folders.contains(place));
        conn.execute(
            "UPDATE deletes SET message = ?, state = ? WHERE account = ? AND remote_id = ?",
            params![
                json(&(meta, body))?,
                if left { "show" } else { "found" },
                account.0,
                remote
            ],
        )
        .db()?;
        Ok(left)
    }

    /// A page gave a deleted Message again: when it comes back, it comes back as the server has it.
    pub fn refresh(&self, conn: &Connection, meta: &MessageMeta, body: &MessageBody) -> Result<()> {
        conn.execute(
            "UPDATE deletes SET message = ?1
             WHERE account = ?2 AND remote_id = ?3 AND (message IS NULL OR ?4)",
            params![
                json(&(meta, body))?,
                meta.account.0,
                meta.remote_id,
                !body.missing
            ],
        )
        .db()
        .map(drop)
    }

    /// A page brought a Message that the store did not have when the person deleted it: its copy
    /// waits beside the job, as the ones of the other deletes.
    pub fn choose(
        &mut self,
        conn: &Connection,
        places: &Places,
        meta: &MessageMeta,
        body: &MessageBody,
    ) -> Result<()> {
        conn.execute(
            "INSERT OR REPLACE INTO deletes VALUES (?, ?, 'wait', ?, ?, ?)",
            params![
                meta.account.0,
                meta.remote_id,
                meta.message_id,
                places.bin_of(&meta.folders).unwrap_or_default(),
                json(&(meta, body))?
            ],
        )
        .db()?;
        self.chosen.insert(meta.remote_id.clone());
        Ok(())
    }

    /// The server has no such Message any more.
    pub fn lose(&mut self, conn: &Connection, account: AccountId, remote: &str) -> Result<()> {
        if self.found.remove(remote) {
            return forget(conn, account, remote).map(drop);
        }
        conn.execute(
            "UPDATE deletes SET message = NULL WHERE account = ? AND remote_id = ?",
            params![account.0, remote],
        )
        .db()
        .map(drop)
    }
}

impl Queue {
    /// Deletes these Messages for good: the ones that are in the trash or Spam now, and `absent`
    /// ones that the store does not have. The whole list is saved before the first one leaves the
    /// store. The jobs of `absent` are in the journal until [`Self::publish_edits`]. `change`: the
    /// large change that the stored ones are a part of.
    pub fn delete_forever(
        &mut self,
        store: &mut dyn Store,
        messages: &[MessageId],
        absent: &[(AccountId, String, Intent)],
        change: Option<i64>,
    ) -> Result<Deleted> {
        self.recover_edit(store)?;
        let mut known: HashMap<AccountId, Facts> = HashMap::new();
        let mut chosen: Vec<(AccountId, String)> = Vec::new();
        let mut listed = HashSet::new();
        let tx = self.conn.transaction().db()?;
        for id in messages.iter().filter(|id| listed.insert(**id)) {
            let (_, meta, body) = match store.message(*id) {
                Ok(message) => message,
                Err(Error::NotFound(_)) => continue,
                Err(e) => return Err(e),
            };
            let (account, remote) = (meta.account, meta.remote_id.clone());
            let facts = match known.entry(account) {
                Entry::Occupied(facts) => facts.into_mut(),
                Entry::Vacant(facts) => facts.insert(Facts::of(store, account)?),
            };
            let Some(place) = facts.places.bin_of(&meta.folders) else {
                continue;
            };
            let target = Target {
                remote_id: remote.clone(),
                header: meta.message_id.clone(),
                change,
            };
            tx.execute(
                "INSERT OR IGNORE INTO action_bases VALUES (?, ?, ?, ?)",
                params![account.0, remote, json(&meta.flags)?, json(&meta.folders)?],
            )
            .db()?;
            let action = Action::Delete {
                remote_id: remote.clone(),
            };
            jobs::add_action(&tx, account, &target, action)?;
            tx.execute(
                "INSERT OR REPLACE INTO deletes VALUES (?, ?, 'hide', ?, ?, ?)",
                params![
                    account.0,
                    remote,
                    target.header,
                    place,
                    json(&(&meta, &body))?
                ],
            )
            .db()?;
            chosen.push((account, remote));
        }
        for (account, remote, intent) in absent {
            intent.prepare(&tx, *account, remote)?;
        }
        tx.commit().db()?;
        if !absent.is_empty() {
            self.journal = Journal::Written;
        }
        if chosen.is_empty() {
            return Ok(Deleted::default());
        }
        self.deletes_pending = true;

        let mut deleted = Deleted {
            accounts: known.keys().copied().collect(),
            ..Deleted::default()
        };
        for (account, remote) in &chosen {
            if let Err(e) = hide(store, &known[account], *account, remote) {
                deleted.error = Some(e);
                break;
            }
            deleted.count += 1;
        }
        if let Err(e) = self.note_hidden(&chosen, deleted.count) {
            // The list is saved, so the next use of the store goes on with all of it.
            log::warn!("permanent deletes: {e}");
            deleted.count = chosen.len();
            deleted.error = None;
        }
        Ok(deleted)
    }

    /// The first `hidden` Messages left the store. The delete of the others is taken back.
    fn note_hidden(&mut self, chosen: &[(AccountId, String)], hidden: usize) -> Result<()> {
        let tx = self.conn.transaction().db()?;
        for (i, (account, remote)) in chosen.iter().enumerate() {
            if i < hidden {
                set_state(&tx, *account, remote, "wait")?;
            } else {
                cancel(&tx, *account, remote)?;
            }
        }
        tx.commit().db()?;
        self.deletes_pending = false;
        Ok(())
    }

    /// Finishes in the store what a stop or an answer left to do. Returns the Accounts whose
    /// lists changed.
    pub fn recover_deletes(&mut self, store: &mut dyn Store) -> Result<Vec<AccountId>> {
        if !self.deletes_pending {
            return Ok(Vec::new());
        }
        // A found Message whose delete is over is not the deleted one.
        self.conn
            .execute(
                "UPDATE deletes AS f SET state = 'show' WHERE state = 'found' AND NOT EXISTS (
                     SELECT 1 FROM deletes d WHERE d.account = f.account AND d.header = f.header
                     AND d.place = f.place AND d.state IN ('hide', 'wait'))",
                [],
            )
            .db()?;
        let rows: Vec<(i64, i64, String, bool)> = self
            .conn
            .prepare_cached(
                "SELECT rowid, account, remote_id, state = 'show' FROM deletes
                 WHERE state IN ('hide', 'show') ORDER BY rowid",
            )
            .db()?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        let mut known: HashMap<AccountId, Facts> = HashMap::new();
        let mut done = Vec::new();
        let mut lost = HashSet::new();
        for (row, account, remote, back) in rows {
            let account = AccountId(account);
            let facts = match known.entry(account) {
                Entry::Occupied(facts) => facts.into_mut(),
                Entry::Vacant(entry) => match Facts::of(store, account) {
                    Ok(facts) => entry.insert(facts),
                    Err(Error::NotFound(_)) => continue,
                    Err(e) => return Err(e),
                },
            };
            if !back {
                hide(store, facts, account, &remote)?;
            } else if let Some(copy) = self.copy(row)? {
                show(store, facts, &remote, copy)?;
            } else {
                lost.insert(account);
            }
            done.push((row, back));
        }
        for account in lost {
            self.begin_full_sync(account)?;
        }
        let tx = self.conn.transaction().db()?;
        for (row, back) in done {
            let sql = if back {
                "DELETE FROM deletes WHERE rowid = ?"
            } else {
                "UPDATE deletes SET state = 'wait' WHERE rowid = ?"
            };
            tx.execute(sql, [row]).db()?;
        }
        tx.commit().db()?;
        self.deletes_pending = false;
        Ok(known.into_keys().collect())
    }

    fn copy(&self, row: i64) -> Result<Option<Kept>> {
        let text: Option<String> = self
            .conn
            .query_row("SELECT message FROM deletes WHERE rowid = ?", [row], |r| {
                r.get(0)
            })
            .db()?;
        Ok(text.as_deref().and_then(read))
    }

    /// What waits of the Messages of a page: these ids, and the chosen Messages that can have a
    /// new id with one of these Message-ID headers. Only the id of an IMAP copy can change while
    /// the delete waits, so another page has no `headers`.
    pub(crate) fn waiting_deletes(
        &self,
        account: AccountId,
        remotes: &[&str],
        headers: &[&str],
    ) -> Result<Waiting> {
        let mut waiting = Waiting::default();
        let rows: Vec<(String, bool)> = self
            .conn
            .prepare_cached(
                "SELECT remote_id, state = 'found' FROM deletes
                 WHERE account = ? AND remote_id IN (SELECT value FROM json_each(?))
                 AND state != 'show'",
            )
            .db()?
            .query_map(params![account.0, json(&remotes)?], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        for (remote, found) in rows {
            if found {
                waiting.found.insert(remote);
            } else {
                waiting.chosen.insert(remote);
            }
        }
        if headers.is_empty() {
            return Ok(waiting);
        }
        let rows: Vec<(String, String)> = self
            .conn
            .prepare_cached(
                "SELECT header, place FROM deletes
                 WHERE account = ? AND header IN (SELECT value FROM json_each(?))
                 AND state IN ('hide', 'wait') ORDER BY remote_id",
            )
            .db()?
            .query_map(params![account.0, json(&headers)?], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        for (header, place) in rows {
            waiting.places.entry(header).or_default().push(place);
        }
        Ok(waiting)
    }

    /// The Folder where a sync looks for a deleted Message whose id is gone. `None`: the person
    /// did not delete it.
    pub(crate) fn place_of_delete(
        &self,
        account: AccountId,
        remote: &str,
    ) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT place FROM deletes
                 WHERE account = ? AND remote_id = ? AND state IN ('hide', 'wait')",
                params![account.0, remote],
                |r| r.get(0),
            )
            .optional()
            .db()
    }

    /// The rows that decide about the permanent deletes among `markers`, in one read of each
    /// table: neither has an index for the Message-ID.
    pub(crate) fn alike(&self, account: AccountId, markers: &[Marker]) -> Result<Alike> {
        let headers: HashSet<&str> = markers.iter().filter_map(|m| m.header.as_deref()).collect();
        let headers = json(&headers)?;
        let read = |sql: &str| -> Result<HashMap<String, Vec<i64>>> {
            let mut by_header: HashMap<String, Vec<i64>> = HashMap::new();
            let mut select = self.conn.prepare_cached(sql).db()?;
            let mut rows = select.query(params![account.0, headers]).db()?;
            while let Some(row) = rows.next().db()? {
                let ids = by_header.entry(row.get(0).db()?).or_default();
                ids.push(row.get(1).db()?);
            }
            Ok(by_header)
        };
        Ok(Alike {
            found: read(
                "SELECT header, rowid FROM deletes WHERE account = ? AND state = 'found'
                 AND header IN (SELECT value FROM json_each(?))",
            )?,
            jobs: read(
                "SELECT header, id FROM actions WHERE account = ?
                 AND header IN (SELECT value FROM json_each(?))",
            )?,
        })
    }

    /// The found Messages that can be the deleted one with this Message-ID.
    pub(crate) fn candidates(
        &self,
        alike: &Alike,
        header: &str,
        place: &str,
    ) -> Result<Vec<String>> {
        let mut select = self
            .conn
            .prepare_cached(
                "SELECT remote_id FROM deletes WHERE rowid = ? AND place = ? AND state = 'found'",
            )
            .db()?;
        let mut candidates = Vec::new();
        for row in alike.found.get(header).into_iter().flatten() {
            let remote = select.query_row(params![row, place], |r| r.get(0));
            candidates.extend(remote.optional().db()?);
        }
        Ok(candidates)
    }

    /// Whether a change of another Message with the same Message-ID waits. What a sync finds can
    /// then be that one, which the person perhaps only moved to the trash.
    pub(crate) fn has_rival(&self, alike: &Alike, marker: &Marker) -> Result<bool> {
        let mut select = self
            .conn
            .prepare_cached("SELECT 1 FROM actions WHERE id = ? AND remote_id <> ?")
            .db()?;
        let jobs = marker.header.as_ref().and_then(|h| alike.jobs.get(h));
        for id in jobs.into_iter().flatten() {
            if select.exists(params![id, marker.remote_id]).db()? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The ends of permanent deletes of different Messages, in one transaction. Returns whether a
    /// sync has to ask the server next, and whether the lists changed.
    ///
    /// A Message leaves the store before this is saved, so a stop between the two does it again.
    pub(crate) fn settle_deletes(
        &mut self,
        store: &mut dyn Store,
        account: AccountId,
        ended: Vec<(&Queued, Resolution)>,
    ) -> Result<(bool, bool)> {
        let facts = Facts::of(store, account)?;
        let tx = self.conn.transaction().db()?;
        let mut all = End::default();
        for (job, resolution) in ended {
            let end = end_delete(&tx, store, &facts, account, job, resolution)?;
            all.ask |= end.ask;
            all.changed |= end.changed;
            all.back |= end.back;
            all.lost |= end.lost;
        }
        tx.commit().db()?;
        if all.lost {
            self.begin_full_sync(account)?;
        }
        self.deletes_pending = true;
        if all.back {
            self.recover_deletes(store)?;
        }
        Ok((all.ask, all.changed))
    }
}

/// What the end of a permanent delete leaves to do.
#[derive(Default)]
struct End {
    /// A sync has to ask the server next.
    ask: bool,
    /// The lists changed.
    changed: bool,
    /// The Message goes back to the store.
    back: bool,
    /// The queue has no copy of a Message that goes back: only a full sync brings it.
    lost: bool,
}

fn end_delete(
    tx: &Connection,
    store: &mut dyn Store,
    facts: &Facts,
    account: AccountId,
    job: &Queued,
    resolution: Resolution,
) -> Result<End> {
    let Job::Apply(Action::Delete { remote_id: remote }) = &job.job else {
        return Err(Error::Storage("this job is no permanent delete".into()));
    };
    let row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT place, message FROM deletes WHERE account = ? AND remote_id = ?",
            params![account.0, remote],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .db()?;
    // The store did not have the Message, and no page brought it.
    let absent = row.is_none();
    let (place, copy) = row.map_or((None, None), |(place, copy)| (Some(place), copy));
    let kept = copy.as_deref().and_then(read);
    let base: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT flags, folders FROM action_bases WHERE account = ? AND remote_id = ?",
            params![account.0, remote],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .db()?;
    let (flags, folders) = base.unwrap_or_default();
    let folders: Vec<FolderId> = match (&folders, &kept) {
        (Some(base), _) => parse(base)?,
        (None, Some((meta, _))) => meta.folders.clone(),
        (None, None) => Vec::new(),
    };
    let folders = facts.places.known(folders);
    if let Resolution::Accepted(after) = &resolution
        && !matches!(
            after,
            Some(AfterMove::Rename { .. } | AfterMove::Hold { .. })
        )
        && let Job::Apply(action) = &job.job
    {
        finished::note(tx, account, remote, action, after.is_some(), &folders)?;
    }
    let left = facts.places.outside_bins(folders.clone());

    let ended = resolution.ended();
    let accepted = match resolution {
        Resolution::Accepted(Some(AfterMove::Gone)) => {
            let stored = store.message_state(account, remote)?.is_some();
            // The copy in the other Folder has its own id: the next sync gives it to the
            // Message, so what the person did with it meanwhile goes on.
            if facts.copies
                && stored
                && job.header.is_some()
                && let Some(folder) = left.first()
            {
                let folder = facts.places.name(*folder).map(str::to_owned);
                jobs::end(tx, job.id, Ended::Done)?;
                if !waits(tx, account, remote)? {
                    forget(tx, account, remote)?;
                }
                jobs::hold_jobs(tx, account, remote, job.header.as_deref(), folder)?;
                edits::prune(tx, account, remote)?;
                return Ok(End {
                    ask: true,
                    ..End::default()
                });
            }
            if stored {
                store.delete_message(account, remote)?;
            }
            jobs::end_all(tx, account, remote)?;
            for table in ["action_reconcile", "action_bases", "deletes"] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE account = ? AND remote_id = ?"),
                    params![account.0, remote],
                )
                .db()?;
            }
            return Ok(End {
                ask: facts.copies && !left.is_empty(),
                changed: stored,
                ..End::default()
            });
        }
        Resolution::Accepted(Some(_)) => {
            // A second marker of a repeat does no harm.
            jobs::hold_jobs(tx, account, remote, job.header.as_deref(), place)?;
            return Ok(End {
                ask: true,
                ..End::default()
            });
        }
        Resolution::Accepted(None) => true,
        Resolution::Rejected { .. } => false,
    };

    // The Message stays on the server: outside the trash and Spam, or refused.
    let target = if accepted { left } else { folders };
    jobs::end(tx, job.id, ended)?;
    if accepted {
        tx.execute(
            "UPDATE action_bases SET folders = ? WHERE account = ? AND remote_id = ?",
            params![json(&target)?, account.0, remote],
        )
        .db()?;
    }
    let ask = kept.is_some() && (accepted || target.is_empty());
    if ask {
        tx.execute(
            "INSERT OR IGNORE INTO action_reconcile(account,remote_id,kind,scanned)
                 VALUES (?, ?, 'folders', ?)",
            params![account.0, remote, accepted],
        )
        .db()?;
    }
    let back = !waits(tx, account, remote)?;
    let lost = back && kept.is_none() && !absent;
    if back {
        if let Some((mut meta, body)) = kept {
            let others = jobs::message_actions(tx, account, &[remote])?;
            let flags = flags.as_deref().map(parse).transpose()?;
            meta.flags = delta::flags_after(flags.unwrap_or(meta.flags), &others);
            meta.folders = delta::folders_after(target, &others, &facts.places);
            tx.execute(
                "UPDATE deletes SET state = 'show', message = ?
                     WHERE account = ? AND remote_id = ?",
                params![json(&(meta, body))?, account.0, remote],
            )
            .db()?;
            jobs::keep_in_full_sync(tx, account, remote)?;
        } else {
            forget(tx, account, remote)?;
        }
    }
    edits::prune(tx, account, remote)?;
    Ok(End {
        ask: ask || lost,
        changed: back,
        back,
        lost,
    })
}

#[cfg(test)]
mod tests {
    use hyperbox_conformance::engine::imap_account;
    use hyperbox_conformance::mail::{folder, raw};
    use hyperbox_core::contract::model::FolderRole;
    use hyperbox_store::SqliteStore;

    use super::*;

    /// A page saved the new id before the delete of the old one had it: the Message leaves the
    /// store under the new id too.
    #[test]
    fn a_new_id_that_the_store_has_already_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::open(&dir.path().join("q.sqlite3")).unwrap();
        let mut store = SqliteStore::in_memory().unwrap();
        let account = store.add_account(&imap_account()).unwrap();
        let trash = folder("Trash", "Trash", Some(FolderRole::Trash));
        let trash = store.set_folders(account, &[trash]).unwrap()[0].id;
        let save = |store: &mut SqliteStore, id: &str| {
            let (mut meta, body) = hyperbox_mime::parse(&raw(1), account, id, None).unwrap();
            meta.folders = vec![trash];
            store.upsert_message(&meta, &body).unwrap()
        };
        let old = save(&mut store, "m1");
        assert_eq!(
            queue
                .delete_forever(&mut store, &[old], &[], None)
                .unwrap()
                .count,
            1
        );
        save(&mut store, "u1");
        assert!(queue.recover_deletes(&mut store).unwrap().is_empty());
        assert_eq!(store.remote_ids(account).unwrap(), ["u1"]);

        queue.rename(account, "m1", "u1").unwrap();
        assert_eq!(queue.recover_deletes(&mut store).unwrap(), [account]);
        assert!(store.remote_ids(account).unwrap().is_empty());
    }

    /// The decisions of one run change the rows that the next ones look at.
    #[test]
    fn one_read_for_all_decisions_answers_as_a_read_for_each() {
        let dir = tempfile::tempdir().unwrap();
        let mut queue = Queue::open(&dir.path().join("q.sqlite3")).unwrap();
        let account = AccountId(1);
        let mut rng = fastrand::Rng::with_seed(7);
        let (mut released, mut rivals) = (0, 0);
        for _ in 0..1_000 {
            queue
                .conn
                .execute_batch("DELETE FROM actions; DELETE FROM deletes")
                .unwrap();
            for i in 0..rng.u32(1..12) {
                let header = format!("h{}", rng.u32(0..6));
                let place = ["Trash", "Spam"][rng.usize(..2)];
                let owner = rng.i64(1..=2);
                let found = rng.bool();
                let id = format!("{}{i}", if found { "f" } else { "d" });
                queue
                    .conn
                    .execute(
                        "INSERT INTO deletes VALUES (?, ?, ?, ?, ?, NULL)",
                        params![
                            owner,
                            id,
                            if found { "found" } else { "wait" },
                            header,
                            place
                        ],
                    )
                    .unwrap();
                if !found {
                    queue
                        .conn
                        .execute(
                            "INSERT INTO actions (account, remote_id, header, job, state)
                             VALUES (?, ?, ?, ?, 'failed')",
                            params![
                                owner,
                                format!("{}{i}", ["d", "x"][rng.usize(..2)]),
                                header,
                                json(&jobs::Job::Apply(Action::Trash {
                                    remote_id: id.clone()
                                }))
                                .unwrap()
                            ],
                        )
                        .unwrap();
                    jobs::hold_jobs(&queue.conn, AccountId(owner), &id, Some(&header), None)
                        .unwrap();
                }
            }
            let markers = queue.markers(account).unwrap();
            let alike = queue.alike(account, &markers).unwrap();
            for marker in &markers {
                let header = marker.header.as_deref().unwrap();
                let place = queue
                    .place_of_delete(account, &marker.remote_id)
                    .unwrap()
                    .unwrap();
                let mut found = queue.candidates(&alike, header, &place).unwrap();
                found.sort();
                let now: Vec<String> = queue
                    .conn
                    .prepare(
                        "SELECT remote_id FROM deletes WHERE account = ? AND header = ?
                         AND place = ? AND state = 'found' ORDER BY remote_id",
                    )
                    .unwrap()
                    .query_map(params![account.0, header, place], |r| r.get(0))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap();
                assert_eq!(found, now);
                let rival = queue.has_rival(&alike, marker).unwrap();
                let expected: bool = queue
                    .conn
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM actions
                         WHERE account = ? AND header = ? AND remote_id <> ?)",
                        params![account.0, header, marker.remote_id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(rival, expected);
                rivals += u32::from(rival);
                match &found[..] {
                    [one] if !rival => {
                        queue.release(account, marker, one).unwrap();
                        released += 1;
                    }
                    _ => drop(queue.drop_held(account, marker, true).unwrap()),
                }
            }
        }
        assert!(released > 50 && rivals > 50, "{released} {rivals}");
    }
}
