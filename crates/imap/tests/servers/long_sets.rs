//! Long lists of UIDs. A command line has a limit, so a sync sends a long list in more than one
//! command. The answers together must give each change once, in every way a mailbox can sync.

use hyperbox_conformance::servers::message;
use hyperbox_core::contract::source::{Change, SyncCursor};
use hyperbox_imap::ImapSource;

use crate::connect::FakeClock;
use crate::imap::{CONDSTORE, PLAIN, QRESYNC, World, new_messages, subject, sync_all};

/// The longest command line that RFC 7162 §4 lets a client send.
const LINE: usize = 8192;
const LAST: u32 = 8000;
/// UIDs in the first, a middle and the last command.
const GONE: [u32; 3] = [10, 4000, 7990];
const READ: [u32; 3] = [12, 4002, 7992];

/// INBOX after a first sync. Every second UID is gone, so the known messages do not join into
/// short ranges. The log holds only what comes after that sync.
async fn synced(capabilities: &[&str]) -> (World, ImapSource, SyncCursor) {
    let world = World::new(capabilities).await;
    {
        let mut s = world.imap.lock();
        s.max_line = Some(LINE);
        for n in 1..=LAST {
            s.append(
                "INBOX",
                &message(&format!("{n}@example.com"), "many"),
                "18-Nov-2026 10:00:00 +0000",
                &[],
            );
        }
        s.mailbox("INBOX").messages.retain(|m| m.uid % 2 == 0);
    }
    let source = world.source().with_clock(FakeClock::new()).with_window(14);
    let (calls, cursor) = sync_all(&source, None, 1000).await;
    assert_eq!(new_messages(&calls.concat()).len(), LAST as usize / 2);
    world.imap.lock().log.clear();
    (world, source, cursor)
}

/// One line for each change, sorted.
fn names(changes: &[Change]) -> Vec<String> {
    let mut names: Vec<String> = changes
        .iter()
        .map(|change| match change {
            Change::Deleted { remote_id } => format!("gone {remote_id}"),
            Change::Flags { remote_id, flags } => format!("seen={} {remote_id}", flags.seen),
            Change::Summary(m) => format!("new {}", subject(m)),
            other => format!("{other:?}"),
        })
        .collect();
    names.sort();
    names
}

/// Expunges, flag changes and a new message, and nothing else, come from the next sync. Returns
/// its commands.
async fn finds_each_change_once(capabilities: &[&str]) -> Vec<String> {
    let (world, source, cursor) = synced(capabilities).await;
    {
        let mut s = world.imap.lock();
        for uid in GONE {
            s.expunge("INBOX", uid);
        }
        for uid in READ {
            s.set_flags("INBOX", uid, &["\\Seen"]);
        }
        s.append(
            "INBOX",
            &message("new@example.com", "new"),
            "19-Nov-2026 10:00:00 +0000",
            &[],
        );
    }
    let (calls, cursor) = sync_all(&source, Some(cursor), 1000).await;
    let mut expected = vec!["new new".to_owned()];
    expected.extend(GONE.map(|uid| format!("gone INBOX/101:{uid}")));
    expected.extend(READ.map(|uid| format!("seen=true INBOX/101:{uid}")));
    expected.sort();
    assert_eq!(names(&calls.concat()), expected);

    let log = world.imap.lock().log.clone();
    let (calls, _) = sync_all(&source, Some(cursor), 1000).await;
    assert_eq!(names(&calls.concat()), Vec::<String>::new());
    log
}

/// How many of `commands` start with `prefix` and contain `text`.
fn count(commands: &[String], prefix: &str, text: &str) -> usize {
    commands
        .iter()
        .filter(|c| c.starts_with(prefix) && c.contains(text))
        .count()
}

#[tokio::test]
async fn a_full_diff_splits_the_list() {
    let log = finds_each_change_once(PLAIN).await;
    assert!(count(&log, "UID FETCH", "(UID FLAGS)") > 1, "{log:?}");
}

#[tokio::test]
async fn condstore_splits_the_flags_and_the_check_for_expunges() {
    let log = finds_each_change_once(CONDSTORE).await;
    assert!(count(&log, "UID FETCH", "(CHANGEDSINCE ") > 1, "{log:?}");
    assert!(count(&log, "UID SEARCH UID ", "") > 1, "{log:?}");
}

#[tokio::test]
async fn qresync_splits_the_list_and_needs_no_check_for_expunges() {
    let log = finds_each_change_once(QRESYNC).await;
    let sent = count(&log, "UID FETCH", "(CHANGEDSINCE ");
    assert!(sent > 1, "{log:?}");
    assert_eq!(count(&log, "UID FETCH", " VANISHED)"), sent);
    assert_eq!(count(&log, "UID SEARCH UID ", ""), 0, "{log:?}");
}

/// The first of the answers has a line that cannot be read, so its VANISHED may be lost. The
/// readable answers after it must not hide that.
#[tokio::test]
async fn one_unreadable_answer_of_many_checks_for_expunges() {
    let (world, source, cursor) = synced(QRESYNC).await;
    {
        let mut s = world.imap.lock();
        s.expunge("INBOX", GONE[0]);
        s.garbled_fetches = 1;
    }
    let (calls, _) = sync_all(&source, Some(cursor), 1000).await;
    let gone = format!("gone INBOX/101:{}", GONE[0]);
    assert_eq!(names(&calls.concat()), [gone]);
}
