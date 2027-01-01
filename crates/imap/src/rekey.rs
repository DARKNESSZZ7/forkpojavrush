//! From mailbox ids to Gmail's ids: a password account whose server has `X-GM-EXT-1` keeps its
//! stored mail when it starts to use [`crate::gmail`]. A copy is named by its mailbox id
//! ([`remote_id_of`]).
//!
//! 1. [`unnamed`] says which copies have no Gmail id yet, and [`ImapSource::gmail_copies`] asks
//!    the server for them. It reads no header and no body.
//! 2. [`rekey`] gives every stored Message its Gmail id and makes the cursor that goes on from
//!    the same marks. It reads nothing from the server.
//!
//! A copy whose header has to be read once waits in the cursor ([`State::read_header`]): the one
//! of an email that the store had together with another one of the same Message-ID, and one whose
//! Gmail id the server did not give.

use std::collections::{BTreeMap, HashMap, HashSet};

use hyperbox_core::contract::source::SyncCursor;
use hyperbox_core::contract::{Error, Result};

use crate::cursor::{Loc, State, parse_remote_id, remote_id_of};
use crate::session::{Budget, Session};
use crate::uidset::UidSet;
use crate::{ImapSource, gmail};

/// A copy in a mailbox, with the ids of its email and of its conversation in Gmail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GmailId {
    pub message: u64,
    pub thread: u64,
}

impl GmailId {
    /// The `remote_id` of the Message.
    pub fn remote_id(&self) -> String {
        gmail::remote_id(self.message)
    }
}

/// What happens to one stored Message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rekeyed {
    pub old: String,
    /// `None`: Gmail did not name it. The Message stays under its old id.
    pub new: Option<GmailId>,
    /// The mailboxes where only another email with its Message-ID is.
    pub left: Vec<String>,
}

fn state_of(cursor: Option<&SyncCursor>) -> Result<State> {
    match cursor {
        Some(cursor) => State::decode(cursor)
            .ok_or_else(|| Error::CursorExpired("this is not an IMAP account cursor".into())),
        None => Ok(State::default()),
    }
}

/// Every known copy, by its mailbox id.
fn copies(state: &State) -> impl Iterator<Item = (Loc, String)> + '_ {
    state.folders.iter().flat_map(|f| {
        f.known.keys().map(move |&uid| {
            let loc = Loc { folder: f.id, uid };
            (loc, remote_id_of(&f.path, f.uidvalidity, uid))
        })
    })
}

/// The copies of the cursor and of the `stored` Messages that `named` does not have, one mailbox
/// after the other.
pub fn unnamed(
    cursor: Option<&SyncCursor>,
    stored: &[String],
    named: impl Fn(&str) -> bool,
) -> Result<Vec<String>> {
    let state = state_of(cursor)?;
    let mut wanted: Vec<String> = copies(&state).map(|(_, copy)| copy).collect();
    let mut asked: HashSet<String> = wanted.iter().cloned().collect();
    let others = stored
        .iter()
        .filter(|id| gmail::id(id).is_none() && parse_remote_id(id).is_some());
    for id in others {
        if asked.insert(id.clone()) {
            wanted.push(id.clone());
        }
    }
    wanted.retain(|copy| !named(copy));
    Ok(wanted)
}

/// The Gmail id of each `stored` Message, and the cursor to go on from. `ids` is what the server
/// said, by copy.
pub fn rekey(
    cursor: Option<&SyncCursor>,
    stored: &[String],
    ids: &HashMap<String, GmailId>,
) -> Result<(Vec<Rekeyed>, Option<SyncCursor>)> {
    let mut state = state_of(cursor)?;
    let by_copy: HashMap<String, Loc> = copies(&state).map(|(loc, copy)| (copy, loc)).collect();
    let id_at: HashMap<Loc, GmailId> = by_copy
        .iter()
        .filter_map(|(copy, loc)| Some((*loc, *ids.get(copy)?)))
        .collect();
    // The store can name a Message by a copy that is gone (`State::promote`).
    let mut by_name: HashMap<String, Loc> = HashMap::new();
    let mut aliases: HashMap<Loc, Vec<Loc>> = HashMap::new();
    let mut known: Vec<Loc> = by_copy.values().copied().collect();
    known.sort_unstable();
    for &loc in &known {
        if state.is_alias(loc) {
            aliases.entry(state.canonical(loc)).or_default().push(loc);
        } else {
            by_name.insert(state.remote_id(loc), loc);
        }
    }

    let mut claimed: HashSet<u64> = HashSet::new();
    let mut rows = Vec::with_capacity(stored.len());
    for old in stored.iter().filter(|id| gmail::id(id).is_none()) {
        let own = by_name.get(old).or_else(|| by_copy.get(old)).copied();
        let mut of_message: Vec<Loc> = own.into_iter().collect();
        of_message.extend(own.and_then(|loc| aliases.get(&loc)).into_iter().flatten());
        let new = of_message
            .iter()
            .find_map(|loc| id_at.get(loc))
            .or_else(|| ids.get(old))
            .copied();
        let mut left = Vec::new();
        if let Some(new) = new {
            claimed.insert(new.message);
            let path = |loc: &Loc| state.folder(loc.folder).map(|f| f.path.as_str());
            let (other, mine): (Vec<&Loc>, Vec<&Loc>) = of_message
                .iter()
                .partition(|loc| id_at.get(*loc).is_some_and(|id| id.message != new.message));
            let mine: HashSet<&str> = mine.into_iter().filter_map(path).collect();
            for path in other.into_iter().filter_map(path) {
                if !mine.contains(path) && !left.iter().any(|l| l == path) {
                    left.push(path.to_owned());
                }
            }
        }
        rows.push(Rekeyed {
            old: old.clone(),
            new,
            left,
        });
    }

    if cursor.is_none() {
        return Ok((rows, None));
    }
    // One copy of each email that no stored Message is now.
    let mut unread: BTreeMap<u64, Loc> = BTreeMap::new();
    let mut nameless = Vec::new();
    for &loc in &known {
        match id_at.get(&loc) {
            Some(id) if claimed.contains(&id.message) => {}
            Some(id) => {
                unread.entry(id.message).or_insert(loc);
            }
            None => nameless.push((loc, state.remote_id(loc))),
        }
    }
    let gmail_ids = id_at.into_iter().map(|(loc, id)| (loc, id.message));
    state.use_gmail_ids(gmail_ids.collect());
    for (id, loc) in unread {
        state.read_header(loc, gmail::remote_id(id));
    }
    for (loc, name) in nameless {
        state.read_header(loc, name);
    }
    Ok((rows, Some(state.encode())))
}

impl ImapSource {
    /// The Gmail ids of these copies, without the copies that the server does not name: gone,
    /// or in a mailbox that does not open or has another UIDVALIDITY now. [`Error::Rejected`]
    /// when the server is not Gmail.
    pub async fn gmail_copies(&self, copies: &[String]) -> Result<Vec<(String, GmailId)>> {
        let mut slot = self.connection.lock().await;
        let mut session = self.connection(&mut slot).await?;
        let result = named(&mut session, copies).await;
        Self::settle(&mut slot, session, result)
    }
}

async fn named(session: &mut Session, copies: &[String]) -> Result<Vec<(String, GmailId)>> {
    if !session.has("X-GM-EXT-1") {
        return Err(Error::Rejected("The server has no Gmail ids".into()));
    }
    let mut mailboxes: BTreeMap<(&str, u32), UidSet> = BTreeMap::new();
    let mut uids: BTreeMap<(&str, u32), Vec<u32>> = BTreeMap::new();
    for (path, uidvalidity, uid) in copies.iter().filter_map(|copy| parse_remote_id(copy)) {
        uids.entry((path, uidvalidity)).or_default().push(uid);
    }
    for (mailbox, uids) in uids {
        mailboxes.insert(mailbox, uids.into_iter().collect());
    }
    let mut named = Vec::with_capacity(copies.len());
    for ((path, uidvalidity), uids) in mailboxes {
        match session.try_examine(path).await? {
            Some(mailbox) if mailbox.uidvalidity == uidvalidity => {}
            _ => continue,
        }
        let answer = session
            .uid_fetch(
                &uids.to_string(),
                "(UID X-GM-MSGID X-GM-THRID)",
                None,
                Budget::Listing,
            )
            .await;
        let answer = match answer {
            Ok(answer) => answer,
            Err(e) => {
                session.refused(e).await?;
                continue;
            }
        };
        for m in answer.messages.iter().filter(|m| uids.contains(m.uid)) {
            if let (Some(message), Some(thread)) = (m.gmail_id, m.gmail_thread) {
                let copy = remote_id_of(path, uidvalidity, m.uid);
                named.push((copy, GmailId { message, thread }));
            }
        }
    }
    Ok(named)
}

#[cfg(test)]
mod tests {
    use hyperbox_core::contract::model::Flags;

    use super::*;

    fn id(message: u64) -> GmailId {
        GmailId {
            message,
            thread: message + 1000,
        }
    }

    /// INBOX 1 is the Message, All Mail 7 and Work 3 are its copies.
    fn one_message() -> State {
        let mut state = State::default();
        let inbox = state.add_folder("INBOX", 5, 0, 2);
        let all = state.add_folder("All Mail", 6, 0, 8);
        let work = state.add_folder("Work", 7, 0, 4);
        let own = Loc {
            folder: inbox,
            uid: 1,
        };
        state.add(own, Flags::default(), None);
        for (folder, uid) in [(all, 7), (work, 3)] {
            state.add(Loc { folder, uid }, Flags::default(), Some(own));
        }
        state
    }

    fn said(ids: &[(&str, u64)]) -> HashMap<String, GmailId> {
        let said = ids.iter().map(|&(copy, n)| (copy.to_owned(), id(n)));
        said.collect()
    }

    fn waiting(cursor: &SyncCursor) -> Vec<String> {
        let state = State::decode(cursor).unwrap();
        let all: HashSet<u32> = state.folders.iter().map(|f| f.id).collect();
        let waiting = state.not_renamed(&all);
        waiting.into_iter().map(|l| state.remote_id(l)).collect()
    }

    #[test]
    fn one_email_with_three_labels_gets_one_id() {
        let cursor = one_message().encode();
        let stored = ["INBOX/5:1".to_owned()];
        let unnamed = unnamed(Some(&cursor), &stored, |copy| copy == "Work/7:3").unwrap();
        assert_eq!(unnamed, ["INBOX/5:1", "All Mail/6:7"]);
        let ids = said(&[("INBOX/5:1", 9), ("All Mail/6:7", 9), ("Work/7:3", 9)]);
        let (rows, cursor) = rekey(Some(&cursor), &stored, &ids).unwrap();
        assert_eq!(
            rows,
            [Rekeyed {
                old: "INBOX/5:1".into(),
                new: Some(id(9)),
                left: Vec::new(),
            }]
        );
        let cursor = cursor.unwrap();
        assert!(waiting(&cursor).is_empty());
        let state = State::decode(&cursor).unwrap();
        for f in &state.folders {
            assert!(f.aliases.is_empty());
            assert_eq!(f.gmail_ids.values().copied().collect::<Vec<_>>(), [9]);
        }
    }

    /// Two emails with one Message-ID were one Message. The other one is read as a new email.
    #[test]
    fn the_second_email_of_a_message_id_waits_for_its_header() {
        let cursor = one_message().encode();
        let stored = ["INBOX/5:1".to_owned()];
        let ids = said(&[("INBOX/5:1", 9), ("All Mail/6:7", 9), ("Work/7:3", 4)]);
        let (rows, cursor) = rekey(Some(&cursor), &stored, &ids).unwrap();
        assert_eq!(rows[0].new, Some(id(9)));
        assert_eq!(rows[0].left, ["Work"]);
        assert_eq!(waiting(&cursor.unwrap()), ["gm:4"]);
    }

    #[test]
    fn two_stored_messages_can_be_one_email() {
        let mut state = one_message();
        let own = Loc { folder: 2, uid: 7 };
        state.add(own, Flags::default(), None);
        let stored = ["INBOX/5:1".to_owned(), "All Mail/6:7".to_owned()];
        let ids = said(&[("INBOX/5:1", 9), ("All Mail/6:7", 9), ("Work/7:3", 9)]);
        let (rows, _) = rekey(Some(&state.encode()), &stored, &ids).unwrap();
        assert!(rows.iter().all(|row| row.new == Some(id(9))));
        assert_eq!(rows.len(), 2);
    }

    /// The name of a gone copy, a copy without an answer, and a Message that no copy names.
    #[test]
    fn a_message_that_gmail_does_not_name_stays() {
        let mut state = one_message();
        let (old, next) = (Loc { folder: 1, uid: 1 }, Loc { folder: 3, uid: 3 });
        state.promote(old, next);
        state.remove(old);
        let cursor = state.encode();
        let stored = ["INBOX/5:1".to_owned(), "Old/1:1".to_owned()];
        let (rows, now) = rekey(Some(&cursor), &stored, &said(&[("Work/7:3", 9)])).unwrap();
        assert_eq!(rows[0].new, Some(id(9)));
        assert_eq!(rows[1].new, None);
        assert_eq!(waiting(&now.unwrap()), ["All Mail/6:7"]);
        let (rows, now) = rekey(Some(&cursor), &stored, &HashMap::new()).unwrap();
        assert!(rows.iter().all(|row| row.new.is_none()));
        let mut names = waiting(&now.unwrap());
        names.sort();
        assert_eq!(names, ["All Mail/6:7", "INBOX/5:1"]);
    }
}
