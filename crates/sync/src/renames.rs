//! A new name of a Folder. The server gives it, so this waits and does not work offline.
//!
//! A rename that began must end, also after a stop: in Gmail each label inside has its own
//! request. So a row stands here from before the call until the end or an error. Each sync
//! tries to finish it before it asks for the folders. When the server fails, the sync goes on
//! and the folders of the rename keep their places, so the store never gets half of it.
//!
//! A list that the server wrote before the rename can arrive after it. It must not bring the old
//! name back.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use hyperbox_core::contract::model::{AccountId, Folder, FolderId};
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};
use rusqlite::{OptionalExtension, params};
use tokio::time::Instant;

use crate::Event;
use crate::account::Worker;
use crate::db::State;
use crate::new_folders::{as_remote, clean_name};
use crate::queue::{Db as _, Queue};

/// The rename of an account that is not done yet: one at a time.
pub(crate) const SCHEMA: &str = "CREATE TABLE folder_renames (
    account INTEGER PRIMARY KEY,
    remote_id TEXT NOT NULL,
    name TEXT NOT NULL
);";

/// A list with the old name after this time is a new rename of another device.
const SETTLED: Duration = Duration::from_secs(2 * 60);
/// The longest wait that a server can ask for, in seconds.
const LONGEST_WAIT: u64 = 24 * 60 * 60;

struct Recent {
    remote_id: String,
    /// The names that an old list can still have.
    old: Vec<String>,
    new: String,
    at: Instant,
}

#[derive(Default, Clone)]
pub(crate) struct Renames {
    /// The ones that the next lists can contradict.
    recent: Arc<Mutex<Vec<Recent>>>,
    /// The server failed: a round that starts at this time or later asks it again.
    failed: Arc<Mutex<Option<Instant>>>,
}

impl Renames {
    fn lock(&self) -> MutexGuard<'_, Vec<Recent>> {
        self.recent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn failed(&self) -> MutexGuard<'_, Option<Instant>> {
        self.failed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn start_round(&self, now: Instant) {
        self.failed().take_if(|again| *again <= now);
    }

    fn add(&self, at: Instant, remote_id: &str, old: String, new: &str) {
        let mut all = self.lock();
        let before = all.iter().position(|r| r.remote_id == remote_id);
        let mut names = before.map_or_else(Vec::new, |at| all.remove(at).old);
        names.push(old);
        names.retain(|name| name != new);
        all.push(Recent {
            remote_id: remote_id.to_owned(),
            old: names,
            new: new.to_owned(),
            at,
        });
    }

    /// Gives the folders of `list` their new names. One with another name ends this: the server
    /// has the rename, or another device made the next one.
    pub fn apply(&self, now: Instant, list: &mut [RemoteFolder]) {
        self.lock().retain(|recent| {
            if now.duration_since(recent.at) >= SETTLED {
                return false;
            }
            let row = list.iter_mut().find(|f| f.remote_id == recent.remote_id);
            let Some(row) = row else {
                return true;
            };
            let late = recent.old.contains(&row.name);
            if late {
                row.name.clone_from(&recent.new);
            }
            late
        });
    }
}

/// The server can have half of the rename that waits, or of a move where the ids are paths: its
/// folder and the ones inside keep the names and the places of the store.
pub(crate) fn keep_places(
    s: &State,
    account: AccountId,
    stored: &[Folder],
    list: &mut Vec<RemoteFolder>,
) -> Result<()> {
    let root = match s.queue.folder_rename(account)? {
        Some((root, _)) => root,
        None => match crate::folder_moves::sent_by_path(s, account)? {
            Some(sent) => sent.remote_id,
            None => return Ok(()),
        },
    };
    let above = |f: &Folder| stored.iter().find(|p| Some(p.id) == f.parent);
    let is_inside =
        |f: &&Folder| std::iter::successors(Some(*f), |f| above(f)).any(|f| f.remote_id == root);
    let listed: HashSet<String> = list.iter().map(|f| f.remote_id.clone()).collect();
    for folder in stored.iter().filter(is_inside) {
        let parent = above(folder).map(|p| p.remote_id.clone());
        // Another device deleted the folder around it: the server says where it is now.
        if parent.as_ref().is_some_and(|p| !listed.contains(p)) {
            continue;
        }
        if let Some(row) = list.iter_mut().find(|f| f.remote_id == folder.remote_id) {
            row.name.clone_from(&folder.name);
            row.parent = parent;
        }
    }
    // The other half of a path without mail: what it has is at its old place.
    let inside: HashSet<String> = list.iter().filter_map(|f| f.parent.clone()).collect();
    let known = |id: &str| stored.iter().any(|f| f.remote_id == id);
    list.retain(|f| f.holds_mail || inside.contains(&f.remote_id) || known(&f.remote_id));
    Ok(())
}

pub(crate) fn unfinished() -> Error {
    Error::Server {
        message: "The rename of a folder is not finished.".into(),
        retry_after: None,
    }
}

/// The remote id of the folder around `folder`.
fn parent_of(s: &mut State, account: AccountId, folder: FolderId) -> Result<Option<String>> {
    let list = s.store.folders(account)?;
    let row = list.iter().find(|f| f.id == folder);
    let parent = row.and_then(|row| row.parent);
    let parent = list.iter().find(|f| Some(f.id) == parent);
    Ok(parent.map(|f| f.remote_id.clone()))
}

impl Queue {
    pub(crate) fn folder_rename(&self, account: AccountId) -> Result<Option<(String, String)>> {
        self.conn
            .prepare_cached("SELECT remote_id, name FROM folder_renames WHERE account = ?")
            .db()?
            .query_row([account.0], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .db()
    }

    pub(crate) fn start_folder_rename(
        &self,
        account: AccountId,
        remote_id: &str,
        name: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO folder_renames (account, remote_id, name) VALUES (?, ?, ?)",
                params![account.0, remote_id, name],
            )
            .db()
            .map(drop)
    }

    pub(crate) fn end_folder_rename(&self, account: AccountId) -> Result<()> {
        self.conn
            .execute("DELETE FROM folder_renames WHERE account = ?", [account.0])
            .db()
            .map(drop)
    }
}

impl Worker {
    pub(crate) async fn rename_folder(&self, folder: FolderId, name: &str) -> Result<Folder> {
        let account = self.account;
        let name = clean_name(name)?.to_owned();
        let _turn = self.rename_turn.lock().await;
        if let Some(paths) = &self.paths {
            return self.rename_path(paths, folder, name).await;
        }
        // Two halves in one tree would be hard to finish.
        self.finish_rename().await?;
        // The server compares the name with the folders beside it, so it needs the new place.
        self.finish_folder_moves().await?;
        let parent = self.db.call(move |s| parent_of(s, account, folder));
        self.free_the_name(parent.await?, &name).await?;

        let wanted = name.clone();
        let remote_id = self
            .db
            .call(move |s| {
                if crate::folder_moves::is_half(s, account)? {
                    return Err(crate::folder_moves::not_finished());
                }
                let folders = s.store.folders(account)?;
                let found = folders.into_iter().find(|f| f.id == folder);
                let found =
                    found.ok_or_else(|| Error::NotFound("The folder is not there.".into()))?;
                s.queue
                    .start_folder_rename(account, &found.remote_id, &wanted)?;
                Ok(found.remote_id)
            })
            .await?;
        let done = match self.source.rename_folder(&remote_id, &name).await {
            Ok(folder) => folder.name == name,
            Err(error) => {
                self.db
                    .call(move |s| s.queue.end_folder_rename(account))
                    .await?;
                self.signals.kick();
                return Err(error);
            }
        };
        let (at, recent) = (Instant::now(), self.renames.clone());
        let saved = self
            .db
            .call(move |s| {
                let mut list = as_remote(&s.store.folders(account)?);
                let gone = || Error::NotFound("The folder is not there any more.".into());
                let row = list.iter_mut().find(|f| f.remote_id == remote_id);
                let row = row.ok_or_else(gone)?;
                let old = std::mem::replace(&mut row.name, name.clone());
                let saved = s.store.set_folders(account, &list)?;
                if done {
                    s.queue.end_folder_rename(account)?;
                }
                // In the same call as the store: the next list finds both or none.
                recent.add(at, &remote_id, old, &name);
                saved.into_iter().find(|f| f.id == folder).ok_or_else(gone)
            })
            .await?;
        self.emit(Event::ThreadsChanged { account });
        if done {
            // A move of a label waits for the end of a rename.
            self.signals.kick();
        } else {
            // The next sync finishes it.
            self.signals.wake.notify_one();
        }
        Ok(saved)
    }

    /// Before a list of the folders. A server that fails does not stop the sync: the row stays
    /// for a later round.
    pub(crate) async fn finish_rename_before_a_list(&self) -> Result<()> {
        // A rename that runs now ends by itself, and the source gives the final names until then.
        let Ok(_turn) = self.rename_turn.try_lock() else {
            return Ok(());
        };
        if self.renames.failed().is_some() {
            return Ok(());
        }
        let finished = self.finish_rename().await;
        self.rename_can_wait(finished)
    }

    /// The sync goes on without the end of a rename, but only when the store has the paths of the
    /// server: a list with other ones would take the mail of the Folder away.
    pub(crate) fn rename_can_wait(&self, finished: Result<()>) -> Result<()> {
        match finished {
            Err(Error::Server {
                message,
                retry_after,
            }) if !self.paths_unsure.load(Ordering::SeqCst) => {
                let account = self.account.0;
                log::warn!("account {account}: a rename waits for the next sync: {message}");
                let wait = Duration::from_secs(retry_after.unwrap_or(0).min(LONGEST_WAIT));
                *self.renames.failed() = Some(Instant::now() + wait);
                Ok(())
            }
            other => other,
        }
    }

    async fn finish_rename(&self) -> Result<()> {
        if let Some(paths) = &self.paths {
            return self.finish_path_rename(paths).await;
        }
        let account = self.account;
        let waiting = self.db.call(move |s| s.queue.folder_rename(account)).await;
        let Some((remote_id, name)) = waiting? else {
            return Ok(());
        };
        match self.source.rename_folder(&remote_id, &name).await {
            Ok(folder) if folder.name != name => {
                return Err(unfinished());
            }
            Ok(_) => {}
            // Another device deleted the folder, or made one with the name.
            Err(error @ (Error::NotFound(_) | Error::Rejected(_) | Error::Invalid(_))) => {
                log::warn!("account {}: a rename stopped: {error}", account.0);
                let mut recent = self.renames.lock();
                recent.retain(|r| r.remote_id != remote_id);
            }
            Err(error) => return Err(error),
        }
        self.db
            .call(move |s| s.queue.end_folder_rename(account))
            .await?;
        self.signals.kick();
        Ok(())
    }
}
