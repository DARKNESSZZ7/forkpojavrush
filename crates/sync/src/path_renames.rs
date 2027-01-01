//! The rename of a Folder whose id is its path (`paths.rs`), and what it shares with the move
//! (`folder_moves/by_path.rs`). Such an Account has one lane, so the lock of the reads keeps every
//! page, change and list away from the request until the new ids are saved.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use hyperbox_core::contract::model::{Folder, FolderId};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::{self, Change};

use crate::account::Worker;
use crate::db::State;
use crate::new_folders::as_remote;
use crate::paths::{self, FolderPaths, Progress};
use crate::renames::unfinished;

/// What the server said to the rename.
enum Answer {
    Done,
    /// It was cut off, or the server failed. A later call does the rest.
    Later(Error),
    /// The Folder keeps its name.
    Over,
}

impl Worker {
    pub(crate) async fn rename_path(
        &self,
        paths: &Arc<dyn FolderPaths>,
        folder: FolderId,
        name: String,
    ) -> Result<Folder> {
        let account = self.account;
        let _reads = self.reads_now().await;
        // Two halves in one tree would be hard to finish.
        self.finish_path_rename(paths).await?;
        // The server compares the name with the folders beside it, so it needs the new place.
        self.finish_folder_moves().await?;
        // From before the row: whoever comes after a stop of this call looks first.
        self.paths_unsure.store(true, Ordering::SeqCst);
        let wanted = name.clone();
        let remote_id = self
            .db
            .call(move |s| {
                let folders = s.store.folders(account)?;
                let found = folders.iter().find(|f| f.id == folder);
                let found =
                    found.ok_or_else(|| Error::NotFound("The folder is not there.".into()))?;
                if !found.holds_mail {
                    // The source takes a path without mail as its own half-done work.
                    new_folder::renamable(&as_remote(&folders), &found.remote_id, &wanted)?;
                }
                s.queue
                    .start_folder_rename(account, &found.remote_id, &wanted)?;
                Ok(found.remote_id.clone())
            })
            .await?;
        let answer = match self.source.rename_folder(&remote_id, &name).await {
            Ok(folder) if folder.name == name => Answer::Done,
            Ok(_) => Answer::Later(unfinished()),
            Err(error) => {
                self.db
                    .call(move |s| s.queue.end_folder_rename(account))
                    .await?;
                self.paths_unsure.store(false, Ordering::SeqCst);
                return Err(error);
            }
        };
        let ends = matches!(answer, Answer::Done);
        if let Err(error) = self.save_paths(paths, &remote_id, &name, &answer).await {
            // The server can have the new path, so the person sees the new name, and the next
            // round looks before anything else.
            log::warn!("account {}: the end of a rename waits: {error}", account.0);
            self.save_rename(paths, &remote_id, &name, Vec::new(), false, true)
                .await?;
        }
        if ends {
            // A move waits for the end of a rename.
            self.signals.kick();
        } else {
            self.signals.wake.notify_one();
        }
        let gone = || Error::NotFound("The folder is not there any more.".into());
        self.db
            .call(move |s| {
                let all = s.store.folders(account)?;
                all.into_iter().find(|f| f.id == folder).ok_or_else(gone)
            })
            .await
    }

    /// Whoever asks the server for something with an id calls this first, with the lock of the
    /// reads: after a stop or a lost answer, the server can have other paths than the store.
    pub(crate) async fn sure_of_paths(&self) -> Result<()> {
        match &self.paths {
            Some(paths) if self.paths_unsure.load(Ordering::SeqCst) => {
                let finished = self.finish_path_rename(paths).await;
                self.rename_can_wait(finished)?;
                self.find_sent_move(paths).await
            }
            _ => Ok(()),
        }
    }

    /// Ends the rename that waits. After an error of the server the store can have the paths of
    /// the server all the same (`paths_unsure`). Without one, a move can still be unsure.
    pub(crate) async fn finish_path_rename(&self, paths: &Arc<dyn FolderPaths>) -> Result<()> {
        let account = self.account;
        let waiting = self.db.call(move |s| s.queue.folder_rename(account)).await;
        let Some((remote_id, name)) = waiting? else {
            return Ok(());
        };
        self.paths_unsure.store(true, Ordering::SeqCst);
        let answer = match self.source.rename_folder(&remote_id, &name).await {
            Ok(folder) if folder.name == name => Answer::Done,
            Ok(_) => Answer::Later(unfinished()),
            Err(error @ Error::Server { .. }) => Answer::Later(error),
            // Another device deleted the folder, or made one with the name.
            Err(error @ (Error::NotFound(_) | Error::Rejected(_) | Error::Invalid(_))) => {
                log::warn!("account {}: a rename stopped: {error}", account.0);
                Answer::Over
            }
            Err(error) => return Err(error),
        };
        self.save_paths(paths, &remote_id, &name, &answer).await?;
        match answer {
            Answer::Later(error) => Err(error),
            Answer::Done | Answer::Over => {
                self.signals.kick();
                Ok(())
            }
        }
    }

    /// Looks which Folders have their new path, and gives them and their mail the new ids.
    async fn save_paths(
        &self,
        paths: &Arc<dyn FolderPaths>,
        remote_id: &str,
        name: &str,
        answer: &Answer,
    ) -> Result<()> {
        let moved = self
            .moved_paths(paths, remote_id, Change::Name(name))
            .await?;
        let ends = !matches!(answer, Answer::Later(_));
        let named = !matches!(answer, Answer::Over);
        self.save_rename(paths, remote_id, name, moved, ends, named)
            .await?;
        self.paths_unsure.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn save_rename(
        &self,
        paths: &Arc<dyn FolderPaths>,
        remote_id: &str,
        name: &str,
        moved: Vec<paths::Pair>,
        ends: bool,
        named: bool,
    ) -> Result<()> {
        let account = self.account;
        let (root, name) = (remote_id.to_owned(), name.to_owned());
        self.save_plan(paths, move |s| {
            // Not there: an earlier round gave it its new id and its name.
            let mut stored = s.store.folders(account)?.into_iter();
            let found = stored.find(|f| named && f.remote_id == root);
            Ok(Progress {
                moved,
                named: found.map(|f| (f.id, name)),
                ends,
                arrived: None,
            })
        })
        .await
    }

    /// The Folders of the store that the server has on their new path, each with its new id.
    pub(crate) async fn moved_paths(
        &self,
        paths: &Arc<dyn FolderPaths>,
        remote_id: &str,
        change: Change<'_>,
    ) -> Result<Vec<paths::Pair>> {
        let account = self.account;
        let stored = self.db.call(move |s| s.store.folders(account)).await?;
        let stored: Vec<String> = stored.into_iter().map(|f| f.remote_id).collect();
        paths.moved(&stored, remote_id, change).await
    }

    /// Gives the queue, the store and what the app knows in memory the new ids.
    pub(crate) async fn save_plan(
        &self,
        paths: &Arc<dyn FolderPaths>,
        progress: impl FnOnce(&mut State) -> Result<Progress> + Send + 'static,
    ) -> Result<()> {
        let (account, source) = (self.account, Arc::clone(paths));
        let folders = self
            .db
            .call(move |s| {
                let progress = progress(s)?;
                paths::plan(s, account, source.as_ref(), progress)
            })
            .await?;
        self.new_folders.rename(&folders);
        paths.saved(&folders).await;
        self.signals.rename_folders(&folders);
        // The store takes its part before any other use of it.
        self.db.call(|_| Ok(())).await
    }
}
