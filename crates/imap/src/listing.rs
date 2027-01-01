//! All messages of a mailbox, for a change of every email of a folder.

use std::collections::{BTreeSet, HashMap};

use hyperbox_core::contract::Result;

use crate::actions::open_path;
use crate::gmail;
use crate::marks::CopyMarks;
use crate::session::{Budget, Session, unreadable_answer};
use crate::sync::mailbox_unavailable;
use crate::uidset::UidSet;

/// The ids of the messages in the mailbox `path`, or of its unread ones, as the sync names them.
/// A message that waits for its expunge counts: the sync shows it too. The mailbox opens read-only.
pub(crate) async fn ids(
    session: &mut Session,
    copies: &mut CopyMarks,
    path: &str,
    unread_only: bool,
) -> Result<Vec<String>> {
    let mailbox = open_path(session, path, false).await?;
    if mailbox.exists == 0 {
        return Ok(Vec::new());
    }
    let keys = if unread_only { "UNSEEN" } else { "ALL" };
    let mut uids = session.uid_search_all(keys, mailbox.exists).await?;
    if !unread_only && uids.len() < mailbox.exists as usize {
        // Some messages left since the mailbox opened, or the search does not name them all.
        let answer = session.uid_list("1:*", "(UID)").await?;
        let all: BTreeSet<u32> = (uids.into_iter())
            .chain(answer.messages.iter().map(|m| m.uid))
            .collect();
        if all.is_empty() && session.hides_mail(mailbox).await? {
            return Err(mailbox_unavailable());
        }
        uids = all.into_iter().collect();
    }
    if session.gmail() {
        return labeled(session, &uids).await;
    }
    Ok(copies.names_in(path, mailbox.uidvalidity, uids.into_iter()))
}

/// The ids that Gmail gives these messages of the open mailbox in every label.
async fn labeled(session: &mut Session, uids: &[u32]) -> Result<Vec<String>> {
    let set: UidSet = uids.iter().copied().collect();
    if set.is_empty() {
        return Ok(Vec::new());
    }
    let items = "(UID X-GM-MSGID)";
    let answer = session
        .uid_fetch(&set.to_string(), items, None, Budget::Listing)
        .await?;
    let named: HashMap<u32, Option<u64>> = (answer.messages.iter())
        .filter(|m| set.contains(m.uid))
        .map(|m| (m.uid, m.gmail_id))
        .collect();
    // A UID without an answer left the mailbox. One without its id did not.
    let ids: Option<BTreeSet<u64>> = named.into_values().collect();
    match ids {
        Some(ids) if !answer.incomplete => Ok(ids.into_iter().map(gmail::remote_id).collect()),
        _ => Err(unreadable_answer()),
    }
}
