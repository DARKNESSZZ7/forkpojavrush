//! Which Folders are hidden, from the subscriptions of the user (RFC 3501 6.3.6, RFC 5258).
//!
//! Many people never subscribe to anything, and a server can subscribe to a special mailbox by
//! itself. So the subscriptions say something only when the user has INBOX or a Folder without a
//! role in them. Without such a mark nothing is hidden.

use std::collections::HashSet;

use hyperbox_core::contract::model::FolderRole;
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};

use crate::session::Session;

const INBOX: &str = "INBOX";

/// The paths that the user subscribed to. One can name a mailbox that is gone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Subscriptions(HashSet<String>);

impl FromIterator<String> for Subscriptions {
    fn from_iter<T: IntoIterator<Item = String>>(paths: T) -> Self {
        Self(paths.into_iter().map(|path| key(&path)).collect())
    }
}

impl Subscriptions {
    pub(crate) fn contains(&self, path: &str) -> bool {
        self.0.contains(&key(path))
    }

    pub(crate) fn rename(&mut self, old: &str, new: &str) {
        self.0.remove(&key(old));
        self.0.insert(key(new));
    }

    /// A mailbox whose subscription says that the user chose what shows.
    fn is_mark(&self, folder: &RemoteFolder) -> bool {
        matches!(folder.role, None | Some(FolderRole::Inbox)) && self.contains(&folder.remote_id)
    }

    /// Whether the subscriptions say which Folders show.
    pub(crate) fn count(&self, mailboxes: &[RemoteFolder]) -> bool {
        mailboxes.iter().any(|f| self.is_mark(f))
    }

    pub(crate) fn apply(&self, mailboxes: &mut [RemoteFolder]) {
        let count = self.count(mailboxes);
        for folder in mailboxes {
            folder.hidden = count && folder.role.is_none() && !self.contains(&folder.remote_id);
        }
    }
}

/// The path with a first level INBOX in capitals: the server does not tell its letter cases apart.
fn key(path: &str) -> String {
    match path.split_at_checked(INBOX.len()) {
        Some((first, rest))
            if first.eq_ignore_ascii_case(INBOX)
                && !rest.starts_with(|c: char| c.is_ascii_alphanumeric()) =>
        {
            format!("{INBOX}{rest}")
        }
        _ => path.to_owned(),
    }
}

/// Hides one mailbox, or shows it. Each other one stays as it is for the user.
pub(crate) async fn set_hidden(c: &mut Session, path: &str, hidden: bool) -> Result<()> {
    let (tree, subscriptions) = c.tree_with_subscriptions().await?;
    let Some(subscriptions) = subscriptions else {
        return Err(Error::Rejected(
            "The server does not tell the subscriptions.".into(),
        ));
    };
    let Some(target) = tree.mailboxes.iter().find(|f| f.remote_id == path) else {
        return Err(Error::NotFound(
            "The server does not have this folder.".into(),
        ));
    };
    if target.role.is_some() {
        return Err(Error::Rejected("This folder always shows.".into()));
    }
    let subscribed = subscriptions.contains(path);
    if !subscriptions.count(&tree.mailboxes) {
        // Each mailbox shows. From the first subscription on, only those with one do.
        if hidden {
            let others = tree.mailboxes.iter().map(|f| f.remote_id.clone());
            let others = others.filter(|id| id != path && !subscriptions.contains(id));
            subscribe_all(c, others.collect()).await?;
        }
        return Ok(());
    }
    if subscribed != hidden {
        return Ok(());
    }
    if hidden {
        let mut others = tree.mailboxes.iter().filter(|f| f.remote_id != path);
        if !others.any(|f| subscriptions.is_mark(f)) {
            // Without a mark no subscription counts, and this Folder shows again.
            c.subscribe(INBOX, true).await?;
        }
    }
    c.subscribe(path, !hidden).await
}

/// Subscribes to all of these, or to none: with only a part of them, the others go away.
async fn subscribe_all(c: &mut Session, paths: Vec<String>) -> Result<()> {
    let answers = c.subscribe_many(&paths).await?;
    let mut done = Vec::new();
    let mut refusal = Ok(());
    for (path, answer) in paths.iter().zip(answers) {
        match answer {
            Ok(()) => done.push(path),
            Err(e) => refusal = refusal.and(Err(e)),
        }
    }
    if refusal.is_err() {
        for path in done {
            c.subscribe(path, false).await?;
        }
    }
    refusal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_inbox_has_no_letter_cases() {
        let of = |path: &str| Subscriptions::from_iter([path.to_owned()]);
        assert!(of("Inbox").contains("INBOX"));
        assert!(of("inbox.Work").contains("INBOX.Work"));
        assert!(!of("inbox.work").contains("INBOX.Work"));
        assert!(!of("Inboxes").contains("INBOXes"));
        assert!(!of("work").contains("Work"));
    }
}
