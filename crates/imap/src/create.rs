//! A new Folder: CREATE, and SUBSCRIBE when the subscriptions say what shows.

use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder;

use crate::ImapSource;
use crate::folders::{encode_utf7, path_of};
use crate::session::{Session, same_mailbox};

impl ImapSource {
    pub(crate) async fn make_folder(
        &self,
        parent: Option<&str>,
        name: &str,
    ) -> Result<RemoteFolder> {
        let path = self.new_path(parent, name).await?;
        let is_it = |f: &RemoteFolder| same_mailbox(&f.remote_id, &path);
        let make = |listed: Vec<RemoteFolder>| {
            let path = &path;
            async move {
                self.create_mailbox(path, &listed).await?;
                // The server says where it is and what the person may do in it. It has the
                // mailbox now, so a list that fails or does not have it yet is no failure.
                let listed = self.list_folders().await.unwrap_or_default();
                let row = listed
                    .into_iter()
                    .find(|f| same_mailbox(&f.remote_id, path));
                Ok(row.unwrap_or_else(|| RemoteFolder {
                    parent: parent.map(str::to_owned),
                    ..RemoteFolder::new(path, name, None)
                }))
            }
        };
        let made = new_folder::create_once(parent, || self.list_folders(), is_it, make);
        made.await
    }

    /// The path of the mailbox `name` inside `parent`, or where the person has their folders.
    async fn new_path(&self, parent: Option<&str>, name: &str) -> Result<String> {
        let mut slot = self.connection.lock().await;
        let mut c = self.connection(&mut slot).await?;
        let result = place(&mut c, parent.map(path_of), self.folder_root).await;
        let (above, delimiter) = Self::settle(&mut slot, c, result)?;
        let sign = delimiter.as_deref().filter(|d| name.contains(d));
        if let Some(sign) = sign {
            return Err(new_folder::separator(sign));
        }
        Ok(above + &encode_utf7(name))
    }

    async fn create_mailbox(&self, path: &str, listed: &[RemoteFolder]) -> Result<()> {
        let mut slot = self.connection.lock().await;
        let mut c = self.connection(&mut slot).await?;
        let mut result = c.create(path).await;
        // Without this the first subscription of an account would hide each folder without one.
        let subscriptions = self.subscriptions.lock().await;
        let count = subscriptions.as_ref().is_some_and(|s| s.count(listed));
        if result.is_ok() && count {
            result = match c.subscribe(path, true).await {
                // The folder is there, and it only shows as hidden.
                Err(Error::Rejected(e)) => {
                    log::warn!("IMAP: no subscription for the new folder: {e}");
                    Ok(())
                }
                answer => answer,
            };
        }
        Self::settle(&mut slot, c, result)
    }
}

/// What comes before the name in the path, and the delimiter of the server.
pub(crate) async fn place(
    c: &mut Session,
    parent: Option<&str>,
    root: Option<&str>,
) -> Result<(String, Option<String>)> {
    let (prefix, delimiter) = c.namespaces().await?.home(parent);
    let delimiter = match delimiter {
        Some(delimiter) => Some(delimiter),
        None => c.delimiter().await?,
    };
    let above = match (parent, root, &delimiter) {
        (Some(parent), _, Some(delimiter)) => format!("{parent}{delimiter}"),
        (Some(_), _, None) => {
            return Err(Error::Rejected(
                "This server has no folders inside other folders.".into(),
            ));
        }
        (None, Some(root), _) => root.to_owned(),
        (None, None, _) => prefix,
    };
    Ok((above, delimiter))
}
