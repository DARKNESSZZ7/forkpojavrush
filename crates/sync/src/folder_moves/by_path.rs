//! The moves in an account where the id of a folder is its path (IMAP): the folder, the ones inside
//! and their mail get new ids (`paths.rs`).
//!
//! While a row waits, the store has the old ids and the new place. The ids change only when the
//! server was seen with the new paths, so each request is followed by a look at its list. The
//! caller holds the lock of the reads from before the request until the ids are saved.
//!
//! The delete of a folder is a move too, into Trash and perhaps with another name. Its undo is a
//! move and then a rename. What the server did before a stop can be each of these, also the delete
//! when the person pressed Undo in the meantime.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use hyperbox_core::contract::model::{AccountId, FolderRole, MailBackend};
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::{Change, is_name_in_trash};

use super::{Answer, Claim, FolderMove, Kind, current, not_finished, show_name};
use crate::account::Worker;
use crate::db::State;
use crate::paths::{FolderPaths, Pair, Progress};

/// Whether the ids of the folders are their paths.
pub(crate) fn has_paths(s: &State, account: AccountId) -> Result<bool> {
    let account = crate::local::account(s.store.as_ref(), account)?;
    Ok(matches!(account.mail.backend, MailBackend::Imap(_)))
}

/// The move that went out and did not end: the server can have all, half or nothing of it.
pub(crate) fn sent_by_path(s: &State, account: AccountId) -> Result<Option<FolderMove>> {
    if !has_paths(s, account)? {
        return Ok(None);
    }
    let rows = s.queue.folder_moves(account)?.into_iter();
    let mut sent = rows.filter(|row| row.sent && !row.kind.is_in_groups());
    Ok(sent.next().map(FolderMove::request))
}

/// An error that says nothing about this one folder.
fn stops_the_account(error: &Error) -> bool {
    matches!(
        error,
        Error::Offline(_) | Error::Auth(_) | Error::Blocked { .. } | Error::Storage(_)
    )
}

/// Whether the folder itself got a new id.
fn has(moved: &[Pair], remote_id: &str) -> bool {
    moved.iter().any(|(old, _)| old == remote_id)
}

impl Worker {
    /// After a stop or a lost answer: what the server did of the move that went out gets its new
    /// ids before anything else names them. A move that did not begin goes out in its turn.
    pub(crate) async fn find_sent_move(&self, paths: &Arc<dyn FolderPaths>) -> Result<()> {
        let account = self.account;
        let sent = self.db.call(move |s| sent_by_path(s, account)).await?;
        if let Some(sent) = sent
            // The other kinds look before they ask.
            && (sent.kind != Kind::Move || !self.moved_to_place(paths, &sent).await?.is_empty())
        {
            // The rest of it too: the subscriptions, and what is left at the old place. An error
            // of the server makes only the move wait, as the store has its paths then.
            let claim = Claim {
                row: sent,
                steps: true,
            };
            self.send_move(claim).await?;
        }
        self.paths_unsure.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// The request, and the new ids of each folder that the server has in the new place. `None`:
    /// the move is done and saved. Else the error, and whether the server did a part of it.
    pub(super) async fn move_path(
        &self,
        paths: &Arc<dyn FolderPaths>,
        sent: &FolderMove,
    ) -> Result<Option<(Error, bool)>> {
        let (id, parent) = (&sent.remote_id, sent.parent.as_deref());
        // From before the request: whoever comes after a stop of this call looks first.
        self.paths_unsure.store(true, Ordering::SeqCst);
        let mut again = false;
        let (answer, moved, arrived) = loop {
            let answer = match self.source.move_folder(id, parent).await {
                Ok(folder) if folder.parent == sent.parent => Ok(()),
                Ok(_) => Err(not_finished()),
                Err(error) if stops_the_account(&error) => {
                    // A first request that can have reached the server gives no error.
                    let unsure = again || sent.sent;
                    self.paths_unsure.store(unsure, Ordering::SeqCst);
                    return Ok(Some((error, again)));
                }
                Err(error) => Err(error),
            };
            let moved = self.moved_to_place(paths, sent).await?;
            let arrived = moved.iter().any(|(old, _)| old == id);
            if answer.is_ok() || !arrived || again {
                break (answer, moved, arrived);
            }
            // The folder is there and the end is not, for example its subscription. Only the old
            // id says what is left, so once more before the new one is saved.
            again = true;
        };
        let began = !moved.is_empty();
        let done = answer.is_ok() || arrived;
        if done || began {
            let progress = Progress {
                moved,
                named: None,
                ends: true,
                arrived: done.then(|| sent.clone()),
            };
            self.save_plan(paths, |_| Ok(progress)).await?;
        }
        self.paths_unsure.store(false, Ordering::SeqCst);
        Ok(match answer {
            Err(error) if !done => Some((error, began)),
            _ => None,
        })
    }

    async fn moved_to_place(
        &self,
        paths: &Arc<dyn FolderPaths>,
        sent: &FolderMove,
    ) -> Result<Vec<Pair>> {
        let change = Change::Parent(sent.parent.as_deref());
        self.moved_by(paths, &sent.remote_id, change).await
    }

    /// The delete. The result is the one of [`Self::move_path`].
    pub(super) async fn throw_path(
        &self,
        paths: &Arc<dyn FolderPaths>,
        sent: &FolderMove,
    ) -> Result<Option<(Error, bool)>> {
        // As in `move_path`.
        self.paths_unsure.store(true, Ordering::SeqCst);
        let mut sent = sent.clone();
        if sent.sent {
            let (moved, name) = self.found_in_trash(paths, &sent).await?;
            if has(&moved, &sent.remote_id) {
                self.save_arrived(paths, sent, moved, name).await?;
                return Ok(None);
            }
            self.follow(paths, &mut sent, moved).await?;
            // A move from before the delete can have gone out.
            let back = sent.back.clone();
            let back = Change::Parent(back.as_deref());
            let moved = self.new_paths(paths, &sent.remote_id, back).await?;
            self.follow(paths, &mut sent, moved).await?;
        }
        let refusal = match self.source.trash_folder(&sent.remote_id).await {
            Ok(Some(folder)) => {
                let into = Change::Into {
                    parent: folder.parent.as_deref(),
                    name: &folder.name,
                };
                let moved = self.moved_by(paths, &sent.remote_id, into).await?;
                self.save_arrived(paths, sent, moved, folder.name).await?;
                return Ok(None);
            }
            // Only a label has no place in Trash, and its delete is no row here.
            Ok(None) => Error::NotFound("The folder is gone.".into()),
            // The server can have done it: the row stays sent.
            Err(error) if stops_the_account(&error) => return Ok(Some((error, true))),
            Err(error) => error,
        };
        let (moved, name) = self.found_in_trash(paths, &sent).await?;
        if has(&moved, &sent.remote_id) {
            self.save_arrived(paths, sent, moved, name).await?;
            return Ok(None);
        }
        let began = !moved.is_empty();
        self.follow(paths, &mut sent, moved).await?;
        self.paths_unsure.store(false, Ordering::SeqCst);
        Ok(Some((refusal, began)))
    }

    /// The undo of a delete. The result is the one of [`Self::move_path`].
    pub(super) async fn restore_path(
        &self,
        paths: &Arc<dyn FolderPaths>,
        sent: &FolderMove,
    ) -> Result<Option<(Error, bool)>> {
        self.paths_unsure.store(true, Ordering::SeqCst);
        let mut sent = sent.clone();
        if sent.sent {
            // First the delete, which can have gone out last, then all of this undo or the half
            // without the name.
            let (moved, _) = self.found_in_trash(paths, &sent).await?;
            self.follow(paths, &mut sent, moved).await?;
            let (parent, name) = (sent.parent.clone(), sent.name.clone().unwrap_or_default());
            let all = Change::Into {
                parent: parent.as_deref(),
                name: &name,
            };
            for change in [all, Change::Parent(parent.as_deref())] {
                let moved = self.new_paths(paths, &sent.remote_id, change).await?;
                self.follow(paths, &mut sent, moved).await?;
            }
        }
        match self.ask_to_restore(&sent).await {
            Ok(Answer { folder, .. }) => {
                let into = Change::Into {
                    parent: folder.parent.as_deref(),
                    name: &folder.name,
                };
                let moved = self.moved_by(paths, &sent.remote_id, into).await?;
                self.save_arrived(paths, sent, moved, folder.name).await?;
                Ok(None)
            }
            Err(error) if stops_the_account(&error) => Ok(Some((error, true))),
            Err(error) => {
                let moved = self.moved_to_place(paths, &sent).await?;
                let began = !moved.is_empty();
                self.follow(paths, &mut sent, moved).await?;
                self.paths_unsure.store(false, Ordering::SeqCst);
                Ok(Some((error, began)))
            }
        }
    }

    /// Saves the new ids of a move that is not at its end.
    async fn follow(
        &self,
        paths: &Arc<dyn FolderPaths>,
        sent: &mut FolderMove,
        moved: Vec<Pair>,
    ) -> Result<()> {
        if moved.is_empty() {
            return Ok(());
        }
        if let Some((_, new)) = moved.iter().find(|(old, _)| *old == sent.remote_id) {
            sent.remote_id.clone_from(new);
        }
        let progress = Progress {
            moved,
            named: None,
            ends: true,
            arrived: None,
        };
        self.save_plan(paths, |_| Ok(progress)).await
    }

    /// The server has done `sent`, and the folder is called `name` now.
    async fn save_arrived(
        &self,
        paths: &Arc<dyn FolderPaths>,
        sent: FolderMove,
        moved: Vec<Pair>,
        name: String,
    ) -> Result<()> {
        let account = self.account;
        self.save_plan(paths, move |s| {
            let now = current(&s.queue, account, &sent)?;
            // Not when the person wants another place since.
            if now.is_some_and(|now| now.parent == sent.parent) {
                show_name(s, account, &sent.remote_id, &name)?;
            }
            Ok(Progress {
                moved,
                named: None,
                ends: true,
                arrived: Some(sent),
            })
        })
        .await?;
        self.paths_unsure.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// What the server moved into Trash of the folder of `sent`, and the name that it has there. A
    /// folder that the store knew in Trash is another one.
    async fn found_in_trash(
        &self,
        paths: &Arc<dyn FolderPaths>,
        sent: &FolderMove,
    ) -> Result<(Vec<Pair>, String)> {
        let account = self.account;
        let stored = self.db.call(move |s| s.store.folders(account)).await?;
        let trash = stored.iter().find(|f| f.role == Some(FolderRole::Trash));
        if let (Some(trash), Some(name)) = (trash, &sent.name) {
            let list = self.source.folders().await?;
            let trash = &trash.remote_id;
            let is_new = |f: &&RemoteFolder| {
                f.parent.as_ref() == Some(trash)
                    && is_name_in_trash(&f.name, name)
                    && stored.iter().all(|known| known.remote_id != f.remote_id)
            };
            for found in list.iter().filter(is_new) {
                let into = Change::Into {
                    parent: Some(trash),
                    name: &found.name,
                };
                let moved = self.moved_by(paths, &sent.remote_id, into).await?;
                if !moved.is_empty() {
                    return Ok((moved, found.name.clone()));
                }
            }
        }
        Ok((Vec::new(), String::new()))
    }

    /// As [`Self::moved_by`], for a request that perhaps never went out: a folder that the store
    /// knew on one of the paths is another one.
    async fn new_paths(
        &self,
        paths: &Arc<dyn FolderPaths>,
        remote_id: &str,
        change: Change<'_>,
    ) -> Result<Vec<Pair>> {
        let account = self.account;
        let moved = self.moved_by(paths, remote_id, change).await?;
        let stored = self.db.call(move |s| s.store.folders(account)).await?;
        let known = |(_, new): &Pair| stored.iter().any(|f| f.remote_id == *new);
        Ok(if moved.iter().any(known) {
            Vec::new()
        } else {
            moved
        })
    }

    async fn moved_by(
        &self,
        paths: &Arc<dyn FolderPaths>,
        remote_id: &str,
        change: Change<'_>,
    ) -> Result<Vec<Pair>> {
        match self.moved_paths(paths, remote_id, change).await {
            // No folder can have such a place, so none is there.
            Err(Error::NotFound(_) | Error::Rejected(_) | Error::Invalid(_)) => Ok(Vec::new()),
            moved => moved,
        }
    }
}
