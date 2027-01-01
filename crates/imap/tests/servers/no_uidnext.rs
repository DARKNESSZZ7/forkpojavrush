//! A server like Mailo: no CONDSTORE, no UIDNEXT in the EXAMINE answer, and a limit on the
//! length of a command line. A sync must send only UIDs that can exist, and must not read the
//! mail outside the sync window.

use hyperbox_conformance::servers::message;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::{Change, MailSource, SyncCursor};
use hyperbox_imap::ImapSource;

use crate::connect::FakeClock;
use crate::imap::{PLAIN, World, new_messages, subject, sync_all};

/// Mailo's limit: it reads the bytes after this as a new command.
const MAILO_LINE: usize = 16384;

/// INBOX with an old message (UID 1) and two in the window of 14 days (UIDs 2 and 3).
async fn world() -> (World, ImapSource) {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        s.examine_omits_uidnext = true;
        s.max_line = Some(MAILO_LINE);
        for (n, date) in [(1, "01-Jan-2020"), (2, "17-Nov-2026"), (3, "18-Nov-2026")] {
            s.append(
                "INBOX",
                &message(&format!("{n}@example.com"), &format!("in{n}")),
                &format!("{date} 10:00:00 +0000"),
                &[],
            );
        }
    }
    let source = world.source().with_clock(FakeClock::new()).with_window(14);
    (world, source)
}

fn subjects(changes: &[Change]) -> Vec<String> {
    new_messages(changes).into_iter().map(subject).collect()
}

/// The commands that name the UID of a guess, or that list the whole mailbox.
fn blind(world: &World) -> Vec<String> {
    let log = world.imap.lock().log.clone();
    log.into_iter()
        .filter(|c| c.contains("429496729") || c.starts_with("UID FETCH 1:*"))
        .collect()
}

#[tokio::test]
async fn a_first_sync_sends_no_uid_that_cannot_exist() {
    let (world, source) = world().await;
    let (calls, _) = sync_all(&source, None, 10).await;
    assert_eq!(subjects(&calls.concat()), ["in3", "in2"]);
    assert_eq!(blind(&world), Vec::<String>::new());
}

#[tokio::test]
async fn new_mail_comes_without_the_mail_outside_the_window() {
    let (world, source) = world().await;
    let (_, cursor) = sync_all(&source, None, 10).await;
    {
        let mut s = world.imap.lock();
        s.log.clear();
        s.append(
            "INBOX",
            &message("4@example.com", "in4"),
            "19-Nov-2026 10:00:00 +0000",
            &[],
        );
    }
    let (calls, _) = sync_all(&source, Some(cursor), 10).await;
    assert_eq!(subjects(&calls.concat()), ["in4"]);
    assert_eq!(blind(&world), Vec::<String>::new());
}

/// STATUS counts the expunged message in UIDNEXT, and the highest UID does not. Two mailboxes,
/// because STATUS never checks the selected one.
#[tokio::test]
async fn unchanged_mailboxes_are_skipped_after_their_newest_message_is_gone() {
    let (world, source) = world().await;
    {
        let mut s = world.imap.lock();
        for n in [5, 6] {
            s.append(
                "Archive",
                &message(&format!("{n}@example.com"), "kept"),
                "18-Nov-2026 10:00:00 +0000",
                &[],
            );
        }
    }
    let (_, cursor) = sync_all(&source, None, 10).await;
    {
        let mut s = world.imap.lock();
        s.expunge("INBOX", 3);
        s.expunge("Archive", 2);
    }
    let (calls, cursor) = sync_all(&source, Some(cursor), 10).await;
    let changes = calls.concat();
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert!(changes.iter().all(|c| matches!(c, Change::Deleted { .. })));
    let (_, cursor) = sync_all(&source, Some(cursor), 10).await;
    world.imap.lock().log.clear();
    let (calls, _) = sync_all(&source, Some(cursor), 10).await;
    assert_eq!(calls.concat(), []);
    let mut listed = world.imap.lock().logged("UID FETCH");
    listed.retain(|c| c.ends_with("(UID FLAGS)"));
    assert_eq!(listed, Vec::<String>::new());
}

/// A cursor that an earlier version saved: UIDNEXT 0, and the first window complete or not
/// started.
#[tokio::test]
async fn a_cursor_saved_without_uidnext_recovers() {
    for below in [1, u32::MAX] {
        let (world, source) = world().await;
        let (_, cursor) = sync_all(&source, None, 10).await;
        let mut json: serde_json::Value = serde_json::from_str(&cursor.0).unwrap();
        for folder in json["folders"].as_array_mut().unwrap() {
            folder["uidnext"] = 0.into();
            folder["below"] = below.into();
        }
        {
            let mut s = world.imap.lock();
            s.log.clear();
            s.append(
                "INBOX",
                &message("4@example.com", "in4"),
                "19-Nov-2026 10:00:00 +0000",
                &[],
            );
        }
        let (calls, cursor) = sync_all(&source, Some(SyncCursor(json.to_string())), 10).await;
        assert_eq!(subjects(&calls.concat()), ["in4"], "below {below}");
        assert_eq!(blind(&world), Vec::<String>::new(), "below {below}");
        assert!(!cursor.0.contains(r#""uidnext":0"#), "{}", cursor.0);
    }
}

#[tokio::test]
async fn a_lost_connection_names_the_command_and_not_its_arguments() {
    let (world, source) = world().await;
    world.imap.lock().fail_next("EXAMINE", "* BYE gone");
    let error = source.sync(None, 10).await.unwrap_err();
    let Error::Offline(text) = &error else {
        panic!("{error:?}");
    };
    assert!(text.starts_with("EXAMINE: "), "{text}");
    assert!(!text.contains("INBOX"), "{text}");
}
