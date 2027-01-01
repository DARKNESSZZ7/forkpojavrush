//! The delete of a folder in an account with real folders, and its undo.
//!
//! The undo works at each moment: before the request it only takes the row away, and later it is a
//! row of its own ([`Kind::Restore`]) that waits for the answer to the delete.
//!
//! What a folder inside Trash is: only the folder with the role Trash counts as Trash. One inside
//! it has no role, so the local search and "All mail" have its mail, and the Unified Inbox does not.

use hyperbox_core::contract::model::{AccountId, FolderId, FolderRole};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::{EXISTS, deletable, is_inside, same};
use rusqlite::params;

use super::groups::{DeleteWay, way};
use super::{Answer, FolderMove, Kind, groups, not_finished};
use crate::DeletedFolder;
use crate::account::Worker;
use crate::db::State;
use crate::label_deletes::after_undo;
use crate::new_folders::as_remote;
use crate::queue::{Db as _, Queue};

impl FolderMove {
    /// This row for a folder that leaves the place where the row puts it. One that is perhaps in
    /// Trash already needs its old name back in each other place.
    pub(super) fn away(self) -> Self {
        let in_trash = self.kind == Kind::Restore || (self.kind == Kind::Trash && self.sent);
        Self {
            kind: if in_trash { Kind::Restore } else { Kind::Move },
            attempts: 0,
            // The delete in groups waited for its undo.
            next_at: if self.kind == Kind::Groups {
                0
            } else {
                self.next_at
            },
            ..self
        }
    }
}

impl Queue {
    fn folder_move(&self, account: AccountId, remote_id: &str) -> Result<Option<FolderMove>> {
        let rows = self.folder_moves(account)?;
        Ok(rows.into_iter().find(|m| m.remote_id == remote_id))
    }

    fn add_folder_move(
        &self,
        account: AccountId,
        remote_id: &str,
        (old, parent): (Option<&str>, Option<&str>),
        (kind, name): (Kind, &str),
        next_at: i64,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO folder_moves (account, remote_id, old_parent, parent, kind, name, back, next_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?3, ?7)",
                params![
                    account.0,
                    remote_id,
                    old,
                    parent,
                    kind as i64,
                    name,
                    next_at
                ],
            )
            .db()
            .map(drop)
    }
}

/// Puts a folder into Trash in the store and lets it wait for the server, or for the end of its
/// undo ([`groups`]).
pub(crate) fn delete(
    s: &mut State,
    account: AccountId,
    folder: FolderId,
    now_ms: i64,
) -> Result<DeletedFolder> {
    let folders = s.store.folders(account)?;
    let now = folders.iter().find(|f| f.id == folder);
    let now = now.ok_or_else(|| Error::NotFound("The folder is not there any more.".into()))?;
    let mut list = as_remote(&folders);
    let place = deletable(&list, &now.remote_id)?.parent.clone();
    let trash = list.iter().find(|f| f.role == Some(FolderRole::Trash));
    let trash = trash.ok_or_else(|| Error::Rejected("This account has no Trash.".into()))?;
    let trash = trash.remote_id.clone();
    if is_inside(&list, &now.remote_id, &trash) {
        return Err(Error::Rejected("This folder is in Trash already.".into()));
    }

    let refuses = s.queue.without_folders_in_trash()?.contains(&account);
    let record = crate::local::account(s.store.as_ref(), account)?;
    let in_groups = way(&record, &folders, now, refuses) == DeleteWay::Groups;
    let (kind, next_at) = if in_groups {
        (Kind::Groups, after_undo(now_ms))
    } else {
        (Kind::Trash, 0)
    };
    // The queue first: after a stop between the two, the next sync puts the folder into Trash.
    match s.queue.folder_move(account, &now.remote_id)? {
        // The undo of an earlier delete did not go out.
        Some(row) if !row.sent && row.old_parent.as_ref() == Some(&trash) => {
            s.queue.end_folder_move(row.id)?;
        }
        // Nobody knows the place of the folder on the server, and the row would forget what went
        // out.
        Some(row) if row.sent && (in_groups || row.kind == Kind::Detour) => {
            return Err(not_finished());
        }
        Some(row) => s.queue.save_folder_move(
            account,
            &FolderMove {
                parent: Some(trash.clone()),
                attempts: 0,
                next_at,
                kind,
                name: Some(now.name.clone()),
                back: place,
                ..row
            },
        )?,
        None => s.queue.add_folder_move(
            account,
            &now.remote_id,
            (place.as_deref(), Some(&trash)),
            (kind, &now.name),
            next_at,
        )?,
    }
    let groups = match in_groups {
        true => (s.queue.folder_move(account, &now.remote_id)?).map(|row| row.id),
        false => None,
    };
    let row = list.iter_mut().find(|f| f.remote_id == now.remote_id);
    row.expect("`deletable` found it").parent = Some(trash);
    s.store.set_folders(account, &list)?;
    Ok(DeletedFolder {
        folder,
        name: now.name.clone(),
        parent: now.parent,
        labels: None,
        groups,
    })
}

/// Takes a folder out of Trash again, with its old name. Its old place can be gone, or be in Trash
/// too: then it goes to the top level.
pub(crate) fn restore(s: &mut State, account: AccountId, deleted: &DeletedFolder) -> Result<()> {
    let folders = s.store.folders(account)?;
    let now = folders.iter().find(|f| f.id == deleted.folder);
    let now = now.ok_or_else(|| Error::NotFound("The folder is not there any more.".into()))?;
    let mut list = as_remote(&folders);
    let trash = list.iter().find(|f| f.role == Some(FolderRole::Trash));
    let trash = trash.map(|f| f.remote_id.clone()).unwrap_or_default();
    if !is_inside(&list, &now.remote_id, &trash) {
        // Somebody took it out already.
        return Ok(());
    }
    let place = folders.iter().find(|f| Some(f.id) == deleted.parent);
    let place = place.map(|f| f.remote_id.clone());
    let place = place.filter(|place| {
        !is_inside(&list, place, &trash) && !is_inside(&list, place, &now.remote_id)
    });
    let near = |f: &&_| is_beside(f, place.as_deref(), &now.remote_id);
    if (list.iter().filter(near)).any(|f| same(&f.name, &deleted.name)) {
        return Err(Error::Rejected(EXISTS.into()));
    }

    match s.queue.folder_move(account, &now.remote_id)? {
        Some(row) if row.kind == Kind::Emptying => return Err(groups::goes()),
        Some(row) if !row.sent && row.old_parent == place => s.queue.end_folder_move(row.id)?,
        Some(row) => s.queue.save_folder_move(
            account,
            &FolderMove {
                parent: place.clone(),
                name: Some(deleted.name.clone()),
                ..row.away()
            },
        )?,
        None => {
            let here = list.iter().find(|f| f.remote_id == now.remote_id);
            s.queue.add_folder_move(
                account,
                &now.remote_id,
                (here.and_then(|f| f.parent.as_deref()), place.as_deref()),
                (Kind::Restore, &deleted.name),
                0,
            )?;
        }
    }
    let row = list.iter_mut().find(|f| f.remote_id == now.remote_id);
    let row = row.expect("the store has it");
    row.parent = place;
    row.name.clone_from(&deleted.name);
    s.store.set_folders(account, &list).map(drop)
}

fn is_beside(
    f: &hyperbox_core::contract::source::RemoteFolder,
    parent: Option<&str>,
    id: &str,
) -> bool {
    f.parent.as_deref() == parent && f.remote_id != id
}

pub(super) fn is_taken(error: &Error) -> bool {
    matches!(error, Error::Rejected(message) if message == EXISTS)
}

/// Whether the delete of a folder called `name` in `parent` waits: the server has the name still.
pub(crate) fn has_name(
    s: &State,
    account: AccountId,
    parent: Option<&str>,
    name: &str,
) -> Result<bool> {
    let rows = s.queue.folder_moves(account)?;
    Ok(rows.iter().any(|row| {
        row.kind == Kind::Trash
            && row.old_parent.as_deref() == parent
            && row.name.as_deref().is_some_and(|old| same(old, name))
    }))
}

impl Worker {
    /// The move, then the old name. A stop between the two is no problem: the move is then no
    /// request, and the name is still another one.
    pub(super) async fn ask_to_restore(&self, sent: &FolderMove) -> Result<Answer> {
        let (id, parent) = (&sent.remote_id, sent.parent.as_deref());
        let list = self.source.folders().await?;
        let gone = || Error::NotFound("The server does not have this folder.".into());
        let now = list.iter().find(|f| f.remote_id == *id).ok_or_else(gone)?;
        let name = sent.name.as_ref().unwrap_or(&now.name);
        // The move looks only at the name that the folder has in Trash.
        let near = |f: &&_| is_beside(f, parent, id);
        if list.iter().filter(near).any(|f| same(&f.name, name)) {
            return Err(Error::Rejected(EXISTS.into()));
        }
        let was = Some(now.name.clone());
        let moved = self.source.move_folder(id, parent).await?;
        if moved.name == *name {
            return Ok(Answer { folder: moved, was });
        }
        match self.source.rename_folder(&moved.remote_id, name).await {
            Ok(folder) => Ok(Answer { folder, was }),
            // It is out of Trash, and that is what the person asked for.
            Err(error @ (Error::Rejected(_) | Error::Invalid(_))) => {
                log::warn!(
                    "account {}: a folder from Trash keeps its new name: {error}",
                    self.account.0
                );
                Ok(Answer { folder: moved, was })
            }
            Err(error) => Err(error),
        }
    }
}
