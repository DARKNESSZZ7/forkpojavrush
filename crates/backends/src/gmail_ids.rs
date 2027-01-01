//! Gmail with a password: which Accounts can use Gmail's ids, and the source's side of the move of
//! the ones that have older mail (`hyperbox_sync::GmailIds`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, OnceLock, PoisonError};

use hyperbox_core::contract::model::{Account, AccountId, CredentialRef, MailBackend};
use hyperbox_core::contract::source::SyncCursor;
use hyperbox_core::contract::{BoxFuture, Result};
use hyperbox_imap::{GmailId, ImapSource};
use hyperbox_sync::{GmailCopy, GmailIds, GmailName, GmailRow};

/// Whether the Account reads IMAP with a password. The semantics of such an Account say if its
/// stored mail has Gmail's ids.
pub fn imap_with_password(account: &Account) -> bool {
    matches!(account.mail.backend, MailBackend::Imap(_))
        && account.mail.credential == CredentialRef::Password
}

/// Whether the Account gets Gmail's ids when its server has them.
pub fn can_use_gmail_ids(account: &Account) -> bool {
    imap_with_password(account) && !account.semantics.no_folder
}

/// The Accounts whose server said that it is Gmail. A loop can sign in before the app listens.
#[derive(Default)]
pub(crate) struct Found {
    listener: OnceLock<Box<dyn Fn(AccountId) + Send + Sync>>,
    accounts: Mutex<BTreeSet<AccountId>>,
}

impl Found {
    pub fn tell(&self, account: AccountId) {
        self.accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account);
        if let Some(listener) = self.listener.get() {
            listener(account);
        }
    }

    pub fn listen(&self, listener: Box<dyn Fn(AccountId) + Send + Sync>) {
        let _ = self.listener.set(listener);
        let accounts = self
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(listener) = self.listener.get() {
            accounts.into_iter().for_each(listener);
        }
    }
}

/// An IMAP source without Gmail's extensions, for the ids of its mail.
pub struct ImapGmailIds(pub ImapSource);

impl GmailIds for ImapGmailIds {
    fn unnamed(
        &self,
        cursor: Option<&SyncCursor>,
        stored: &[String],
        named: &HashSet<String>,
    ) -> Result<Vec<String>> {
        hyperbox_imap::unnamed(cursor, stored, |copy| named.contains(copy))
    }

    fn ask<'a>(&'a self, copies: &'a [String]) -> BoxFuture<'a, Result<Vec<GmailCopy>>> {
        Box::pin(async move {
            let named = self.0.gmail_copies(copies).await?;
            Ok(named
                .into_iter()
                .map(|(copy, id)| GmailCopy {
                    copy,
                    message: id.message,
                    thread: id.thread,
                })
                .collect())
        })
    }

    fn rekey(
        &self,
        cursor: Option<&SyncCursor>,
        stored: &[String],
        copies: &[GmailCopy],
    ) -> Result<(Vec<GmailRow>, Option<SyncCursor>)> {
        let ids: HashMap<String, GmailId> = copies
            .iter()
            .map(|c| {
                let (message, thread) = (c.message, c.thread);
                (c.copy.clone(), GmailId { message, thread })
            })
            .collect();
        let (rows, cursor) = hyperbox_imap::rekey(cursor, stored, &ids)?;
        let rows = rows
            .into_iter()
            .map(|row| GmailRow {
                old: row.old,
                new: row.new.map(|id| GmailName {
                    remote_id: id.remote_id(),
                    provider_thread: id.thread.to_string(),
                }),
                left: row.left,
            })
            .collect();
        Ok((rows, cursor))
    }
}
