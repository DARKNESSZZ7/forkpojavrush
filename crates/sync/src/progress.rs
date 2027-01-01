//! How far the large changes are ([`crate::Engine::change_folder`]), until the server has answered
//! for each of their emails.
//!
//! A change is a row of `folder_changes` with what ended so far. What still waits is not written
//! anywhere else: each job names its change (`actions.change`), and a job that waits in the
//! journal does too. So a restart, a new id of an email and a merge of jobs need no second list.
//!
//! How a job can leave a change:
//! - The server did it, or the email is gone: one more is done.
//! - The server refused it, or failed it until only the person can try again: one more is refused.
//! - Something newer took its place (a move to the trash, the opposite change, the Undo): the
//!   change does not wait for it any more, and has one email less.

use std::collections::HashMap;
use std::time::Duration;

use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::{AccountId, FolderId, Timestamp};
use rusqlite::{Connection, params};
use tokio::time::Instant;

use crate::Event;
use crate::account::Worker;
use crate::queue::{Db as _, Queue, json, parse};
use crate::whole_folder::{FolderChange, FolderChangeId};

/// `undo`: NULL when nobody can undo the change. `ended`: every email has its answer, and only the
/// Undo needs the row. The rows from before this version were only for an Undo of the last run.
pub const SCHEMA: &str = "
DROP TABLE folder_changes;
CREATE TABLE folder_changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account INTEGER NOT NULL,
    folder INTEGER NOT NULL,
    change TEXT NOT NULL,
    since INTEGER NOT NULL,
    undo TEXT,
    done INTEGER NOT NULL DEFAULT 0,
    refused INTEGER NOT NULL DEFAULT 0,
    ended INTEGER NOT NULL DEFAULT 0
);
ALTER TABLE actions ADD COLUMN change INTEGER;
CREATE INDEX actions_by_change ON actions (change) WHERE change IS NOT NULL;
";

/// The app hears of the progress of an account at most this often, and of each end.
const EVERY: Duration = Duration::from_millis(300);

/// A change of a whole folder that the server has not finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LargeChange {
    pub id: FolderChangeId,
    pub folder: FolderId,
    pub change: FolderChange,
    /// All its emails. Less when something newer took the place of the change for some.
    pub emails: usize,
    /// The server confirmed these, or they were gone.
    pub done: usize,
    /// The server refused these, and they stay as they were. Also the ones that it failed to
    /// change, which the person can try again.
    pub refused: usize,
    pub since: Timestamp,
    /// Each email has its answer. Only [`Event::LargeChange`] says it: then the record goes.
    pub ended: bool,
}

/// How a job of a large change ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    Done,
    Refused,
}

/// What the app heard last.
#[derive(Default)]
pub(crate) struct Told {
    at: Option<Instant>,
    numbers: HashMap<FolderChangeId, (usize, usize, usize)>,
}

/// One job of `change` ended.
pub(crate) fn count(conn: &Connection, change: Option<i64>, ended: Ended) -> Result<()> {
    let Some(change) = change else {
        return Ok(());
    };
    let (done, refused) = match ended {
        Ended::Done => (1, 0),
        Ended::Refused => (0, 1),
    };
    conn.prepare_cached(
        "UPDATE folder_changes SET done = done + ?, refused = refused + ? WHERE id = ?",
    )
    .db()?
    .execute(params![done, refused, change])
    .db()
    .map(drop)
}

/// The start of a change, before its jobs. `undo`: what its Undo needs.
pub(crate) fn start(
    conn: &Connection,
    account: AccountId,
    folder: FolderId,
    change: FolderChange,
    since: Timestamp,
    undo: Option<String>,
) -> Result<FolderChangeId> {
    conn.execute(
        "INSERT INTO folder_changes (account, folder, change, since, undo) VALUES (?, ?, ?, ?, ?)",
        params![account.0, folder.0, json(&change)?, since, undo],
    )
    .db()?;
    Ok(FolderChangeId {
        account,
        id: conn.last_insert_rowid(),
    })
}

/// The change did not happen.
pub(crate) fn drop_change(conn: &Connection, id: FolderChangeId) -> Result<()> {
    conn.execute("DELETE FROM folder_changes WHERE id = ?", [id.id])
        .db()
        .map(drop)
}

/// After a start: nobody can undo a change of the last run. What waits goes on.
pub(crate) fn recover(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM folder_change_items;
         DELETE FROM folder_changes WHERE ended;
         UPDATE folder_changes SET undo = NULL;",
    )
    .db()
}

impl Queue {
    /// The changes that the server has not finished, the oldest first. `None`: of all accounts.
    pub(crate) fn large_changes(&self, account: Option<AccountId>) -> Result<Vec<LargeChange>> {
        let mut select = self
            .conn
            .prepare_cached(
                "SELECT id, account, folder, change, since, done, refused,
                     (SELECT count(*) FROM actions a WHERE a.change = c.id)
                     + (SELECT count(*) FROM action_edits e
                        WHERE json_extract(e.edit, '$.submit.change') = c.id)
                 FROM folder_changes c
                 WHERE NOT ended AND (?1 IS NULL OR account = ?1) ORDER BY id",
            )
            .db()?;
        let mut rows = select.query([account.map(|a| a.0)]).db()?;
        let mut changes = Vec::new();
        while let Some(row) = rows.next().db()? {
            let count = |column| row.get::<_, u32>(column).db().map(|n| n as usize);
            let (done, refused, waiting) = (count(5)?, count(6)?, count(7)?);
            changes.push(LargeChange {
                id: FolderChangeId {
                    account: AccountId(row.get(1).db()?),
                    id: row.get(0).db()?,
                },
                folder: FolderId(row.get(2).db()?),
                change: parse(&row.get::<_, String>(3).db()?)?,
                emails: done + refused + waiting,
                done,
                refused,
                since: row.get(4).db()?,
                ended: waiting == 0,
            });
        }
        Ok(changes)
    }

    /// [`Self::large_changes`] of an account. The record of each one that ended goes, as far as no
    /// Undo needs it.
    fn end_large_changes(&mut self, account: AccountId) -> Result<Vec<LargeChange>> {
        let changes = self.large_changes(Some(account))?;
        if changes.iter().any(|change| change.ended) {
            let tx = self.conn.transaction().db()?;
            for change in changes.iter().filter(|change| change.ended) {
                tx.execute(
                    "UPDATE folder_changes SET ended = 1 WHERE id = ?",
                    [change.id.id],
                )
                .db()?;
            }
            tx.execute(
                "DELETE FROM folder_changes WHERE ended AND undo IS NULL",
                [],
            )
            .db()?;
            tx.commit().db()?;
        }
        Ok(changes)
    }

    /// The Undo took the change back: its jobs go on for the Undo, not for the change.
    pub(crate) fn leave_large_change(&self, id: FolderChangeId) -> Result<()> {
        self.conn
            .execute("UPDATE actions SET change = NULL WHERE change = ?", [id.id])
            .db()
            .map(drop)
    }
}

impl Worker {
    /// Tells the app how far the large changes of the account are, when it is not too soon after
    /// the last time. `now`: also when it is, because perhaps nothing more comes.
    pub(crate) async fn tell_progress(&self, now: bool) {
        // Until the last event: else the numbers of one lane, read before the end of a change,
        // come after the end that the other lane told, and nothing ends the change again.
        let mut told = self.told.lock().await;
        self.tell(&mut told, now).await;
    }

    /// No more job is ready: the deletes that did not happen give one message, then the progress.
    pub(crate) async fn tell_end_of_queue(&self) {
        let mut told = self.told.lock().await;
        self.tell_refused_deletes();
        self.tell(&mut told, true).await;
    }

    fn tell_refused_deletes(&self) {
        let refused = self.refused().take();
        if let Some(error) = refused {
            let account = self.account;
            self.emit(Event::DeleteRefused { account, error });
        }
    }

    async fn tell(&self, told: &mut Told, now: bool) {
        if !now && told.at.is_some_and(|at| at.elapsed() < EVERY) {
            return;
        }
        told.at = Some(Instant::now());
        let account = self.account;
        let changes = (self.db).call(move |s| s.queue.end_large_changes(account));
        let changes = match changes.await {
            Ok(changes) => changes,
            Err(e) => {
                log::warn!("account {}: the progress of a change: {e}", account.0);
                return;
            }
        };
        // The refusal comes before the end of its change: what the app hears after an end is not
        // about that change.
        if changes.iter().any(|change| change.ended) {
            self.tell_refused_deletes();
        }
        for change in changes {
            let numbers = (change.emails, change.done, change.refused);
            let before = match change.ended {
                true => told.numbers.remove(&change.id),
                false => told.numbers.insert(change.id, numbers),
            };
            // A change of no email is none.
            let news = match change.ended {
                true => before.is_some() || change.emails > 0,
                false => before != Some(numbers),
            };
            if news {
                self.emit(Event::LargeChange(change));
            }
        }
    }
}

#[cfg(test)]
mod tests;
