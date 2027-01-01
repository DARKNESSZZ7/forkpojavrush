//! Finished changes: what the server did, kept until a sync that began later has ended well.
//!
//! An answer that was asked for before a change was done can still have the old state. Without
//! this list, the page that saves it would bring a moved email back, because its job is gone from
//! the queue. So the end of a job writes a row here, in the transaction that removes the job.
//!
//! The id of a row is the moment of the end: a number that only grows, also when rows go. A read
//! takes the newest number before its request ([`Queue::asked`]):
//! - the change ended after that ([`Asked::after`]): it goes on top of the answer;
//! - it ended before: the server has it, and the server wins. Only the page of a sync that has
//!   more pages can be older than its request (Gmail's history gives the labels as they were at
//!   each event), so there the change stays on top too.
//!
//! What a finished change covers can also be a newer change of another device. So the Message is
//! asked for at the end of the next sync ([`Queue::rechecks`]).
//!
//! The reads of one Account run one after another (`Signals::reads`), so no answer from before
//! a change is still on its way when a sync that began after the change ends.

use std::collections::{HashMap, HashSet};

use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::{AccountId, Flags, FolderId};
use hyperbox_core::contract::source::Action;
use rusqlite::{Connection, OptionalExtension, params};

use crate::delta::{self, Places};
use crate::queue::{Db, Queue, json, parse};

/// `gone`: the server has no such `remote_id` any more (an IMAP move gives a new one). `folders`:
/// the local Folders that the change touched.
pub const SCHEMA: &str = "
CREATE TABLE finished (
    -- AUTOINCREMENT: the number of a removed row never comes again.
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account INTEGER NOT NULL, remote_id TEXT NOT NULL,
    action TEXT NOT NULL, gone INTEGER NOT NULL, folders TEXT NOT NULL
);
CREATE INDEX finished_by_account ON finished (account);
CREATE INDEX finished_by_message ON finished (account, remote_id);
";

/// The most rows, for all Accounts together: about 25 MB. A sync that never ends well (a server
/// that always fails, a Folder that never opens) would collect them for ever. Only an answer that
/// is older than this many changes can then show an old state for a moment.
const MOST: i64 = 100_000;

/// Rows that one step of [`Queue::forget_finished`] looks at: every Account waits for it.
const FORGET_TOGETHER: usize = 1000;

/// When an answer was asked for ([`Queue::asked`]).
#[derive(Clone, Copy)]
pub(crate) struct Asked {
    /// The last finished change before the request.
    pub after: i64,
    /// More pages of the same sync follow.
    pub more: bool,
}

struct Change {
    id: i64,
    action: Action,
    gone: bool,
}

/// The finished changes that go on top of a page.
#[derive(Default)]
pub(crate) struct Finished {
    changes: HashMap<String, Vec<Change>>,
    after: i64,
    /// An email is in one Folder only (Outlook).
    one_folder: bool,
}

impl Finished {
    fn of(&self, remote: &str) -> &[Change] {
        self.changes.get(remote).map_or(&[], Vec::as_slice)
    }

    pub fn has(&self, remote: &str) -> bool {
        self.changes.contains_key(remote)
    }

    /// All its changes ended before the request, so an answer that they do not alter is the
    /// state of the server.
    pub fn before(&self, remote: &str) -> bool {
        self.of(remote).iter().all(|c| c.id <= self.after)
    }

    /// The Messages whose id went after the request.
    pub fn gone(&self) -> Vec<String> {
        let gone = |c: &Change| c.gone && c.id > self.after;
        let changes = self.changes.iter();
        changes
            .filter(|(_, changes)| changes.iter().any(gone))
            .map(|(remote, _)| remote.clone())
            .collect()
    }

    /// The server took a move of this id after the request, so the Message was there then.
    pub fn moved(&self, remote: &str) -> bool {
        self.of(remote).iter().any(|c| {
            c.id > self.after
                && !c.gone
                && matches!(c.action, Action::Move { .. } | Action::Trash { .. })
        })
    }

    /// The person deleted it for good.
    pub fn deleted(&self, remote: &str) -> bool {
        let mut changes = self.of(remote).iter();
        changes.any(|c| matches!(c.action, Action::Delete { .. }))
    }

    pub fn flags(&self, remote: &str, flags: Flags) -> Flags {
        self.of(remote).iter().fold(flags, |flags, change| {
            delta::flags_after(flags, std::slice::from_ref(&change.action))
        })
    }

    pub fn folders(&self, remote: &str, folders: Vec<FolderId>, places: &Places) -> Vec<FolderId> {
        self.of(remote).iter().fold(folders, |folders, change| {
            let from = match &change.action {
                Action::Move { add, .. } if self.one_folder && !add.is_empty() => Vec::new(),
                _ => folders,
            };
            delta::folders_after(from, std::slice::from_ref(&change.action), places)
        })
    }
}

/// Notes the end of a change in the transaction that removes its job.
pub(crate) fn note(
    tx: &Connection,
    account: AccountId,
    remote: &str,
    action: &Action,
    gone: bool,
    folders: &[FolderId],
) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO finished (account, remote_id, action, gone, folders) VALUES (?, ?, ?, ?, ?)",
    )
    .db()?
    .execute(params![
        account.0,
        remote,
        json(action)?,
        gone,
        json(&folders)?
    ])
    .db()?;
    tx.prepare_cached("DELETE FROM finished WHERE id <= ?")
        .db()?
        .execute([tx.last_insert_rowid() - MOST])
        .db()
        .map(drop)
}

/// The end of the next good sync asks the server for this Message. `known`: the server has this
/// id, so no answer costs no full sync.
pub(crate) fn ask(
    conn: &Connection,
    account: AccountId,
    remote: &str,
    kind: &str,
    known: bool,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT OR IGNORE INTO action_reconcile (account, remote_id, kind, scanned)
         VALUES (?, ?, ?, ?)",
    )
    .db()?
    .execute(params![account.0, remote, kind, known])
    .db()
    .map(drop)
}

impl Queue {
    /// [`ask`] for those of these Messages that have a change which is not done.
    pub(crate) fn ask_for_pending(&self, account: AccountId, remotes: &[String]) -> Result<()> {
        for remote in self.pending(account, remotes)? {
            ask(&self.conn, account, &remote, "folders", true)?;
        }
        Ok(())
    }

    /// The start of a read: call it before the request goes out.
    pub(crate) fn asked(&self) -> Result<Asked> {
        let after = self.last_finished()?;
        Ok(Asked { after, more: false })
    }

    /// The number of the last finished change of all Accounts.
    pub(crate) fn last_finished(&self) -> Result<i64> {
        self.conn
            .prepare_cached("SELECT seq FROM sqlite_sequence WHERE name = 'finished'")
            .db()?
            .query_row([], |r| r.get(0))
            .optional()
            .db()
            .map(Option::unwrap_or_default)
    }

    /// The finished changes of these Messages that go on top of an answer, in order.
    pub(crate) fn finished(
        &self,
        account: AccountId,
        remotes: &[&str],
        asked: Asked,
        one_folder: bool,
    ) -> Result<Finished> {
        let from = if asked.more { 0 } else { asked.after };
        let rows: Vec<(i64, String, String, bool)> = self
            .conn
            .prepare_cached(
                "SELECT id, remote_id, action, gone FROM finished INDEXED BY finished_by_message
                 WHERE account = ? AND remote_id IN (SELECT value FROM json_each(?)) AND id > ?
                 ORDER BY id",
            )
            .db()?
            .query_map(params![account.0, json(&remotes)?, from], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        let mut finished = Finished {
            after: asked.after,
            one_folder,
            ..Finished::default()
        };
        for (id, remote, action, gone) in rows {
            let action = parse(&action)?;
            let changes = finished.changes.entry(remote).or_default();
            changes.push(Change { id, action, gone });
        }
        Ok(finished)
    }

    /// Those of these Messages with a change that ended after `after`.
    pub(crate) fn finished_since(
        &self,
        account: AccountId,
        remotes: &[String],
        after: i64,
    ) -> Result<HashSet<String>> {
        self.conn
            .prepare_cached(
                "SELECT DISTINCT remote_id FROM finished INDEXED BY finished_by_message
                 WHERE account = ? AND remote_id IN (SELECT value FROM json_each(?)) AND id > ?",
            )
            .db()?
            .query_map(params![account.0, json(&remotes)?, after], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
    }

    /// One step of the end of a good sync that began after the change `until`: removes finished
    /// changes from the one after `from`. The ones of a Folder that did not open stay, and so do
    /// the ones of a Message that the server still has to be asked for. Returns where the next
    /// step begins, `None` at the end.
    pub(crate) fn forget_finished(
        &self,
        account: AccountId,
        from: i64,
        until: i64,
        unopened: &[FolderId],
    ) -> Result<Option<i64>> {
        let last: Option<i64> = self
            .conn
            .prepare_cached(
                "SELECT max(id) FROM (SELECT id FROM finished
                 WHERE account = ? AND id > ? AND id <= ? ORDER BY id LIMIT ?)",
            )
            .db()?
            .query_row(
                params![account.0, from, until, FORGET_TOGETHER as i64],
                |r| r.get(0),
            )
            .db()?;
        let Some(last) = last else {
            return Ok(None);
        };
        self.conn
            .prepare_cached(
                "DELETE FROM finished WHERE account = ?1 AND id > ?2 AND id <= ?3
                 AND NOT EXISTS (SELECT 1 FROM action_reconcile r
                     WHERE r.account = ?1 AND r.remote_id = finished.remote_id)
                 AND (?4 = '[]' OR NOT EXISTS (SELECT 1 FROM json_each(finished.folders)
                     WHERE value IN (SELECT value FROM json_each(?4))))",
            )
            .db()?
            .execute(params![account.0, from, last, json(&unopened)?])
            .db()?;
        Ok(Some(last))
    }
}
