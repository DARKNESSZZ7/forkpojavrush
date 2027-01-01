//! `folder_ids` on IMAP: the shared cases with a plain SEARCH, with ESEARCH and with Gmail's
//! extensions, and the ids of messages that have copies.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use hyperbox_conformance::gmail_imap;
use hyperbox_conformance::imap::{FakeImap, PASSWORD, Server};
use hyperbox_conformance::listing::{ListFixture, Place, Refusal};
use hyperbox_conformance::servers::{Mode, closed_port, message, password, settings, source};
use hyperbox_conformance::tls::{Tls, localhost};
use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::{Action, Applied, MailSource};
use hyperbox_imap::ImapSource;

use crate::imap::{PLAIN, World, new_messages, sync_all};

/// `Projects/Ärger & Reise`, as IMAP writes it.
const NAMED: &str = "Projects/&AMQ-rger &- Reise";

struct Fixture {
    tls: Tls,
    imap: FakeImap,
    gmail: bool,
}

async fn imap(capabilities: &[&str]) -> Fixture {
    let World { tls, imap } = World::new(capabilities).await;
    imap.lock().add_mailbox("Junk", &["\\Junk"], 105);
    imap.lock().add_mailbox(NAMED, &[], 106);
    Fixture {
        tls,
        imap,
        gmail: false,
    }
}

async fn plain() -> Fixture {
    imap(PLAIN).await
}

async fn extended() -> Fixture {
    imap(&["ESEARCH", "UIDPLUS", "MOVE"]).await
}

async fn gmail() -> Fixture {
    let tls = localhost();
    let imap = gmail_imap::start(&tls, &[]).await;
    Fixture {
        tls,
        imap,
        gmail: true,
    }
}

mod searched {
    hyperbox_conformance::listing::suite!(super::plain);
}
mod searched_in_one_line {
    hyperbox_conformance::listing::suite!(super::extended);
}
mod on_gmail {
    hyperbox_conformance::listing::suite!(super::gmail);
}

/// Puts the email `n` into a mailbox and returns its id.
fn put(s: &mut Server, gmail: bool, path: &str, n: usize, unread: bool) -> String {
    let flags: &[&str] = if unread { &[] } else { &["\\Seen"] };
    let raw = message(&format!("{n}@example.com"), &format!("Parcel {n}"));
    if gmail {
        let id = 1_000 + n as u64;
        gmail_imap::add(s, id, id, &raw, flags, &[path]);
        return format!("gm:{id}");
    }
    let uid = s.append(path, &raw, "01-Dec-2026 10:00:00 +0000", flags);
    format!("{path}/{}:{uid}", s.mailbox(path).uidvalidity)
}

fn take_away(s: &mut Server, id: &str) {
    let gone: Vec<(String, u32)> = match id.strip_prefix("gm:") {
        Some(id) => (s.mailboxes.iter())
            .flat_map(|b| b.messages.iter().map(move |m| (b.path.clone(), m)))
            .filter(|(_, m)| m.gmail.as_ref().is_some_and(|g| g.id.to_string() == id))
            .map(|(path, m)| (path, m.uid))
            .collect(),
        None => {
            let (path, uid) = (id.rsplit_once('/').unwrap(), id.rsplit_once(':').unwrap());
            vec![(path.0.into(), uid.1.parse().unwrap())]
        }
    };
    for (path, uid) in gone {
        s.expunge(&path, uid);
    }
}

impl ListFixture for Fixture {
    // EXAMINE and SEARCH. Gmail names each message in a FETCH too.
    const REQUESTS: usize = 3;
    const PAGES: usize = 1;
    const WAIT: Option<u64> = None;

    fn source(&self) -> Arc<dyn MailSource> {
        let settings = settings((self.imap.address, Mode::Tls), (closed_port(), Mode::Tls));
        let source = source(settings, password(PASSWORD), &self.tls);
        Arc::new(if self.gmail {
            source.with_gmail_extensions()
        } else {
            source
        })
    }

    fn folder(&self, place: Place) -> String {
        match (place, self.gmail) {
            (Place::Inbox, _) => "INBOX",
            (Place::Trash, true) => gmail_imap::TRASH,
            (Place::Spam, true) => gmail_imap::SPAM,
            (Place::Named, true) => gmail_imap::WORK,
            (Place::Trash, false) => "Trash",
            (Place::Spam, false) => "Junk",
            (Place::Named, false) => NAMED,
            (Place::Absent, _) => "Projects/Gone",
        }
        .into()
    }

    fn add(&self, place: Place, numbers: Range<usize>, unread: bool) -> Vec<String> {
        let mut s = self.imap.lock();
        let path = self.folder(place);
        numbers
            .map(|n| put(&mut s, self.gmail, &path, n, unread))
            .collect()
    }

    fn small_pages(&self) {}

    fn refuse(&self, refusal: Option<(usize, Refusal)>) {
        let mut s = self.imap.lock();
        s.failures.clear();
        s.cuts.clear();
        let Some((_, refusal)) = refusal else {
            return;
        };
        for _ in 0..5 {
            match refusal {
                Refusal::Throttled => s.fail_next("UID SEARCH", "NO [LIMIT] Too many requests"),
                Refusal::Broken => s.fail_next("UID SEARCH", "NO [SERVERBUG] Internal error"),
                Refusal::SignedOut => {
                    s.fail_next("LOGIN", "NO [AUTHENTICATIONFAILED] Invalid credentials");
                    s.fail_next(
                        "AUTHENTICATE",
                        "NO [AUTHENTICATIONFAILED] Invalid credentials",
                    );
                }
                Refusal::Cut => s.cut_next("UID SEARCH", 60),
            }
        }
    }

    fn change_after(&self, _: usize, leave: &[String], comes: usize) {
        let (gmail, leave) = (self.gmail, leave.to_owned());
        let change = move |s: &mut Server| {
            leave.iter().for_each(|id| take_away(s, id));
            put(s, gmail, "INBOX", comes, true);
        };
        self.imap.lock().before = Some(("UID SEARCH".into(), Box::new(change)));
    }

    fn requests(&self) -> usize {
        std::mem::take(&mut self.imap.lock().log).len()
    }
}

async fn ids(source: &ImapSource, folder: &str) -> BTreeSet<String> {
    let ids = source.folder_ids(folder, false).await.unwrap();
    ids.into_iter().collect()
}

fn named<const N: usize>(ids: [&str; N]) -> BTreeSet<String> {
    ids.map(str::to_owned).into()
}

#[tokio::test]
async fn a_copy_has_the_id_of_its_message() {
    let world = World::new(&["UIDPLUS", "MOVE"]).await;
    {
        let mut s = world.imap.lock();
        let one = put(&mut s, false, "INBOX", 1, true);
        assert_eq!(one, "INBOX/101:1");
        s.copy("INBOX", 1, "Archive");
        put(&mut s, false, "Archive", 2, true);
        s.copy("Archive", 2, "Archive");
    }
    let source = world.source();
    let (calls, cursor) = sync_all(&source, None, 10).await;
    let both: BTreeSet<String> = (calls.iter())
        .flat_map(|changes| new_messages(changes))
        .map(|message| message.remote_id.clone())
        .collect();
    let twin = both.iter().find(|id| id.starts_with("Archive/")).unwrap();
    assert_eq!(both, named(["INBOX/101:1", twin]));
    let list = source.folder_ids("Archive", false).await.unwrap();
    assert_eq!(
        list.len(),
        2,
        "an email with two copies is there once: {list:?}"
    );
    assert_eq!(ids(&source, "Archive").await, both);

    // The store has the id of before the move until the next sync.
    let applied = source
        .apply(&Action::Move {
            remote_id: "INBOX/101:1".into(),
            add: vec!["Sent".into()],
            remove: vec!["INBOX".into()],
        })
        .await
        .unwrap();
    assert_eq!(applied, Applied::Unknown);
    assert_eq!(ids(&source, "Sent").await, named(["INBOX/101:1"]));
    assert_eq!(ids(&source, "Archive").await, both);
    assert!(ids(&source, "INBOX").await.is_empty());
    sync_all(&source, Some(cursor), 10).await;
    let sent = ids(&source, "Sent").await;
    assert_eq!(sent.len(), 1);
    assert!(sent.is_subset(&ids(&source, "Archive").await));

    // Both copies go to one place, and the change says the new id.
    let id = sent.into_iter().next().unwrap();
    let applied = source.apply(&Action::Trash { remote_id: id }).await;
    let Applied::Renamed(new) = applied.unwrap() else {
        panic!("the message has no new id");
    };
    assert_eq!(ids(&source, "Trash").await, named([&*new]));
    assert_eq!(ids(&source, "Archive").await, named([twin]));
}

#[tokio::test]
async fn a_mailbox_that_hides_its_mail_is_not_empty() {
    let world = World::new(PLAIN).await;
    let source = world.source();
    {
        let mut s = world.imap.lock();
        put(&mut s, false, "INBOX", 1, true);
        s.refuse_mail("INBOX", "UID", "OK done");
    }
    let list = source.folder_ids("INBOX", false).await;
    assert!(matches!(list, Err(Error::Server { .. })), "{list:?}");
    world.imap.lock().give_mail("INBOX");
    assert_eq!(ids(&source, "INBOX").await, named(["INBOX/101:1"]));
}

#[tokio::test]
async fn a_server_that_refuses_its_own_esearch_gets_a_plain_search() {
    let world = World::new(&["ESEARCH"]).await;
    let source = world.source();
    put(&mut world.imap.lock(), false, "INBOX", 1, true);
    world
        .imap
        .lock()
        .fail_next("UID SEARCH RETURN", "BAD unknown search key");
    assert_eq!(ids(&source, "INBOX").await, named(["INBOX/101:1"]));
    assert_eq!(world.imap.lock().logged("UID SEARCH").len(), 2);
}

#[tokio::test]
async fn an_esearch_that_does_not_name_all_gets_a_plain_search() {
    let world = World::new(&["ESEARCH"]).await;
    let source = world.source();
    for n in 1..=3 {
        put(&mut world.imap.lock(), false, "INBOX", n, true);
    }
    let all = named(["INBOX/101:1", "INBOX/101:2", "INBOX/101:3"]);
    for answer in [
        "COUNT 3 ALL 1:2",
        "COUNT 3",
        "ALL 1:2",
        "COUNT 4000000000 ALL 1:4000000000",
    ] {
        world.imap.lock().extended_answer = Some(answer.into());
        let unread = source.folder_ids("INBOX", true).await.unwrap();
        assert_eq!(unread.into_iter().collect::<BTreeSet<_>>(), all, "{answer}");
    }
}
