//! A mailbox that the server lists and does not open: the other mailboxes sync, and its stored
//! mail stays.

use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::{Change, MailSource, SyncCursor};
use hyperbox_imap::ImapSource;

use super::connect::FakeClock;
use super::imap::{CONDSTORE, PLAIN, QRESYNC, World, subject, sync_all};
use hyperbox_conformance::imap::Gmail;
use hyperbox_conformance::servers::message;

pub(super) const DAY_1: &str = "01-Nov-2026 10:00:00 +0000";
pub(super) const DAY_2: &str = "02-Nov-2026 10:00:00 +0000";
pub(super) const REFUSED: &str = "NO [NOPERM] permission denied";

pub(super) fn mail(name: &str) -> String {
    message(&format!("{name}@example.com"), name)
}

/// The server of [`World::new`] with a mailbox "Shared", after the other ones.
pub(super) async fn world(capabilities: &[&str]) -> World {
    let world = World::new(capabilities).await;
    world.imap.lock().add_mailbox("Shared", &[], 105);
    world
}

/// One line for each change, sorted.
pub(super) fn lines(changes: &[Change]) -> Vec<String> {
    let mut lines: Vec<String> = changes
        .iter()
        .map(|change| match change {
            Change::Summary(m) => {
                let folders = m.folders.join("+");
                format!("new {} {} in {folders}", m.remote_id, subject(m))
            }
            Change::Flags { remote_id, flags } => format!("starred={} {remote_id}", flags.starred),
            Change::Folders { remote_id, folders } => {
                format!("moved {remote_id} to {}", folders.join("+"))
            }
            Change::Deleted { remote_id } => format!("gone {remote_id}"),
            Change::New(m) => format!("{m:?}"),
        })
        .collect();
    lines.sort();
    lines
}

/// One sync, page by page, to its end: the changes, the last cursor, and the mailboxes that the
/// last page says did not open.
pub(super) async fn sync(
    source: &ImapSource,
    since: Option<&SyncCursor>,
    limit: usize,
) -> (Vec<String>, SyncCursor, Vec<String>) {
    let mut cursor = since.cloned();
    let mut changes = Vec::new();
    for _ in 0..20 {
        let page = source.sync(cursor.as_ref(), limit).await.unwrap();
        changes.extend(page.changes);
        if !page.more {
            return (lines(&changes), page.cursor, page.unopened);
        }
        cursor = Some(page.cursor);
    }
    panic!("the sync does not end");
}

#[tokio::test]
async fn a_mailbox_that_does_not_open_does_not_stop_the_inbox() {
    let world = world(&["UIDPLUS", "CONDSTORE", "ENABLE"]).await;
    {
        let mut s = world.imap.lock();
        s.append("Shared", &mail("shared"), DAY_1, &[]);
        s.append("INBOX", &mail("one"), DAY_1, &[]);
    }
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 10).await;

    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("two"), DAY_2, &[]);
        s.fail_next("EXAMINE Shared", REFUSED);
    }
    let page = source.sync(Some(&cursor), 10).await.unwrap();
    assert_eq!(lines(&page.changes), ["new INBOX/101:2 two in INBOX"]);
    assert_eq!(page.unopened, ["Shared"]);
    assert!(!page.more);
}

/// The position in the mailbox stays, also over a restart: a new source has only the cursor.
#[tokio::test]
async fn a_mailbox_that_opens_again_gives_only_what_it_missed() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let world = world(capabilities).await;
        {
            let mut s = world.imap.lock();
            s.append("INBOX", &mail("one"), DAY_1, &[]);
            for name in ["same", "starred", "deleted"] {
                s.append("Shared", &mail(name), DAY_1, &[]);
            }
        }
        let (_, cursor) = sync_all(&world.source(), None, 10).await;

        world.imap.lock().refuse("Shared", REFUSED);
        let (changes, cursor, unopened) = sync(&world.source(), Some(&cursor), 10).await;
        assert_eq!(changes, [""; 0], "{capabilities:?}");
        assert_eq!(unopened, ["Shared"], "{capabilities:?}");
        {
            let mut s = world.imap.lock();
            s.append("INBOX", &mail("two"), DAY_2, &[]);
            s.append("Shared", &mail("late"), DAY_2, &[]);
            s.set_flags("Shared", 2, &["\\Flagged"]);
            s.expunge("Shared", 3);
        }
        let (changes, cursor, unopened) = sync(&world.source(), Some(&cursor), 10).await;
        assert_eq!(changes, ["new INBOX/101:2 two in INBOX"]);
        assert_eq!(unopened, ["Shared"], "{capabilities:?}");

        world.imap.lock().open_again("Shared");
        let (changes, cursor, unopened) = sync(&world.source(), Some(&cursor), 10).await;
        assert_eq!(
            changes,
            [
                "gone Shared/105:3",
                "new Shared/105:4 late in Shared",
                "starred=true Shared/105:2",
            ],
            "{capabilities:?}"
        );
        assert_eq!(unopened, [""; 0], "{capabilities:?}");
        let (calls, _) = sync_all(&world.source(), Some(cursor), 10).await;
        assert_eq!(calls.concat(), [], "{capabilities:?}");
    }
}

/// Broken on the server, or in use: Dovecot answers `[SERVERBUG]` for a damaged mailbox at
/// every try.
#[tokio::test]
async fn a_broken_or_busy_mailbox_does_not_stop_the_inbox() {
    for capabilities in [PLAIN, CONDSTORE] {
        for answer in [
            "NO [SERVERBUG] Internal error occurred",
            "NO [UNAVAILABLE] try again later",
            "NO [INUSE] the mailbox is in use",
            "BAD the mailbox cannot be read",
            "OK without a message count and a UIDVALIDITY",
        ] {
            let world = world(capabilities).await;
            {
                let mut s = world.imap.lock();
                s.append("INBOX", &mail("one"), DAY_1, &[]);
                s.append("Shared", &mail("shared"), DAY_1, &[]);
            }
            let source = world.source();
            let (_, cursor) = sync_all(&source, None, 10).await;
            {
                let mut s = world.imap.lock();
                s.append("INBOX", &mail("two"), DAY_2, &[]);
                s.refuse("Shared", answer);
            }
            let (changes, _, unopened) = sync(&source, Some(&cursor), 10).await;
            assert_eq!(
                changes,
                ["new INBOX/101:2 two in INBOX"],
                "{capabilities:?} {answer}"
            );
            assert_eq!(unopened, ["Shared"], "{capabilities:?} {answer}");
        }
    }
}

#[tokio::test]
async fn an_inbox_that_does_not_open_is_an_error_of_the_account() {
    for capabilities in [PLAIN, CONDSTORE] {
        let world = world(capabilities).await;
        {
            let mut s = world.imap.lock();
            s.append("INBOX", &mail("one"), DAY_1, &[]);
            s.append("Shared", &mail("shared"), DAY_1, &[]);
        }
        let source = world.source();
        let (_, cursor) = sync_all(&source, None, 10).await;

        world.imap.lock().refuse("INBOX", REFUSED);
        for since in [Some(&cursor), None] {
            let answer = source.sync(since, 10).await;
            assert!(matches!(answer, Err(Error::Server { .. })), "{answer:?}");
        }
        world.imap.lock().open_again("INBOX");
        let (calls, _) = sync_all(&source, Some(cursor), 10).await;
        assert_eq!(calls.concat(), []);
    }
}

/// These answers are about the account, also when they come for one mailbox.
#[tokio::test]
async fn a_lost_connection_and_a_limit_are_errors_of_the_account() {
    for capabilities in [PLAIN, CONDSTORE] {
        let world = world(capabilities).await;
        let (_, cursor) = sync_all(&world.source(), None, 10).await;
        let sync_after = async |answer| {
            for command in ["STATUS Shared", "EXAMINE Shared"] {
                world.imap.lock().fail_next(command, answer);
            }
            world.source().sync(Some(&cursor), 10).await
        };
        let lost = sync_after("* BYE the server is shutting down").await;
        assert!(matches!(lost, Err(Error::Offline(_))), "{lost:?}");
        let limited = sync_after("NO [THROTTLED] Request is throttled").await;
        assert!(
            matches!(
                limited,
                Err(Error::Server {
                    retry_after: Some(_),
                    ..
                })
            ),
            "{limited:?}"
        );
    }
}

/// With a sync window, one mailbox at a time is read to its end. One that does not open does
/// not hold up the ones behind it.
#[tokio::test]
async fn an_unfinished_mailbox_that_does_not_open_leaves_its_turn_to_the_next_one() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("one"), DAY_1, &[]);
        for n in 1..=3 {
            s.append("Archive", &mail(&format!("archive{n}")), DAY_2, &[]);
            s.append("Shared", &mail(&format!("shared{n}")), DAY_1, &[]);
        }
    }
    let source = || world.source().with_clock(FakeClock::new()).with_window(30);
    let first = source().sync(None, 1).await.unwrap();
    assert_eq!(
        lines(&first.changes),
        ["new Archive/102:3 archive3 in Archive"]
    );
    assert!(first.more);

    world.imap.lock().refuse("Archive", REFUSED);
    let (changes, cursor, unopened) = sync(&source(), Some(&first.cursor), 1).await;
    assert_eq!(
        changes,
        [
            "new INBOX/101:1 one in INBOX",
            "new Shared/105:1 shared1 in Shared",
            "new Shared/105:2 shared2 in Shared",
            "new Shared/105:3 shared3 in Shared",
        ]
    );
    assert_eq!(unopened, ["Archive"]);

    world.imap.lock().append("INBOX", &mail("two"), DAY_2, &[]);
    let (changes, cursor, unopened) = sync(&source(), Some(&cursor), 1).await;
    assert_eq!(changes, ["new INBOX/101:2 two in INBOX"]);
    assert_eq!(unopened, ["Archive"]);

    world.imap.lock().open_again("Archive");
    let (changes, _, unopened) = sync(&source(), Some(&cursor), 1).await;
    assert_eq!(
        changes,
        [
            "new Archive/102:1 archive1 in Archive",
            "new Archive/102:2 archive2 in Archive",
        ]
    );
    assert_eq!(unopened, [""; 0]);
}

/// A page in the middle of a window reads one mailbox only. A message of that page can have a
/// copy in the mailbox that did not open at the start.
#[tokio::test]
async fn each_page_of_a_window_names_the_mailbox_that_never_opened() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        for n in 1..=3 {
            s.append("INBOX", &mail(&format!("inbox{n}")), DAY_1, &[]);
        }
        s.append("Shared", &mail("shared"), DAY_1, &[]);
        s.refuse("Shared", REFUSED);
    }
    let source = world.source().with_clock(FakeClock::new()).with_window(30);
    let mut cursor: Option<SyncCursor> = None;
    let mut subjects = Vec::new();
    loop {
        let page = source.sync(cursor.as_ref(), 1).await.unwrap();
        assert_eq!(page.unopened, ["Shared"], "after {subjects:?}");
        subjects.extend(lines(&page.changes));
        if !page.more {
            break;
        }
        cursor = Some(page.cursor);
    }
    assert_eq!(
        subjects,
        [
            "new INBOX/101:3 inbox3 in INBOX",
            "new INBOX/101:2 inbox2 in INBOX",
            "new INBOX/101:1 inbox1 in INBOX",
        ]
    );
}

/// The scan opens the mailbox, and the fetch of the headers does not.
#[tokio::test]
async fn a_mailbox_that_closes_before_the_fetch_keeps_its_new_mail_for_the_next_sync() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let world = world(capabilities).await;
        let source = world.source();
        let (_, cursor) = sync_all(&source, None, 10).await;
        {
            let mut s = world.imap.lock();
            s.append("INBOX", &mail("one"), DAY_1, &[]);
            s.append("Shared", &mail("shared"), DAY_1, &[]);
            s.fail_after("EXAMINE Shared", 1, REFUSED);
        }
        let (changes, cursor, unopened) = sync(&source, Some(&cursor), 10).await;
        assert_eq!(changes, ["new INBOX/101:1 one in INBOX"]);
        assert_eq!(unopened, ["Shared"], "{capabilities:?}");
        let (changes, _, unopened) = sync(&source, Some(&cursor), 10).await;
        assert_eq!(changes, ["new Shared/105:1 shared in Shared"]);
        assert_eq!(unopened, [""; 0], "{capabilities:?}");
    }
}

#[tokio::test]
async fn a_mailbox_that_never_opened_is_named_and_read_when_it_opens() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("one"), DAY_1, &[]);
        s.append("Shared", &mail("shared"), DAY_1, &[]);
        s.refuse("Shared", REFUSED);
    }
    let source = world.source();
    let (changes, cursor, unopened) = sync(&source, None, 10).await;
    assert_eq!(changes, ["new INBOX/101:1 one in INBOX"]);
    assert_eq!(unopened, ["Shared"]);

    world.imap.lock().open_again("Shared");
    let (changes, _, unopened) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(changes, ["new Shared/105:1 shared in Shared"]);
    assert_eq!(unopened, [""; 0]);
}

/// The copy that names the Message is gone, and the copy that is left does not open: the store
/// keeps the Message by the name that it has.
#[tokio::test]
async fn a_message_left_only_in_a_closed_mailbox_stays() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("both"), DAY_1, &[]);
        s.copy("INBOX", 1, "Shared");
    }
    let (changes, cursor, _) = sync(&world.source(), None, 10).await;
    assert_eq!(changes, ["new INBOX/101:1 both in INBOX+Shared"]);

    {
        let mut s = world.imap.lock();
        s.refuse("Shared", REFUSED);
        s.expunge("INBOX", 1);
        s.append("INBOX", &mail("two"), DAY_2, &[]);
    }
    let (changes, cursor, unopened) = sync(&world.source(), Some(&cursor), 10).await;
    assert_eq!(
        changes,
        [
            "moved INBOX/101:1 to Shared",
            "new INBOX/101:2 two in INBOX"
        ]
    );
    assert_eq!(unopened, ["Shared"]);
    let (changes, cursor, _) = sync(&world.source(), Some(&cursor), 10).await;
    assert_eq!(changes, [""; 0]);

    {
        let mut s = world.imap.lock();
        s.open_again("Shared");
        s.set_flags("Shared", 1, &["\\Flagged"]);
    }
    let (changes, cursor, unopened) = sync(&world.source(), Some(&cursor), 10).await;
    assert_eq!(
        changes,
        ["gone INBOX/101:1", "new Shared/105:1 both in Shared"]
    );
    assert_eq!(unopened, [""; 0]);
    world.imap.lock().expunge("Shared", 1);
    let (changes, _, _) = sync(&world.source(), Some(&cursor), 10).await;
    assert_eq!(changes, ["gone Shared/105:1"]);
}

/// The message is also gone from the closed mailbox when that opens again.
#[tokio::test]
async fn a_message_gone_from_a_closed_mailbox_is_gone_when_it_opens() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        let world = world(capabilities).await;
        {
            let mut s = world.imap.lock();
            s.append("INBOX", &mail("both"), DAY_1, &[]);
            s.copy("INBOX", 1, "Shared");
        }
        let source = world.source();
        let (_, cursor) = sync_all(&source, None, 10).await;
        {
            let mut s = world.imap.lock();
            s.refuse("Shared", REFUSED);
            s.expunge("INBOX", 1);
            s.expunge("Shared", 1);
        }
        let (changes, cursor, _) = sync(&source, Some(&cursor), 10).await;
        assert_eq!(changes, ["moved INBOX/101:1 to Shared"], "{capabilities:?}");
        world.imap.lock().open_again("Shared");
        let (changes, _, _) = sync(&source, Some(&cursor), 10).await;
        assert_eq!(changes, ["gone INBOX/101:1"], "{capabilities:?}");
    }
}

/// Of the copies that are left, one in an open mailbox names the Message: its body loads.
#[tokio::test]
async fn a_copy_in_an_open_mailbox_takes_over_before_one_in_a_closed_mailbox() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("all"), DAY_1, &[]);
        s.copy("INBOX", 1, "Archive");
        s.copy("INBOX", 1, "Shared");
    }
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 10).await;
    {
        let mut s = world.imap.lock();
        s.refuse("Archive", REFUSED);
        s.expunge("INBOX", 1);
    }
    let (changes, cursor, unopened) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(
        changes,
        ["gone INBOX/101:1", "new Shared/105:1 all in Shared+Archive"]
    );
    assert_eq!(unopened, ["Archive"]);

    world.imap.lock().open_again("Archive");
    let (changes, cursor, _) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(changes, [""; 0]);
    world.imap.lock().expunge("Shared", 1);
    let (changes, _, _) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(
        changes,
        ["gone Shared/105:1", "new Archive/102:1 all in Archive"]
    );
}

/// The same move while the mailbox with the third copy is closed: the archived copy takes over.
#[tokio::test]
async fn archived_mail_with_a_copy_in_a_closed_mailbox_stays_in_both_folders() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("both"), DAY_1, &[]);
        s.copy("INBOX", 1, "Shared");
    }
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 10).await;
    {
        let mut s = world.imap.lock();
        s.refuse("Shared", REFUSED);
        s.copy("INBOX", 1, "Archive");
        s.expunge("INBOX", 1);
    }
    let (changes, cursor, _) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(
        changes,
        [
            "gone INBOX/101:1",
            "new Archive/102:1 both in Archive+Shared"
        ]
    );
    world.imap.lock().open_again("Shared");
    let (changes, _, _) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(changes, [""; 0]);
}

#[tokio::test]
async fn a_new_copy_of_mail_in_a_closed_mailbox_is_one_message_in_both_folders() {
    let world = world(CONDSTORE).await;
    world
        .imap
        .lock()
        .append("Shared", &mail("shared"), DAY_1, &[]);
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 10).await;
    {
        let mut s = world.imap.lock();
        s.refuse("Shared", REFUSED);
        s.append("INBOX", &mail("shared"), DAY_2, &[]);
    }
    let (changes, cursor, _) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(
        changes,
        [
            "gone Shared/105:1",
            "new INBOX/101:1 shared in INBOX+Shared"
        ]
    );
    world.imap.lock().open_again("Shared");
    let (changes, _, _) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(changes, [""; 0]);
}

/// The person opens the Inbox, and one of its messages is left only in a closed mailbox.
#[tokio::test]
async fn a_page_of_the_inbox_opens_while_a_copy_is_in_a_closed_mailbox() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("both"), DAY_1, &[]);
        s.copy("INBOX", 1, "Shared");
    }
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 10).await;
    {
        let mut s = world.imap.lock();
        s.refuse("Shared", REFUSED);
        s.expunge("INBOX", 1);
        s.append("INBOX", &mail("two"), DAY_2, &[]);
    }
    let (page, state) = source
        .folder_page_with_state("INBOX", None, 10, Some(&cursor))
        .await
        .unwrap();
    assert_eq!(
        lines(&page.changes),
        [
            "moved INBOX/101:1 to Shared",
            "new INBOX/101:2 two in INBOX"
        ]
    );
    world.imap.lock().open_again("Shared");
    let (changes, _, _) = sync(&source, state.as_ref(), 10).await;
    assert_eq!(
        changes,
        ["gone INBOX/101:1", "new Shared/105:1 both in Shared"]
    );
}

/// After a restart the source knows only its cursor. A page of another mailbox still names the
/// mailbox that never opened, because nobody knows which messages have a copy there.
#[tokio::test]
async fn a_page_of_the_inbox_names_the_mailbox_that_never_opened() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("both"), DAY_1, &[]);
        s.copy("INBOX", 1, "Shared");
        s.refuse("Shared", REFUSED);
    }
    let (_, cursor, _) = sync(&world.source(), None, 10).await;

    let source = world.source();
    let (page, state) = source
        .folder_page_with_state("INBOX", None, 10, Some(&cursor))
        .await
        .unwrap();
    assert_eq!(lines(&page.changes), ["new INBOX/101:1 both in INBOX"]);
    assert_eq!(page.unopened, ["Shared"]);

    world.imap.lock().open_again("Shared");
    let (page, _) = source
        .folder_page_with_state("Shared", None, 10, state.as_ref())
        .await
        .unwrap();
    assert_eq!(lines(&page.changes), ["moved INBOX/101:1 to INBOX+Shared"]);
    assert!(page.unopened.is_empty(), "{:?}", page.unopened);
}

#[tokio::test]
async fn an_action_in_a_closed_mailbox_is_checked_when_it_opens() {
    let world = world(PLAIN).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("one"), DAY_1, &[]);
        s.append("Shared", &mail("shared"), DAY_1, &["\\Flagged"]);
    }
    let source = world.source();
    let ids = ["Shared/105:1".to_owned(), "INBOX/101:1".to_owned()];
    for answer in [REFUSED, "NO [INUSE] the mailbox is in use"] {
        world.imap.lock().refuse("Shared", answer);
        let changes = source.recheck_actions(&ids).await.unwrap();
        // Nothing about the message of "Shared", and nothing about a copy there.
        let inbox = ["moved INBOX/101:1 to INBOX", "starred=false INBOX/101:1"];
        assert_eq!(lines(&changes), inbox, "{answer}");
        world.imap.lock().open_again("Shared");
    }
    let changes = source.recheck_actions(&ids).await.unwrap();
    assert_eq!(
        lines(&changes),
        [
            "moved INBOX/101:1 to INBOX",
            "moved Shared/105:1 to Shared",
            "starred=false INBOX/101:1",
            "starred=true Shared/105:1",
        ]
    );
}

/// Gmail over IMAP: "Shared" is a label, and "All Mail" has each message that is not in Spam
/// or Trash.
async fn gmail() -> World {
    let world = world(&["X-GM-EXT-1"]).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("All Mail", &["\\All"], 106);
        s.add_mailbox("Spam", &["\\Junk"], 107);
    }
    world
}

/// A message in "All Mail" and under each of `labels`: its UID in each of them.
fn label(world: &World, id: u64, name: &str, labels: &[&str]) -> Vec<u32> {
    let mut s = world.imap.lock();
    let uid = s.append("All Mail", &mail(name), DAY_1, &[]);
    s.message("All Mail", uid).gmail = Some(Gmail {
        id,
        thread: id,
        labels: labels
            .iter()
            .map(|l| l.replace("INBOX", "\\Inbox"))
            .collect(),
    });
    let copies = labels.iter().map(|folder| s.copy("All Mail", uid, folder));
    std::iter::once(uid)
        .chain(copies.collect::<Vec<_>>())
        .collect()
}

/// Removes the label of the Inbox: the message is archived.
fn archive(world: &World, in_all: u32, in_inbox: u32) {
    let mut s = world.imap.lock();
    s.expunge("INBOX", in_inbox);
    let message = s.message("All Mail", in_all);
    message.gmail.as_mut().unwrap().labels.remove("\\Inbox");
}

#[tokio::test]
async fn a_gmail_label_that_does_not_open_does_not_stop_the_inbox() {
    let world = gmail().await;
    let deleted = label(&world, 1, "deleted", &["INBOX"]);
    let archived = label(&world, 2, "archived", &["INBOX", "Shared"]);
    let source = world.source().with_gmail_extensions();
    let (_, cursor, _) = sync(&source, None, 10).await;

    archive(&world, archived[0], archived[1]);
    label(&world, 3, "new", &["INBOX"]);
    {
        let mut s = world.imap.lock();
        s.refuse("Shared", REFUSED);
        s.expunge("All Mail", deleted[0]);
        s.expunge("INBOX", deleted[1]);
    }
    let (changes, _, unopened) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(
        changes,
        [
            "gone gm:1",
            "moved gm:2 to Shared+All Mail",
            "new gm:3 new in INBOX+All Mail",
            "starred=false gm:2",
        ]
    );
    assert_eq!(unopened, ["Shared"]);
}

#[tokio::test]
async fn a_message_left_only_in_a_closed_all_mail_stays() {
    let world = gmail().await;
    let archived = label(&world, 1, "archived", &["INBOX"]);
    let labelled = label(&world, 2, "labelled", &["INBOX", "Shared"]);
    let source = world.source().with_gmail_extensions();
    let (_, cursor, _) = sync(&source, None, 10).await;

    archive(&world, archived[0], archived[1]);
    archive(&world, labelled[0], labelled[1]);
    world.imap.lock().message("Shared", labelled[2]).gmail = Some(Gmail {
        id: 2,
        thread: 2,
        labels: ["Shared".into()].into_iter().collect(),
    });
    world.imap.lock().refuse("All Mail", REFUSED);
    let (changes, cursor, unopened) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(
        changes,
        [
            "moved gm:1 to All Mail",
            "moved gm:2 to Shared+All Mail",
            "starred=false gm:2",
        ]
    );
    assert_eq!(unopened, ["All Mail"]);

    // Deleted for good while "All Mail" was closed.
    {
        let mut s = world.imap.lock();
        s.expunge("All Mail", archived[0]);
        s.open_again("All Mail");
    }
    let (changes, _, unopened) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(changes, ["gone gm:1"]);
    assert!(unopened.is_empty());
}

#[tokio::test]
async fn a_gmail_action_is_checked_while_a_label_does_not_open() {
    let world = gmail().await;
    let deleted = label(&world, 1, "deleted", &["INBOX"]);
    let source = world.source().with_gmail_extensions();
    {
        let mut s = world.imap.lock();
        s.refuse("Shared", REFUSED);
        s.expunge("All Mail", deleted[0]);
        s.expunge("INBOX", deleted[1]);
    }
    let ids = ["gm:1".to_owned()];
    let changes = source.recheck_actions(&ids).await.unwrap();
    assert_eq!(lines(&changes), ["gone gm:1"]);

    // It can be in "All Mail": the next sync asks again.
    world.imap.lock().refuse("All Mail", REFUSED);
    let changes = source.recheck_actions(&ids).await.unwrap();
    assert!(changes.is_empty(), "{changes:?}");
}
