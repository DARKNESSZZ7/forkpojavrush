//! Mail that an older Hyperbox left in Trash and Spam. An IMAP server gives a moved Message a new
//! UID, and a Message that another program deleted before the next sync had a UID that no sync
//! knew. So its row stayed. The sync corrects that now, but it cannot name the rows from before.
//! The server is asked about them once for each Account.

use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::{AccountId, FolderId, FolderRole, MailBackend};
use hyperbox_core::contract::source::Change;

use crate::db::State;
use crate::queue::{Db as _, Queue};

/// The Accounts that the server was asked about. Made at each open of the queue file
/// (`Queue::open`), so an older Hyperbox still opens the file.
pub(crate) const SCHEMA: &str =
    "CREATE TABLE IF NOT EXISTS leftovers_checked (account INTEGER PRIMARY KEY);";

impl Queue {
    pub(crate) fn leftovers_checked(&self, account: AccountId) -> Result<bool> {
        self.conn
            .prepare_cached("SELECT 1 FROM leftovers_checked WHERE account = ?")
            .db()?
            .exists([account.0])
            .db()
    }

    pub(crate) fn set_leftovers_checked(&mut self, account: AccountId) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO leftovers_checked (account) VALUES (?)",
                [account.0],
            )
            .db()
            .map(drop)
    }
}

/// The ids of Trash and Spam on the server. `None` when there is nothing to do: another
/// provider, or an Account that is done. A Folder that did not open is asked in a later sync.
pub(crate) fn unchecked(
    s: &State,
    account: AccountId,
    unopened: &[FolderId],
) -> Result<Option<Vec<String>>> {
    let profile = crate::local::account(s.store.as_ref(), account)?;
    if !matches!(profile.mail.backend, MailBackend::Imap(_))
        || s.queue.leftovers_checked(account)?
    {
        return Ok(None);
    }
    let folders = thrown_away(s, account)?;
    if folders.iter().any(|(id, _)| unopened.contains(id)) {
        return Ok(None);
    }
    Ok(Some(
        folders.into_iter().map(|(_, folder)| folder).collect(),
    ))
}

/// Keeps what the server says is gone, except Messages that got a job or another Folder while
/// it answered.
pub(crate) fn gone(s: &State, account: AccountId, changes: Vec<Change>) -> Result<Vec<Change>> {
    let ids = changes.into_iter().filter_map(|change| match change {
        Change::Deleted { remote_id } => Some(remote_id),
        _ => None,
    });
    let ids = asked(s, account, ids.collect())?;
    let deleted = ids.into_iter();
    Ok(deleted
        .map(|remote_id| Change::Deleted { remote_id })
        .collect())
}

/// Trash and Spam: their ids here and on the server.
fn thrown_away(s: &State, account: AccountId) -> Result<Vec<(FolderId, String)>> {
    let folders = s.store.folders(account)?.into_iter();
    Ok(folders
        .filter(|f| matches!(f.role, Some(FolderRole::Trash | FolderRole::Spam)))
        .map(|f| (f.id, f.remote_id))
        .collect())
}

/// Those of `ids` that the server is asked about: they are in no other Folder and wait for no job.
/// Each id is a look in the store: give a part of a Folder in one call.
pub(crate) fn asked(s: &State, account: AccountId, mut ids: Vec<String>) -> Result<Vec<String>> {
    let waiting = s.queue.pending(account, &ids)?;
    let there = thrown_away(s, account)?;
    let mut kept = Vec::new();
    ids.retain(|id| !waiting.contains(id));
    for id in ids {
        let state = s.store.message_state(account, &id)?;
        let folders = state.map(|(_, folders)| folders).unwrap_or_default();
        let only = folders.iter().all(|f| there.iter().any(|(t, _)| t == f));
        if only && !folders.is_empty() {
            kept.push(id);
        }
    }
    Ok(kept)
}
