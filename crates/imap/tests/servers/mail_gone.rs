//! Another app deletes mail: it leaves the store at the next sync. Mail that still exists stays,
//! also when the server refuses a part of its answer.

use std::collections::{BTreeMap, HashSet};

use hyperbox_core::contract::source::{Action, Change, MailSource, StoredMessages, SyncCursor};
use hyperbox_core::contract::{BoxFuture, Error, Result};
use hyperbox_imap::ImapSource;

use super::imap::{CONDSTORE, PLAIN, QRESYNC, World};
use super::unopened::{DAY_1, mail};
use hyperbox_conformance::imap::{Gmail, Server};

/// What the store holds after the changes: the folders of each remote id.
#[derive(Default)]
struct Stored {
    messages: BTreeMap<String, Vec<String>>,
    cursor: Option<SyncCursor>,
}

impl Stored {
    fn apply(&mut self, changes: Vec<Change>) {
        for change in changes {
            match change {
                Change::Summary(m) => {
                    self.messages.insert(m.remote_id, m.folders);
                }
                Change::Folders { remote_id, folders } => {
                    if let Some(stored) = self.messages.get_mut(&remote_id) {
                        *stored = folders;
                    }
                }
                Change::Deleted { remote_id } => {
                    self.messages.remove(&remote_id);
                }
                _ => {}
            }
        }
    }

    /// One page of a sync: whether more follow.
    async fn page(&mut self, source: &ImapSource, limit: usize) -> bool {
        let page = source.sync(self.cursor.as_ref(), limit).await.unwrap();
        self.apply(page.changes);
        self.cursor = Some(page.cursor);
        page.more
    }

    async fn sync(&mut self, source: &ImapSource, limit: usize) {
        for _ in 0..40 {
            if !self.page(source, limit).await {
                return;
            }
        }
        panic!("the sync does not end");
    }

    fn count(&self, folder: &str) -> usize {
        let folders = self.messages.values();
        folders.filter(|f| f.iter().any(|f| f == folder)).count()
    }
}

/// Gmail over IMAP: "All Mail" has each message that is not in Spam or Trash.
async fn gmail(messages: u64) -> World {
    let world = World::new(&["X-GM-EXT-1", "UIDPLUS"]).await;
    let mut s = world.imap.lock();
    s.add_mailbox("All Mail", &["\\All"], 106);
    s.add_mailbox("Spam", &["\\Junk"], 107);
    for id in 1..=messages {
        let uid = s.append("All Mail", &mail(&format!("m{id}")), DAY_1, &[]);
        s.message("All Mail", uid).gmail = Some(Gmail {
            id,
            thread: id,
            labels: ["\\Inbox".to_owned()].into(),
        });
        s.copy("All Mail", uid, "INBOX");
    }
    drop(s);
    world
}

/// Gmail moves each message of "All Mail" to the Trash, and out of its labels.
fn trash_all(world: &World) {
    let mut s = world.imap.lock();
    for uid in s.uids("All Mail") {
        let copy = s.copy("All Mail", uid, "Trash");
        let gmail = s.message("Trash", copy).gmail.as_mut().unwrap();
        gmail.labels = ["\\Trash".to_owned()].into();
        s.expunge("All Mail", uid);
    }
    for uid in s.uids("INBOX") {
        s.expunge("INBOX", uid);
    }
}

fn empty(world: &World, folder: &str) {
    let mut s = world.imap.lock();
    for uid in s.uids(folder) {
        s.expunge(folder, uid);
    }
}

/// The mail goes to the Trash after some pages of a sync, and out of it after some more.
#[tokio::test]
async fn gmail_mail_that_leaves_the_trash_during_a_sync_goes() {
    for (trashed, emptied) in (0..6).flat_map(|t| (t..8).map(move |e| (t, e))) {
        let world = gmail(3).await;
        let source = world.source().with_gmail_extensions();
        let mut stored = Stored::default();
        stored.sync(&source, 10).await;
        assert_eq!(stored.count("INBOX"), 3);

        for page in 0..8 {
            if page == trashed {
                trash_all(&world);
            }
            if page == emptied {
                empty(&world, "Trash");
            }
            stored.page(&source, 1).await;
        }
        stored.sync(&source, 1).await;
        assert_eq!(stored.messages, BTreeMap::new(), "{trashed} {emptied}");
    }
}

/// Hyperbox moves each message of the Inbox to the Trash. The store has the ids that the move
/// gave, and the cursor of the last sync does not.
fn move_to_trash(world: &World, stored: &mut Stored) {
    let mut s = world.imap.lock();
    for uid in s.uids("INBOX") {
        let copy = s.copy("INBOX", uid, "Trash");
        s.expunge("INBOX", uid);
        let moved = stored.messages.remove(&format!("INBOX/101:{uid}"));
        assert!(moved.is_some(), "{uid}");
        let id = format!("Trash/104:{copy}");
        stored.messages.insert(id, vec!["Trash".into()]);
    }
}

/// `inbox` messages in the Inbox, and with `left` one that is in the Trash since long.
async fn plain(capabilities: &[&str], inbox: usize, left: bool) -> (World, ImapSource, Stored) {
    let world = World::new(capabilities).await;
    {
        let mut s = world.imap.lock();
        for i in 0..inbox {
            s.append("INBOX", &mail(&format!("m{i}")), DAY_1, &[]);
        }
        if left {
            s.append("Trash", &mail("old"), DAY_1, &[]);
        }
    }
    let source = world.source();
    let mut stored = Stored::default();
    stored.sync(&source, 500).await;
    assert_eq!(stored.count("INBOX"), inbox);
    (world, source, stored)
}

#[tokio::test]
async fn mail_that_another_app_deletes_goes() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        for left in [false, true] {
            let (world, source, mut stored) = plain(capabilities, 3, left).await;
            world.imap.lock().expunge("INBOX", 1);
            stored.sync(&source, 500).await;
            assert_eq!(stored.count("INBOX"), 2, "{capabilities:?}");

            move_to_trash(&world, &mut stored);
            let first = world.imap.lock().uids("Trash")[usize::from(left)];
            world.imap.lock().expunge("Trash", first);
            stored.sync(&source, 500).await;
            let trash = 1 + usize::from(left);
            assert_eq!(stored.count("Trash"), trash, "{capabilities:?} {left}");

            empty(&world, "Trash");
            stored.sync(&source, 500).await;
            assert_eq!(stored.messages, BTreeMap::new(), "{capabilities:?} {left}");
        }
    }
}

#[tokio::test]
async fn a_large_trash_that_another_app_empties_is_empty() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let (world, source, mut stored) = plain(capabilities, 3000, true).await;
        move_to_trash(&world, &mut stored);
        assert_eq!(stored.count("Trash"), 3001);
        empty(&world, "Trash");
        stored.sync(&source, 500).await;
        assert_eq!(stored.messages, BTreeMap::new(), "{capabilities:?}");
    }
}

/// A sync without changes asks for no message, also after another app deleted some.
#[tokio::test]
async fn a_sync_without_changes_asks_for_no_mail() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let (world, source, mut stored) = plain(capabilities, 3, true).await;
        stored.sync(&source, 500).await;
        world.imap.lock().log.clear();
        stored.sync(&source, 500).await;
        let before = world.imap.lock().log.len();

        move_to_trash(&world, &mut stored);
        empty(&world, "Trash");
        stored.sync(&source, 500).await;
        world.imap.lock().log.clear();
        stored.sync(&source, 500).await;
        let s = world.imap.lock();
        assert_eq!(s.logged("UID "), [""; 0], "{capabilities:?}");
        assert_eq!(s.log.len(), before, "{:?}", s.log);
    }
}

fn deleted(ids: &[&str]) -> Vec<Change> {
    ids.iter()
        .map(|id| Change::Deleted {
            remote_id: (*id).into(),
        })
        .collect()
}

#[tokio::test]
async fn a_check_of_stored_mail_names_what_is_gone() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let (world, source, _) = plain(capabilities, 3, true).await;
        world.imap.lock().expunge("INBOX", 2);
        // The last two: an id of a former UIDVALIDITY, and one that is not a mailbox id.
        let ids = ["INBOX/101:1", "INBOX/101:2", "Trash/104:1", "Trash/104:9"];
        let ids = ids.into_iter().chain(["Trash/99:8", "gm:7"]);
        let ids: Vec<String> = ids.map(String::from).collect();
        let gone = source.recheck_members(&ids).await.unwrap();
        assert_eq!(gone, deleted(&["INBOX/101:2", "Trash/104:9"]));

        empty(&world, "Trash");
        let gone = source.recheck_members(&ids[2..3]).await.unwrap();
        assert_eq!(gone, deleted(&["Trash/104:1"]));
    }
}

#[tokio::test]
async fn a_check_of_stored_mail_that_the_server_refuses_is_an_error() {
    let faults: &[fn(&mut Server)] = &[
        |s| s.refuse("Trash", "NO [NOPERM] no"),
        |s| s.refuse_mail("Trash", "", "NO [SERVERBUG] no"),
        |s| s.refuse_mail("Trash", "", "OK done"),
        |s| s.refuse_mail("Trash", "", "* BYE closing"),
    ];
    for (i, fault) in faults.iter().enumerate() {
        let (world, source, _) = plain(QRESYNC, 0, true).await;
        fault(&mut world.imap.lock());
        let answer = source.recheck_members(&["Trash/104:1".into()]).await;
        assert!(answer.is_err(), "{i}: {answer:?}");
    }
}

#[tokio::test]
async fn a_check_of_stored_gmail_mail_looks_in_each_mailbox() {
    let world = gmail(4).await;
    let source = world.source().with_gmail_extensions();
    {
        let mut s = world.imap.lock();
        for (uid, to) in [(1, "Trash"), (2, "Spam")] {
            s.copy("All Mail", uid, to);
            s.expunge("All Mail", uid);
        }
        s.expunge("All Mail", 3);
    }
    let ids: Vec<String> = (1..=4).map(|id| format!("gm:{id}")).collect();
    let gone = source.recheck_members(&ids).await.unwrap();
    assert_eq!(gone, deleted(&["gm:3"]));

    // The person can hide a mailbox from IMAP: then nothing tells what it has.
    world.imap.lock().refuse("Spam", "NO [NONEXISTENT] no");
    assert!(source.recheck_members(&ids).await.is_err());
    world.imap.lock().open_again("Spam");
    world.imap.lock().mailbox("Spam").attributes.clear();
    let gone = source.recheck_members(&ids).await.unwrap();
    assert_eq!(gone, []);
}

/// A sync with a fault of the server: each page gives its changes or an error.
async fn sync_with_fault(stored: &mut Stored, source: &ImapSource) {
    for _ in 0..10 {
        let Ok(page) = source.sync(stored.cursor.as_ref(), 500).await else {
            return;
        };
        stored.apply(page.changes);
        stored.cursor = Some(page.cursor);
        if !page.more {
            return;
        }
    }
}

#[tokio::test]
async fn a_fault_of_the_server_removes_no_mail() {
    type Fault = (&'static str, fn(&mut Server));
    const BYE: &str = "* BYE closing";
    let faults: &[Fault] = &[
        ("does not open", |s| s.refuse("Trash", "NO [NOPERM] no")),
        ("refuses its mail", |s| {
            s.refuse_mail("Trash", "", "NO [SERVERBUG] no")
        }),
        ("refuses the list of its mail", |s| {
            s.refuse_mail("Trash", "FETCH", "NO [SERVERBUG] no")
        }),
        ("refuses the search", |s| {
            s.refuse_mail("Trash", "SEARCH", "NO [SERVERBUG] no")
        }),
        ("names none of its mail", |s| {
            s.refuse_mail("Trash", "", "OK done")
        }),
        ("closes before the folder", |s| {
            s.fail_next("EXAMINE \"Trash\"", BYE)
        }),
        ("closes in the folder", |s| s.refuse_mail("Trash", "", BYE)),
        ("cuts the list off", |s| {
            s.refuse_mail("Trash", "FETCH", "* BYE closing\r\n* 1 FETCH (UID 1")
        }),
        ("has no mail, and does not open", |s| {
            s.refuse("Trash", "* 0 EXISTS\r\nNO [SERVERBUG] no")
        }),
        ("is another folder", |s| s.mailbox("Trash").uidvalidity += 1),
    ];
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        for (name, fault) in faults {
            for left in [false, true] {
                let note = format!("{name} {capabilities:?} {left}");
                let (world, source, mut stored) = plain(capabilities, 3, left).await;
                move_to_trash(&world, &mut stored);
                let trash = 3 + usize::from(left);
                fault(&mut world.imap.lock());
                sync_with_fault(&mut stored, &source).await;
                assert_eq!(stored.count("Trash"), trash, "{note}");
                // The first gives new ids. The second says that nothing changed.
                if ["is another folder", "names none of its mail"].contains(name) {
                    continue;
                }

                world.imap.lock().open_again("Trash");
                world.imap.lock().give_mail("Trash");
                stored.sync(&source, 500).await;
                assert_eq!(stored.count("Trash"), trash, "{note}, after it");
                empty(&world, "Trash");
                stored.sync(&source, 500).await;
                assert_eq!(stored.messages, BTreeMap::new(), "{note}, empty");
            }
        }
    }
}

/// Another app deletes in the way of many phones: a copy in the Trash, `\Deleted` on the message
/// in the Inbox, and the expunge some time later.
fn mark_deleted(world: &World, copy: bool) {
    let mut s = world.imap.lock();
    if copy {
        s.copy("INBOX", 1, "Trash");
    }
    s.set_flags("INBOX", 1, &["\\Seen", "\\Deleted"]);
}

fn folders(stored: &Stored) -> Vec<Vec<String>> {
    stored.messages.values().cloned().collect()
}

#[tokio::test]
async fn mail_that_waits_for_its_expunge_is_only_in_the_trash() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let (world, source, mut stored) = plain(capabilities, 1, false).await;
        mark_deleted(&world, true);
        source.refresh();
        stored.sync(&source, 500).await;
        assert_eq!(folders(&stored), [["Trash"]], "{capabilities:?}");
        // The cursor keeps it.
        stored.sync(&source, 500).await;
        assert_eq!(folders(&stored), [["Trash"]], "{capabilities:?}");
        let id = stored.messages.keys().next().unwrap().clone();
        for change in source.recheck_actions(&[id]).await.unwrap() {
            if let Change::Folders { folders, .. } = change {
                assert_eq!(folders, ["Trash"], "{capabilities:?}");
            }
        }

        world.imap.lock().expunge("INBOX", 1);
        stored.sync(&source, 500).await;
        assert_eq!(folders(&stored), [["Trash"]], "{capabilities:?}");
        empty(&world, "Trash");
        stored.sync(&source, 500).await;
        assert_eq!(stored.messages, BTreeMap::new(), "{capabilities:?}");
    }
}

/// The store of the account, for a folder page that asks for no header again.
pub(crate) struct AllStored;

impl StoredMessages for AllStored {
    fn existing<'a>(&'a self, ids: &'a [String]) -> BoxFuture<'a, Result<HashSet<String>>> {
        Box::pin(async { Ok(ids.iter().cloned().collect()) })
    }
}

/// The open folder has its own refresh, before the next sync of the account.
#[tokio::test]
async fn a_page_of_the_inbox_shows_no_mail_that_waits_for_its_expunge() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        for cached in [false, true] {
            let (world, source, mut stored) = plain(capabilities, 1, false).await;
            world.imap.lock().copy("INBOX", 1, "Trash");
            stored.sync(&source, 500).await;
            assert_eq!(folders(&stored), [["INBOX", "Trash"]], "{capabilities:?}");

            world.imap.lock().set_flags("INBOX", 1, &["\\Deleted"]);
            let account = stored.cursor.clone();
            let page = if cached {
                source.folder_page_cached("INBOX", None, 50, account.as_ref(), &AllStored)
            } else {
                source.folder_page_with_state("INBOX", None, 50, account.as_ref())
            };
            let (page, _) = page.await.unwrap();
            stored.apply(page.changes);
            assert_eq!(folders(&stored), [["Trash"]], "{capabilities:?} {cached}");
        }
    }
}

#[tokio::test]
async fn mail_that_loses_its_mark_is_in_the_inbox_again() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let (world, source, mut stored) = plain(capabilities, 1, false).await;
        mark_deleted(&world, true);
        source.refresh();
        stored.sync(&source, 500).await;
        assert_eq!(folders(&stored), [["Trash"]], "{capabilities:?}");
        world.imap.lock().set_flags("INBOX", 1, &["\\Seen"]);
        source.refresh();
        stored.sync(&source, 500).await;
        assert_eq!(folders(&stored), [["INBOX", "Trash"]], "{capabilities:?}");
    }
}

/// The message still exists, and nothing else shows it.
#[tokio::test]
async fn marked_mail_without_another_copy_stays() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let (world, source, mut stored) = plain(capabilities, 1, false).await;
        mark_deleted(&world, false);
        source.refresh();
        stored.sync(&source, 500).await;
        assert_eq!(folders(&stored), [["INBOX"]], "{capabilities:?}");
        // A new account finds it too.
        let mut fresh = Stored::default();
        fresh.sync(&source, 500).await;
        assert_eq!(folders(&fresh), [["INBOX"]], "{capabilities:?}");
    }
}

/// The person takes the message out of the Trash, and then the other app expunges.
#[tokio::test]
async fn restored_mail_survives_the_expunge_of_another_app() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let capabilities = [capabilities, &["MOVE", "UIDPLUS"]].concat();
        for own in ["INBOX/101:1", "Trash/104:1"] {
            let (world, source, _) = plain(&capabilities, 1, false).await;
            mark_deleted(&world, true);
            let restore = Action::Move {
                remote_id: own.into(),
                add: vec!["INBOX".into()],
                remove: vec!["Trash".into()],
            };
            source.apply(&restore).await.unwrap();
            let mut s = world.imap.lock();
            for uid in s.uids("INBOX") {
                if s.flags_of("INBOX", uid).iter().any(|f| f == "\\Deleted") {
                    s.expunge("INBOX", uid);
                }
            }
            assert_eq!(s.uids("INBOX").len(), 1, "{own} {capabilities:?}");
            assert_eq!(s.uids("Trash"), [0; 0], "{own} {capabilities:?}");
        }
    }
}

/// A copy that waits for its expunge does not keep the message.
#[tokio::test]
async fn a_marked_copy_is_no_place_that_mail_stays_in() {
    let (world, source, _) = plain(&["MOVE", "UIDPLUS"], 1, false).await;
    mark_deleted(&world, true);
    let remove = Action::Move {
        remote_id: "Trash/104:1".into(),
        add: Vec::new(),
        remove: vec!["Trash".into()],
    };
    let answer = source.apply(&remove).await;
    assert!(matches!(answer, Err(Error::Rejected(_))), "{answer:?}");
    assert_eq!(world.imap.lock().uids("Trash"), [1]);
}
