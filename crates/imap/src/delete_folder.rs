//! The delete of a Folder. An own Folder goes into Trash with one RENAME. A label goes with
//! DELETE, which takes no mail along there. An empty Folder goes for good with DELETE.

use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::{self, Change};

use crate::ImapSource;
use crate::folders::{is_no_mailbox, path_of};
use crate::session::Session;

impl ImapSource {
    /// The Folder in Trash, or `None` for a label that is gone with the labels inside it.
    pub(crate) async fn throw_folder(&self, id: &str) -> Result<Option<RemoteFolder>> {
        if self.is_label(id) {
            return self.delete_labels(id).await.map(|()| None);
        }
        let list = || self.list_folders();
        let send = async |target: RemoteFolder, trash: String, name: Option<String>| {
            let change = Change::Into {
                parent: Some(&trash),
                name: name.as_deref().unwrap_or(&target.name),
            };
            let moved = self.change_path(id, change).await?;
            if moved.parent.as_ref() != Some(&trash) {
                // `trash_once` looks whether the server did it after all.
                return Err(Error::Server {
                    message: "The move of a folder is not finished.".into(),
                    retry_after: None,
                });
            }
            Ok(moved.remote_id)
        };
        new_folder::trash_once(id, list, send).await.map(Some)
    }

    /// Each label of Gmail, and at Proton the ones outside the place of the Folders. The mail of a
    /// label is in another mailbox too.
    fn is_label(&self, id: &str) -> bool {
        let outside = |root: &str| !path_of(id).starts_with(root);
        self.gmail || self.folder_root.is_some_and(outside)
    }

    /// The labels inside go first, so a call after a cut finds the rest below the same label.
    async fn delete_labels(&self, id: &str) -> Result<()> {
        let listed = self.list_folders().await?;
        new_folder::deletable(&listed, id)?;
        let mut paths: Vec<&str> = (listed.iter())
            .map(|f| f.remote_id.as_str())
            .filter(|path| !is_no_mailbox(path) && new_folder::is_inside(&listed, path, id))
            .collect();
        paths.sort_by_key(|path| std::cmp::Reverse(path.len()));
        for path in paths {
            let refusal = match self.with_session(path, delete_label).await {
                Ok(()) => continue,
                Err(e @ Error::Auth(_)) => return Err(e),
                Err(e) => e,
            };
            // The server can have done it and then lost the connection.
            match self.list_folders().await {
                Ok(now) if now.iter().all(|f| f.remote_id != path) => {}
                _ => return Err(refusal),
            }
        }
        Ok(())
    }

    /// Deletes a Folder without mail and without Folders for good. A place that holds no mail is in
    /// the list only while a Folder is inside, so there is never a request for it.
    pub(crate) async fn remove_folder(&self, id: &str) -> Result<()> {
        let send = async || {
            if self.is_label(id) {
                return Err(Error::Rejected("A label is no empty folder.".into()));
            }
            self.with_session(id, delete_empty).await
        };
        new_folder::delete_once(id, || self.list_folders(), send).await
    }

    async fn with_session(
        &self,
        path: &str,
        work: impl AsyncFnOnce(&mut Session, &str) -> Result<()>,
    ) -> Result<()> {
        let mut slot = self.connection.lock().await;
        let mut c = self.connection(&mut slot).await?;
        let result = work(&mut c, path).await;
        Self::settle(&mut slot, c, result)
    }
}

async fn delete_label(c: &mut Session, path: &str) -> Result<()> {
    c.delete_mailbox(path).await?;
    unsubscribe(c, path).await;
    Ok(())
}

/// DELETE takes the mail with it, and IMAP has no form of it that refuses then. So the count comes
/// twice: from the open mailbox, because STATUS can be old, and from STATUS as the last request
/// before the DELETE. A message that comes between these two is lost.
async fn delete_empty(c: &mut Session, path: &str) -> Result<()> {
    if c.examine(path).await?.exists > 0 {
        return Err(new_folder::not_empty());
    }
    c.examine("INBOX").await?;
    match c.status(path).await? {
        Some(mailbox) if mailbox.exists > 0 => return Err(new_folder::not_empty()),
        Some(_) => {}
        None if c.examine(path).await?.exists > 0 => return Err(new_folder::not_empty()),
        None => {}
    }
    c.delete_mailbox(path).await?;
    unsubscribe(c, path).await;
    Ok(())
}

/// The name stays in the list of subscriptions, and a later Folder with it would not be new. The
/// Folder is gone, so an error here changes nothing.
async fn unsubscribe(c: &mut Session, path: &str) {
    if let Err(e) = c.subscribe(path, false).await {
        log::info!("IMAP: a deleted folder keeps its subscription: {e}");
    }
}

/// Takes the right to delete from each Folder that is not the person's own, or that looks like a
/// Folder and is a label.
pub(crate) async fn keep_from_delete(c: &mut Session, folders: &mut [RemoteFolder]) -> Result<()> {
    if c.gmail() {
        return Ok(());
    }
    // Without the ids of Gmail its labels are plain mailboxes, and their mail is in All Mail too.
    if c.has("X-GM-EXT-1") {
        folders.iter_mut().for_each(|f| f.rights.delete = false);
        return Ok(());
    }
    let namespaces = c.namespaces().await;
    for folder in folders {
        let path = RemoteFolder {
            remote_id: path_of(&folder.remote_id).to_owned(),
            ..folder.clone()
        };
        folder.rights.delete &= namespaces.as_ref().is_ok_and(|n| n.own(&path));
    }
    namespaces.map(|_| ())
}
