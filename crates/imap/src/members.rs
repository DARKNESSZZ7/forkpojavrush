//! Which of the messages that the store has are gone from the server.

use std::collections::{BTreeMap, BTreeSet};

use hyperbox_core::contract::Result;
use hyperbox_core::contract::source::Change;

use crate::cursor::{parse_remote_id, remote_id_of};
use crate::gmail;
use crate::session::Session;
use crate::sync::mailbox_unavailable;
use crate::uidset::UidSet;

/// Names those of `ids` that the server does not have any more. A mailbox with another
/// UIDVALIDITY says nothing about them. A mailbox that does not open is an error: it can still
/// have them.
pub(crate) async fn gone(session: &mut Session, ids: &[String]) -> Result<Vec<Change>> {
    let mut labeled = BTreeSet::new();
    let mut mailboxes: BTreeMap<(&str, u32), BTreeSet<u32>> = BTreeMap::new();
    for id in ids {
        if session.gmail()
            && let Some(id) = gmail::id(id)
        {
            labeled.insert(id);
        } else if let Some((path, uidvalidity, uid)) = parse_remote_id(id) {
            mailboxes
                .entry((path, uidvalidity))
                .or_default()
                .insert(uid);
        }
    }
    let mut gone = Vec::new();
    for ((path, uidvalidity), uids) in mailboxes {
        let mailbox = session.try_examine(path).await?;
        let mailbox = mailbox.ok_or_else(mailbox_unavailable)?;
        if mailbox.uidvalidity != uidvalidity {
            continue;
        }
        let set: UidSet = uids.iter().copied().collect();
        let present = session.uid_present(&set.to_string()).await?;
        if present.is_empty() && session.hides_mail(mailbox).await? {
            return Err(mailbox_unavailable());
        }
        gone.extend(uids.difference(&present).map(|&uid| Change::Deleted {
            remote_id: remote_id_of(path, uidvalidity, uid),
        }));
    }
    if !labeled.is_empty() {
        let missing = gmail::missing(session, &labeled).await?;
        let missing = missing.ok_or_else(mailbox_unavailable)?;
        gone.extend(missing.into_iter().map(|id| Change::Deleted {
            remote_id: gmail::remote_id(id),
        }));
    }
    Ok(gone)
}
