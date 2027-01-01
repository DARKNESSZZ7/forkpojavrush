//! The side of IMAP of the new ids after the rename or the move of a Folder
//! (`hyperbox_sync::FolderPaths`).

use std::sync::{Arc, Mutex, PoisonError, Weak};

use hyperbox_core::contract::source::{MailSource, SyncCursor};
use hyperbox_core::contract::{BoxFuture, Result};
use hyperbox_core::new_folder::Change;
use hyperbox_imap::{ImapSource, new_cursor, new_ids};
use hyperbox_sync::{FolderPaths, IdPair};

struct ImapPaths(Arc<ImapSource>);

impl FolderPaths for ImapPaths {
    fn moved<'a>(
        &'a self,
        stored: &'a [String],
        folder: &'a str,
        change: Change<'a>,
    ) -> BoxFuture<'a, Result<Vec<IdPair>>> {
        Box::pin(self.0.moved_folders(stored, folder, change))
    }

    fn messages(&self, messages: &[String], folders: &[IdPair]) -> Vec<IdPair> {
        new_ids(messages.iter().map(String::as_str), folders)
    }

    fn cursor(&self, cursor: SyncCursor, folders: &[IdPair]) -> SyncCursor {
        new_cursor(&cursor, folders).unwrap_or(cursor)
    }

    fn saved<'a>(&'a self, folders: &'a [IdPair]) -> BoxFuture<'a, ()> {
        Box::pin(self.0.rename_known(folders))
    }
}

/// The IMAP sources that exist. The engine has only a `MailSource`, which does not say what it is.
#[derive(Clone, Default)]
pub(crate) struct ImapSources(Arc<Mutex<Vec<Weak<ImapSource>>>>);

impl ImapSources {
    pub fn add(&self, source: &Arc<ImapSource>) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|source| source.strong_count() > 0);
        all.push(Arc::downgrade(source));
    }

    pub fn paths_of(&self, mail: &Arc<dyn MailSource>) -> Option<Arc<dyn FolderPaths>> {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let is_it =
            |source: &&Weak<ImapSource>| std::ptr::addr_eq(source.as_ptr(), Arc::as_ptr(mail));
        let source = all.iter().find(is_it)?.upgrade()?;
        Some(Arc::new(ImapPaths(source)))
    }
}
