//! A new Folder of the person. The server makes it, so this waits and does not work offline.
//!
//! A list that the server wrote before it made the Folder can arrive after it, and some servers
//! show a change only a moment later. Such a list must not take the row away: the row would come
//! back with another id, and a move to the Folder would have lost its target.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use hyperbox_core::contract::model::{AccountId, Folder, FolderId};
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};
use tokio::time::Instant;

use crate::account::Worker;
use crate::{Event, IdPair};

/// A list without the Folder after this time says that it is gone.
const SETTLED: Duration = Duration::from_secs(2 * 60);

/// The Folders that no list of the server has had yet.
#[derive(Default, Clone)]
pub(crate) struct NewFolders(Arc<Mutex<Vec<(Instant, RemoteFolder)>>>);

impl NewFolders {
    fn lock(&self) -> MutexGuard<'_, Vec<(Instant, RemoteFolder)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds to `list` the ones that it does not have yet.
    pub fn complete(&self, now: Instant, list: &mut Vec<RemoteFolder>) {
        let mut waiting = self.lock();
        waiting.retain(|(made, folder)| {
            now.duration_since(*made) < SETTLED
                && !list.iter().any(|f| f.remote_id == folder.remote_id)
        });
        list.extend(waiting.iter().map(|(_, folder)| folder.clone()));
    }

    /// The Folders got new ids.
    pub fn rename(&self, folders: &[IdPair]) {
        for (_, folder) in self.lock().iter_mut() {
            for id in std::iter::once(&mut folder.remote_id).chain(&mut folder.parent) {
                if let Some((_, new)) = folders.iter().find(|(old, _)| old == id) {
                    id.clone_from(new);
                }
            }
        }
    }
}

/// The stored list as a server gives it.
pub(crate) fn as_remote(folders: &[Folder]) -> Vec<RemoteFolder> {
    let remote = |id: FolderId| folders.iter().find(|f| f.id == id);
    let row = |f: &Folder| RemoteFolder {
        remote_id: f.remote_id.clone(),
        name: f.name.clone(),
        role: f.role,
        parent: f.parent.and_then(remote).map(|p| p.remote_id.clone()),
        holds_mail: f.holds_mail,
        hidden: f.hidden,
        order: f.order,
        rights: f.rights,
    };
    folders.iter().map(row).collect()
}

/// The name as the server gets it.
pub(crate) fn clean_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::Invalid("Type a name for the folder.".into()));
    }
    if name.contains(char::is_control) {
        return Err(Error::Rejected(
            "A name cannot have a control character.".into(),
        ));
    }
    Ok(name)
}

impl Worker {
    /// Whether the server can make a Folder at the top level. Yes also before its first answer.
    pub(crate) fn creates_folders(&self) -> bool {
        let known = self.capabilities.borrow();
        known.as_ref().is_none_or(|c| c.create_folder)
    }

    pub(crate) async fn create_folder(
        &self,
        parent: Option<FolderId>,
        name: &str,
    ) -> Result<Folder> {
        let account = self.account;
        let name = clean_name(name)?;
        // The path around it must not change before the new Folder is saved.
        let _reads = match self.paths {
            Some(_) => Some(self.foreground_gate().await?),
            None => None,
        };
        let above = async || match parent {
            None => Ok(None),
            Some(id) => {
                let id = self.db.call(move |s| remote_id(s, account, id)).await?;
                Ok::<_, Error>(Some(id))
            }
        };
        self.free_the_name(above().await?, name).await?;
        // A move that ended for the name can have given the place another path.
        let above = above().await?;
        let made = self.source.create_folder(above.as_deref(), name).await?;
        let (made_at, waiting) = (Instant::now(), self.new_folders.clone());
        let folder = self
            .db
            .call(move |s| {
                let mut list = as_remote(&s.store.folders(account)?);
                list.retain(|f| f.remote_id != made.remote_id);
                let id = made.remote_id.clone();
                list.push(made.clone());
                let saved = s.store.set_folders(account, &list)?;
                // In the same call as the store: the next list finds both or none.
                waiting.lock().push((made_at, made));
                let folder = saved.into_iter().find(|f| f.remote_id == id);
                folder.ok_or_else(|| Error::Storage("the new folder is not stored".into()))
            })
            .await?;
        self.emit(Event::ThreadsChanged { account });
        Ok(folder)
    }
}

fn remote_id(s: &mut crate::db::State, account: AccountId, id: FolderId) -> Result<String> {
    let folders = s.store.folders(account)?;
    let found = folders.into_iter().find(|f| f.id == id);
    found
        .map(|f| f.remote_id)
        .ok_or_else(|| Error::NotFound("The folder around it is not there any more.".into()))
}
