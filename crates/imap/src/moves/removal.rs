//! The removal of a copy beside an email that stays where it is, as a label of Proton Mail
//! Bridge. A wrong UID here takes away another email.

use std::collections::{HashMap, HashSet};

use hyperbox_core::contract::{Error, Result};

use super::{Done, End, Mail, Results, headers_of, identity_of, present};
use crate::session::Session;
use crate::sync::Copy;
use crate::uidset::UidSet;

/// Two emails can have one Message-ID, so of the copies that the search found in the open
/// mailbox only those of the same email stay in `found`. A Message whose Message-ID only other
/// emails have there gets a refusal.
pub(super) async fn of_the_same_email(
    session: &mut Session,
    found: &mut Vec<Copy>,
    searched: &HashMap<String, Vec<usize>>,
    mails: &[Mail<'_>],
    results: &mut Results,
) -> Result<()> {
    if found.is_empty() {
        return Ok(());
    }
    let uids: UidSet = found.iter().map(|copy| copy.uid).collect();
    let fetched = headers_of(session, &uids).await?;
    let (mut same, mut other) = (HashSet::new(), HashSet::new());
    found.retain(|copy| {
        let fetched = fetched.get(&copy.uid).and_then(|f| f.as_ref().ok());
        let identity = fetched.and_then(|f| identity_of(Some(copy.message_id.clone()), f));
        let members = &searched[&copy.message_id];
        let is_same = identity.is_some() && members.iter().any(|&i| mails[i].identity == identity);
        let ids = if is_same { &mut same } else { &mut other };
        ids.insert(copy.message_id.clone());
        is_same
    });
    for &i in other.difference(&same).flat_map(|id| &searched[id]) {
        let error = "the mailbox has another email with the same Message-ID";
        results[mails[i].at] = Some(Err(Error::Rejected(error.into())));
    }
    Ok(())
}

/// Without the right to delete here, a server can answer OK and do nothing (RFC 4314 §4). Such
/// copies go out of `uids` with a refusal.
pub(super) async fn take_out_what_stays(
    session: &mut Session,
    uids: &mut Vec<u32>,
    done: &mut Done,
) -> Result<()> {
    let there = present(session, &uids.iter().copied().collect()).await?;
    let stay: Vec<u32> = uids.extract_if(.., |uid| there.contains(uid)).collect();
    unmark(session, &stay).await;
    let error = "the server does not remove mail from this mailbox";
    let refused = stay.into_iter();
    let refused = refused.map(|uid| (uid, End::Failed(Error::Rejected(error.into()))));
    done.0.extend(refused);
    Ok(())
}

/// Another app removes what has the mark `\Deleted`, so a copy that stays loses it again.
pub(super) async fn unmark(session: &mut Session, uids: &[u32]) {
    if uids.is_empty() || !session.usable() {
        return;
    }
    let uids: UidSet = uids.iter().copied().collect();
    let unmarked = session.uid_store(&uids, "-FLAGS.SILENT", &["\\Deleted"]);
    if let Err(e) = unmarked.await {
        log::warn!("IMAP: a message that stays keeps the mark \\Deleted: {e}");
    }
}
