//! Gmail over IMAP on the fake server: each label is a mailbox, and an email has a copy in each
//! of its labels and in All Mail.

use std::collections::BTreeSet;

use crate::imap::{FakeImap, Gmail, Server};
use crate::servers::Mode;
use crate::tls::Tls;

pub const INBOX: &str = "INBOX";
pub const ALL: &str = "[Gmail]/All Mail";
pub const SENT: &str = "[Gmail]/Sent Mail";
pub const DRAFTS: &str = "[Gmail]/Drafts";
pub const STARRED: &str = "[Gmail]/Starred";
pub const SPAM: &str = "[Gmail]/Spam";
pub const TRASH: &str = "[Gmail]/Trash";
/// Two labels of the person.
pub const WORK: &str = "Work";
pub const TRAVEL: &str = "Travel";

const MAILBOXES: [(&str, &[&str]); 9] = [
    (INBOX, &[]),
    (ALL, &["\\All"]),
    (SENT, &["\\Sent"]),
    (DRAFTS, &["\\Drafts"]),
    (STARRED, &["\\Flagged"]),
    (SPAM, &["\\Junk"]),
    (TRASH, &["\\Trash"]),
    (WORK, &[]),
    (TRAVEL, &[]),
];

/// The label that an email in this mailbox has. `None`: All Mail, and a mailbox that is not of
/// this module.
pub(crate) fn label(mailbox: &str) -> Option<&str> {
    Some(match mailbox {
        INBOX => "\\Inbox",
        SENT => "\\Sent",
        DRAFTS => "\\Draft",
        STARRED => "\\Starred",
        SPAM => "\\Spam",
        TRASH => "\\Trash",
        _ if mailbox.starts_with("[Gmail]") => return None,
        _ => mailbox,
    })
}

/// Gmail without the mailboxes `hidden`: the person can hide each one from IMAP.
pub async fn start(tls: &Tls, hidden: &[&str]) -> FakeImap {
    let capabilities = ["X-GM-EXT-1", "UIDPLUS", "MOVE", "CONDSTORE", "ENABLE"];
    let imap = FakeImap::start(Mode::Tls, tls, &capabilities).await;
    {
        let mut s = imap.lock();
        for (n, (path, attributes)) in (1..).zip(MAILBOXES) {
            if !hidden.contains(&path) {
                s.add_mailbox(path, attributes, 100 + n);
            }
        }
    }
    imap
}

/// Adds an email of today with these labels (as mailboxes). Its id is `id`; the conversation is
/// `thread`.
pub fn add(s: &mut Server, id: u64, thread: u64, raw: &str, flags: &[&str], labels: &[&str]) {
    let today = jiff::Timestamp::now().strftime("%d-%b-%Y %H:%M:%S +0000");
    let gmail = Gmail {
        id,
        thread,
        labels: (labels.iter().filter_map(|l| label(l)).map(str::to_owned)).collect(),
    };
    for path in homes(s, &gmail.labels) {
        let uid = s.append(&path, raw, &today.to_string(), flags);
        s.message(&path, uid).gmail = Some(gmail.clone());
    }
}

/// The mailboxes that show an email with these labels.
fn homes(s: &Server, labels: &BTreeSet<String>) -> Vec<String> {
    let bin = ["\\Trash", "\\Spam"].iter().find(|l| labels.contains(**l));
    (s.mailboxes.iter().map(|m| &m.path))
        .filter(|path| match (label(path), bin) {
            (own, Some(bin)) => own == Some(bin),
            (None, None) => true,
            (Some(own), None) => labels.contains(own),
        })
        .cloned()
        .collect()
}

/// What Gmail does after a client changed the labels or the flags of a copy, or moved one: every
/// mailbox shows the email as its newest copy says.
pub fn settle(s: &mut Server) {
    let mut ids = BTreeSet::new();
    for m in s.mailboxes.iter().flat_map(|b| &b.messages) {
        ids.extend(m.gmail.as_ref().map(|g| g.id));
    }
    for id in ids {
        let copies: Vec<(String, u32, u64)> = (s.mailboxes.iter())
            .flat_map(|b| b.messages.iter().map(|m| (b.path.clone(), m)))
            .filter(|(_, m)| m.gmail.as_ref().is_some_and(|g| g.id == id))
            .map(|(path, m)| (path, m.uid, m.modseq))
            .collect();
        let (path, uid, _) = copies.iter().max_by_key(|c| c.2).unwrap().clone();
        let newest = s.message(&path, uid);
        let (mut gmail, flags) = (newest.gmail.clone().unwrap(), newest.flags.clone());
        if flags.contains("\\Flagged") {
            gmail.labels.insert("\\Starred".into());
        } else {
            gmail.labels.remove("\\Starred");
        }
        // A label that several copies still name, without a copy in its mailbox: a client moved
        // that copy away.
        let labels: Vec<BTreeSet<String>> = (copies.iter())
            .map(|(path, uid, _)| s.message(path, *uid).gmail.clone().unwrap().labels)
            .collect();
        let moved_away = |l: &str| {
            let home = s.mailboxes.iter().find(|b| label(&b.path) == Some(l));
            labels.len() > 1
                && home.is_some_and(|b| copies.iter().all(|c| c.0 != b.path))
                && labels.iter().all(|labels| labels.contains(l))
        };
        gmail.labels.retain(|l| !moved_away(l));
        if gmail.labels.contains("\\Trash") {
            gmail.labels.remove("\\Inbox");
        }
        let homes = homes(s, &gmail.labels);
        for home in &homes {
            if !copies.iter().any(|c| c.0 == *home) {
                let new = s.copy(&path, uid, home);
                s.message(home, new).gmail = Some(gmail.clone());
            }
        }
        for (path, uid, _) in copies.clone() {
            // A copy that a client put beside the one that was there is no second email.
            let first = copies.iter().filter(|c| c.0 == path).map(|c| c.1).min();
            if !homes.contains(&path) || first != Some(uid) {
                s.expunge(&path, uid);
                continue;
            }
            let copy = s.message(&path, uid);
            if copy.flags != flags || copy.gmail.as_ref().unwrap().labels != gmail.labels {
                s.modseq += 1;
                let modseq = s.modseq;
                let copy = s.message(&path, uid);
                copy.flags.clone_from(&flags);
                copy.gmail = Some(gmail.clone());
                copy.modseq = modseq;
            }
        }
    }
}
