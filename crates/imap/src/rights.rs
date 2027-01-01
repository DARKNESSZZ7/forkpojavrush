//! What the user may do in each mailbox (ACL: RFC 4314, and RFC 2086 before it).

use std::collections::{HashMap, HashSet};

use hyperbox_core::contract::source::{FolderRights, RemoteFolder};
use imap_proto::rfc4314::AclRight;

/// The rights are asked again after this time. They change seldom, and a server refuses a change
/// that it does not allow in any case, so an old answer costs one message to the user.
const ASK_AGAIN_SECS: u64 = 60 * 60;

/// The rights that the server gave. `None` for a mailbox without an answer that can be read.
#[derive(Default)]
pub(crate) struct KnownRights {
    asked_at: Option<u64>,
    of: HashMap<String, Option<FolderRights>>,
}

impl KnownRights {
    /// The mailboxes to ask for: each new one, and after [`ASK_AGAIN_SECS`] all of them.
    pub(crate) fn due(&self, mailboxes: &[RemoteFolder], now: u64) -> Vec<String> {
        let fresh = self
            .asked_at
            .is_some_and(|at| (at..at.saturating_add(ASK_AGAIN_SECS)).contains(&now));
        let ids = mailboxes.iter().map(|f| &f.remote_id);
        ids.filter(|id| !fresh || !self.of.contains_key(*id))
            .cloned()
            .collect()
    }

    /// Keeps the answers, `None` when the connection broke before they came: what was known then
    /// stays. A mailbox without an answer is not asked for again before the others are.
    pub(crate) fn learn(
        &mut self,
        asked: Vec<String>,
        mut answers: Option<HashMap<String, FolderRights>>,
        mailboxes: &[RemoteFolder],
        now: u64,
    ) {
        if asked.len() == mailboxes.len() {
            self.asked_at = Some(now);
        }
        for id in asked {
            match &mut answers {
                Some(answers) => {
                    let rights = answers.remove(&id);
                    self.of.insert(id, rights);
                }
                None => {
                    self.of.entry(id).or_default();
                }
            }
        }
        let listed: HashSet<&str> = mailboxes.iter().map(|f| &*f.remote_id).collect();
        self.of.retain(|id, _| listed.contains(id.as_str()));
    }

    /// Without an answer a mailbox keeps all rights: the server refuses what it does not allow.
    pub(crate) fn apply(&self, mailboxes: &mut [RemoteFolder]) {
        for folder in mailboxes {
            if let Some(Some(rights)) = self.of.get(&folder.remote_id) {
                // `\Noinferiors` in the list counts also where the letters say nothing of it.
                let add_folder = rights.add_folder && folder.rights.add_folder;
                folder.rights = FolderRights {
                    add_folder,
                    ..*rights
                };
            }
        }
    }
}

/// The meaning of the letters. `None` when one of them is not a right.
pub(crate) fn folder_rights(letters: &[AclRight]) -> Option<FolderRights> {
    use AclRight::{
        CreateMailbox, Custom, DeleteMailbox, DeleteMessage, Expunge, Insert, OldCreate, OldDelete,
    };
    let known = |right: &AclRight| match right {
        Custom(c) => c.is_ascii_lowercase() || c.is_ascii_digit(),
        _ => true,
    };
    if !letters.iter().all(known) {
        return None;
    }
    let has = |right| letters.contains(&right);
    // A server of today adds `c` and `d` when it gives only a part of what they were
    // (RFC 4314 §2.1.1), so they count only without the letters in their place.
    let old = ![CreateMailbox, DeleteMailbox, DeleteMessage, Expunge]
        .into_iter()
        .any(has);
    let create = old && has(OldCreate);
    let remove = old && has(OldDelete);
    Some(FolderRights {
        add_mail: has(Insert),
        remove_mail: remove || has(DeleteMessage) && has(Expunge),
        add_folder: create || has(CreateMailbox),
        rename: create || has(DeleteMailbox),
        delete: create || has(DeleteMailbox),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(letters: &str) -> Option<FolderRights> {
        let letters: Vec<AclRight> = letters.chars().map(AclRight::from).collect();
        folder_rights(&letters)
    }

    const NONE: FolderRights = FolderRights {
        add_mail: false,
        remove_mail: false,
        add_folder: false,
        rename: false,
        delete: false,
    };

    #[test]
    fn each_letter_gives_its_right() {
        assert_eq!(of("lrswipkxtea"), Some(FolderRights::all()));
        assert_eq!(of("lrs"), Some(NONE));
        assert_eq!(of(""), Some(NONE));
        let only = |rights| Some(rights);
        assert_eq!(
            of("lri"),
            only(FolderRights {
                add_mail: true,
                ..NONE
            })
        );
        assert_eq!(
            of("lrte"),
            only(FolderRights {
                remove_mail: true,
                ..NONE
            })
        );
        assert_eq!(of("lrt"), Some(NONE), "marked, and never expunged");
        assert_eq!(
            of("lrk"),
            only(FolderRights {
                add_folder: true,
                ..NONE
            })
        );
        assert_eq!(
            of("lrx"),
            only(FolderRights {
                rename: true,
                delete: true,
                ..NONE
            })
        );
    }

    #[test]
    fn the_old_letters_count_only_on_an_old_server() {
        assert_eq!(of("lrswipcda"), Some(FolderRights::all()));
        assert_eq!(
            of("lrsd"),
            Some(FolderRights {
                remove_mail: true,
                ..NONE
            })
        );
        // `t` without `e`: a server of today adds `d`, and mail cannot be taken out.
        assert_eq!(of("lrstd"), Some(NONE));
        assert_eq!(
            of("lrskc"),
            Some(FolderRights {
                add_folder: true,
                ..NONE
            })
        );
    }

    #[test]
    fn an_answer_that_is_not_rights_does_not_count() {
        assert_eq!(of("NIL"), None);
        assert_eq!(of("l r"), None);
        assert_eq!(of("lr\u{e9}"), None);
        assert_eq!(of("lr0"), Some(NONE), "a server can have rights of its own");
    }
}
