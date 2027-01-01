//! Labels of a provider whose IMAP server shows them as mailboxes: an email is in one folder and
//! also in the mailbox of each of its labels. Which mailboxes are labels is a fact of the profile,
//! never a guess from a name alone: with every other account, "Labels" is a folder as any other.

use hyperbox_core::contract::model::{Account, Folder};

use crate::by_id;

/// Which Folders of one Account are labels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Labels(Option<&'static str>);

impl Labels {
    /// Of the Account's own profile only: an account of the generic profile has none, also when
    /// its server or its address is a known provider's.
    pub fn of(account: &Account) -> Self {
        Self(by_id(account.profile).label_root)
    }

    pub fn has(self, folder: &Folder) -> bool {
        let under = |root| folder.remote_id.strip_prefix(root);
        // `Labels` itself holds no mail.
        self.0.and_then(under).is_some_and(|name| !name.is_empty())
    }
}
