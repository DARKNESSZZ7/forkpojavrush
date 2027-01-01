//! The mail of a folder that left the folder list of a Graph Account. The store keeps such a
//! Message without a folder: no list shows it, but a search finds it. IMAP and JMAP name these
//! Messages in their changes; Graph only stops to list the folder.
//!
//! A Message without a folder can also be on its way: it moved to the Inbox before its old
//! folder went, and the pages did not say it yet. Removed too early, it comes back as new mail.
//! So the ids are kept in the queue file from the moment the folder leaves, and a Message goes
//! at the end of the first round that began after that. The round in which the folder left does
//! not count: when it goes on after a restart, it read the Inbox before the move. Until then,
//! and while a folder does not open or a change of the Message waits, it stays.

use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::{AccountId, Folder, FolderId, MailBackend};
use hyperbox_core::contract::source::RemoteFolder;

use crate::Event;
use crate::account::Worker;
use crate::db::State;
use crate::queue::{Db as _, Queue};
use crate::syncing::{SWEEP_CHUNK, sweep_chunk};

/// `settled`: a round ended after the folder left. Made at each open of the queue file
/// (`Queue::open`), so an older Hyperbox still opens the file.
pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS departed (
    account INTEGER NOT NULL,
    remote_id TEXT NOT NULL,
    settled INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account, remote_id)
) WITHOUT ROWID;";

impl Queue {
    fn add_departed(&mut self, account: AccountId, ids: &[String]) -> Result<()> {
        let tx = self.conn.transaction().db()?;
        {
            let mut add = tx
                .prepare_cached(
                    "INSERT INTO departed (account, remote_id) VALUES (?, ?)
                     ON CONFLICT DO UPDATE SET settled = 0",
                )
                .db()?;
            for id in ids {
                add.execute((account.0, id)).db()?;
            }
        }
        tx.commit().db()
    }

    fn settled_departed(&self, account: AccountId) -> Result<Vec<String>> {
        self.conn
            .prepare_cached("SELECT remote_id FROM departed WHERE account = ? AND settled")
            .db()?
            .query_map([account.0], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
    }

    fn settle_departed(&mut self, account: AccountId) -> Result<()> {
        self.conn
            .prepare_cached("UPDATE departed SET settled = 1 WHERE account = ? AND NOT settled")
            .db()?
            .execute([account.0])
            .db()
            .map(drop)
    }

    fn forget_departed(&mut self, account: AccountId, ids: &[String]) -> Result<()> {
        let tx = self.conn.transaction().db()?;
        {
            let mut forget = tx
                .prepare_cached("DELETE FROM departed WHERE account = ? AND remote_id = ?")
                .db()?;
            for id in ids {
                forget.execute((account.0, id)).db()?;
            }
        }
        tx.commit().db()
    }
}

/// Keeps the ids of the mail in the folders of `before` that are not in `now`. Before the store
/// takes the new list: after it, nothing says which Messages were in them.
pub(crate) fn note(
    s: &mut State,
    account: AccountId,
    before: &[Folder],
    now: &[RemoteFolder],
) -> Result<()> {
    let left = |f: &&Folder| !now.iter().any(|n| n.remote_id == f.remote_id);
    let mut left = before.iter().filter(left).peekable();
    if left.peek().is_none() {
        return Ok(());
    }
    let profile = crate::local::account(s.store.as_ref(), account)?;
    if !matches!(profile.mail.backend, MailBackend::Graph) {
        return Ok(());
    }
    for folder in left {
        let ids = s.store.folder_head(account, &folder.remote_id, u32::MAX)?;
        s.queue.add_departed(account, &ids)?;
    }
    Ok(())
}

/// Deletes those of `ids` that have no folder. Returns whether it removed any.
fn remove(s: &mut State, account: AccountId, mut ids: Vec<String>) -> Result<bool> {
    let waiting = s.queue.pending(account, &ids)?;
    ids.retain(|id| !waiting.contains(id));
    let mut without_folder = Vec::new();
    for id in &ids {
        let state = s.store.message_state(account, id)?;
        if state.is_some_and(|(_, folders)| folders.is_empty()) {
            without_folder.push(id.clone());
        }
    }
    let removed = sweep_chunk(s, account, &without_folder, &[], s.queue.last_finished()?)?;
    s.queue.forget_departed(account, &ids)?;
    Ok(removed)
}

impl Worker {
    /// The end of a round. A folder that did not open in it can hold any of these Messages.
    pub(crate) async fn remove_departed(&self, unopened: &[FolderId]) -> Result<()> {
        if !unopened.is_empty() {
            return Ok(());
        }
        let account = self.account;
        let ids = self
            .db
            .call(move |s| s.queue.settled_departed(account))
            .await?;
        let mut removed = false;
        // In chunks, so app reads do not wait for one long store call.
        for ids in ids.chunks(SWEEP_CHUNK) {
            let ids = ids.to_vec();
            removed |= self.db.call(move |s| remove(s, account, ids)).await?;
        }
        self.db
            .call(move |s| s.queue.settle_departed(account))
            .await?;
        if removed {
            self.emit(Event::ThreadsChanged { account });
        }
        Ok(())
    }
}
