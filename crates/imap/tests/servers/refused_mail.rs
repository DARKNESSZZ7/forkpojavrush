//! A mailbox that opens and then refuses its mail: the other mailboxes sync, its stored mail
//! stays, and a message with a copy in an open mailbox still shows its text.

use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::{Change, Changes, MailSource, SyncCursor};

use super::connect::FakeClock;
use super::imap::{CONDSTORE, PLAIN, QRESYNC, World, sync_all};
use super::unopened::{DAY_1, DAY_2, REFUSED, lines, mail, sync, world};

const BROKEN: &str = "NO [SERVERBUG] Internal error occurred";
const FLAGS: &str = "(UID FLAGS)";
const SEARCH: &str = "UID SEARCH";
const DATES: &str = "INTERNALDATE RFC822.SIZE)";
const HEADERS: &str = "BODY.PEEK[HEADER]";
const NONE: [&str; 0] = [];

/// "Shared" with three messages and a new one in the Inbox, after one complete sync. Then, in
/// "Shared", one message is new, one gets a star and one is deleted.
async fn changed(capabilities: &[&str]) -> (World, SyncCursor) {
    let world = world(capabilities).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("one"), DAY_1, &[]);
        for name in ["same", "starred", "deleted"] {
            s.append("Shared", &mail(name), DAY_1, &[]);
        }
    }
    let (_, cursor) = sync_all(&world.source(), None, 10).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("two"), DAY_2, &[]);
        s.append("Shared", &mail("late"), DAY_2, &[]);
        s.set_flags("Shared", 2, &["\\Flagged"]);
        s.expunge("Shared", 3);
    }
    (world, cursor)
}

fn arrived(page: &Changes) -> Vec<&str> {
    (page.changes.iter())
        .filter_map(|change| match change {
            Change::Summary(m) if m.arrived => Some(m.remote_id.as_str()),
            _ => None,
        })
        .collect()
}

/// Each command of the scan, on each kind of server: nothing of the scan counts.
#[tokio::test]
async fn a_refused_scan_does_not_stop_the_inbox() {
    for (capabilities, commands) in [
        (PLAIN, vec![FLAGS, DATES, ""]),
        (CONDSTORE, vec![SEARCH, DATES, ""]),
        (QRESYNC, vec![DATES, ""]),
    ] {
        for command in commands {
            for answer in [REFUSED, BROKEN] {
                let case = format!("{capabilities:?} {command:?} {answer}");
                let (world, cursor) = changed(capabilities).await;
                world.imap.lock().refuse_mail("Shared", command, answer);
                let page = world.source().sync(Some(&cursor), 10).await;
                let page = page.unwrap_or_else(|e| panic!("{case}: {e}"));
                assert_eq!(lines(&page.changes), ["new INBOX/101:2 two in INBOX"]);
                assert_eq!(page.unopened, ["Shared"], "{case}");
                assert!(!page.more, "{case}");
                let (again, cursor, unopened) = sync(&world.source(), Some(&page.cursor), 10).await;
                assert_eq!(again, NONE, "{case}");
                assert_eq!(unopened, ["Shared"], "{case}");

                world.imap.lock().give_mail("Shared");
                let page = world.source().sync(Some(&cursor), 10).await.unwrap();
                assert_eq!(
                    lines(&page.changes),
                    [
                        "gone Shared/105:3",
                        "new Shared/105:4 late in Shared",
                        "starred=true Shared/105:2",
                    ],
                    "{case}"
                );
                assert_eq!(arrived(&page), ["Shared/105:4"], "{case}");
                assert_eq!(page.unopened, NONE, "{case}");
                let (calls, _) = sync_all(&world.source(), Some(page.cursor), 10).await;
                assert_eq!(calls.concat(), [], "{case}");
            }
        }
    }
}

/// The scan is complete, and the headers of the new mail are refused: only that mail waits.
#[tokio::test]
async fn refused_headers_do_not_stop_the_inbox() {
    for capabilities in [PLAIN, CONDSTORE, QRESYNC] {
        for answer in [REFUSED, BROKEN, "BAD internal error"] {
            let case = format!("{capabilities:?} {answer}");
            let (world, cursor) = changed(capabilities).await;
            world.imap.lock().refuse_mail("Shared", HEADERS, answer);
            let page = world.source().sync(Some(&cursor), 10).await;
            let page = page.unwrap_or_else(|e| panic!("{case}: {e}"));
            assert_eq!(
                lines(&page.changes),
                [
                    "gone Shared/105:3",
                    "new INBOX/101:2 two in INBOX",
                    "starred=true Shared/105:2",
                ],
                "{case}"
            );
            assert_eq!(arrived(&page), ["INBOX/101:2"], "{case}");
            assert_eq!(page.unopened, ["Shared"], "{case}");
            assert!(!page.more, "{case}");

            world.imap.lock().give_mail("Shared");
            let page = world.source().sync(Some(&page.cursor), 10).await.unwrap();
            assert_eq!(lines(&page.changes), ["new Shared/105:4 late in Shared"]);
            assert_eq!(arrived(&page), ["Shared/105:4"], "{case}");
            let (calls, _) = sync_all(&world.source(), Some(page.cursor), 10).await;
            assert_eq!(calls.concat(), [], "{case}");
        }
    }
}

/// The new mail of the refused mailbox is the newest, and more than a page holds.
#[tokio::test]
async fn refused_headers_leave_the_page_to_the_other_mailboxes() {
    let world = world(CONDSTORE).await;
    let (_, cursor) = sync_all(&world.source(), None, 2).await;
    {
        let mut s = world.imap.lock();
        for n in 1..=3 {
            s.append("INBOX", &mail(&format!("inbox{n}")), DAY_1, &[]);
            s.append("Shared", &mail(&format!("shared{n}")), DAY_2, &[]);
        }
        s.refuse_mail("Shared", HEADERS, REFUSED);
    }
    let (changes, cursor, unopened) = sync(&world.source(), Some(&cursor), 2).await;
    assert_eq!(
        changes,
        [
            "new INBOX/101:1 inbox1 in INBOX",
            "new INBOX/101:2 inbox2 in INBOX",
            "new INBOX/101:3 inbox3 in INBOX",
        ]
    );
    assert_eq!(unopened, ["Shared"]);
    world.imap.lock().give_mail("Shared");
    let (changes, _, _) = sync(&world.source(), Some(&cursor), 2).await;
    assert_eq!(changes.len(), 3, "{changes:?}");
}

/// A mailbox seen for the first time is still one that never opened, and its old mail is no
/// arrival when the server gives it.
#[tokio::test]
async fn a_new_mailbox_that_refuses_its_mail_is_read_later() {
    for (capabilities, window) in [(PLAIN, None), (QRESYNC, None), (CONDSTORE, Some(30))] {
        for command in ["", DATES, HEADERS] {
            let case = format!("{capabilities:?} {window:?} {command:?}");
            let world = world(capabilities).await;
            {
                let mut s = world.imap.lock();
                s.append("INBOX", &mail("one"), DAY_1, &[]);
                s.append("Shared", &mail("shared"), DAY_1, &[]);
                s.refuse_mail("Shared", command, REFUSED);
            }
            let source = || {
                let source = world.source().with_clock(FakeClock::new());
                match window {
                    Some(days) => source.with_window(days),
                    None => source,
                }
            };
            let (changes, cursor, unopened) = sync(&source(), None, 10).await;
            assert_eq!(changes, ["new INBOX/101:1 one in INBOX"], "{case}");
            assert_eq!(unopened, ["Shared"], "{case}");
            let (page, _) = source()
                .folder_page_with_state("INBOX", None, 10, Some(&cursor))
                .await
                .unwrap();
            let never: &[&str] = if command == HEADERS { &[] } else { &["Shared"] };
            assert_eq!(page.unopened, never, "{case}");

            world.imap.lock().give_mail("Shared");
            let page = source().sync(Some(&cursor), 10).await.unwrap();
            assert_eq!(lines(&page.changes), ["new Shared/105:1 shared in Shared"]);
            assert_eq!(arrived(&page), NONE, "{case}");
        }
    }
}

/// With a sync window, a new UIDVALIDITY replaces the mailbox. Its mail goes only when the
/// server gives the mail of the new one.
#[tokio::test]
async fn a_replaced_mailbox_that_refuses_its_mail_keeps_the_stored_mail() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("one"), DAY_1, &[]);
        s.append("Shared", &mail("shared"), DAY_1, &[]);
    }
    let source = || world.source().with_clock(FakeClock::new()).with_window(30);
    let (_, cursor, _) = sync(&source(), None, 10).await;
    {
        let mut s = world.imap.lock();
        s.mailbox("Shared").uidvalidity = 205;
        s.append("INBOX", &mail("two"), DAY_2, &[]);
        s.refuse_mail("Shared", "", REFUSED);
    }
    let (changes, cursor, unopened) = sync(&source(), Some(&cursor), 10).await;
    assert_eq!(changes, ["new INBOX/101:2 two in INBOX"]);
    assert_eq!(unopened, ["Shared"]);
    assert_eq!(cursor.0.matches("Shared").count(), 1, "{}", cursor.0);

    world.imap.lock().give_mail("Shared");
    let (changes, _, unopened) = sync(&source(), Some(&cursor), 10).await;
    assert_eq!(
        changes,
        ["gone Shared/105:1", "new Shared/205:1 shared in Shared"]
    );
    assert_eq!(unopened, NONE);
}

/// One page reads one unfinished mailbox. The one that refuses its mail leaves its turn.
#[tokio::test]
async fn an_unfinished_mailbox_that_refuses_its_mail_leaves_its_turn_to_the_next_one() {
    for command in ["", SEARCH, DATES, HEADERS] {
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
        assert!(first.more);

        world.imap.lock().refuse_mail("Archive", command, REFUSED);
        let (changes, cursor, unopened) = sync(&source(), Some(&first.cursor), 1).await;
        assert_eq!(
            changes,
            [
                "new INBOX/101:1 one in INBOX",
                "new Shared/105:1 shared1 in Shared",
                "new Shared/105:2 shared2 in Shared",
                "new Shared/105:3 shared3 in Shared",
            ],
            "{command:?}"
        );
        assert_eq!(unopened, ["Archive"], "{command:?}");

        world.imap.lock().give_mail("Archive");
        let (changes, _, unopened) = sync(&source(), Some(&cursor), 1).await;
        assert_eq!(
            changes,
            [
                "new Archive/102:1 archive1 in Archive",
                "new Archive/102:2 archive2 in Archive",
            ],
            "{command:?}"
        );
        assert_eq!(unopened, NONE, "{command:?}");
    }
}

/// The copy that takes over the message of a gone one is in a mailbox that refuses its headers.
#[tokio::test]
async fn a_message_left_only_in_a_mailbox_that_refuses_its_mail_stays() {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("both"), DAY_1, &[]);
        s.copy("INBOX", 1, "Shared");
    }
    let (_, cursor) = sync_all(&world.source(), None, 10).await;
    {
        let mut s = world.imap.lock();
        s.expunge("INBOX", 1);
        s.refuse_mail("Shared", HEADERS, REFUSED);
    }
    let (changes, cursor, _) = sync(&world.source(), Some(&cursor), 10).await;
    assert_eq!(changes, ["moved INBOX/101:1 to Shared"]);
    world.imap.lock().give_mail("Shared");
    let (changes, _, _) = sync(&world.source(), Some(&cursor), 10).await;
    assert_eq!(
        changes,
        ["gone INBOX/101:1", "new Shared/105:1 both in Shared"]
    );
}

/// The check of a known copy, when a page of the Inbox has a message with the same Message-ID.
#[tokio::test]
async fn a_refused_check_of_a_copy_does_not_stop_a_page_of_the_inbox() {
    let world = world(CONDSTORE).await;
    world
        .imap
        .lock()
        .append("Shared", &mail("both"), DAY_1, &[]);
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 10).await;
    {
        let mut s = world.imap.lock();
        s.copy("Shared", 1, "INBOX");
        s.refuse_mail("Shared", SEARCH, REFUSED);
    }
    let (page, state) = source
        .folder_page_with_state("INBOX", None, 10, Some(&cursor))
        .await
        .unwrap();
    // The copy in "Shared" still counts: one message in both folders.
    assert_eq!(
        lines(&page.changes),
        ["gone Shared/105:1", "new INBOX/101:1 both in INBOX+Shared"]
    );
    world.imap.lock().give_mail("Shared");
    let (changes, _, _) = sync(&source, state.as_ref(), 10).await;
    assert_eq!(changes, NONE);
}

/// An older cursor has no Message-IDs, and the mailbox refuses to give them.
#[tokio::test]
async fn a_refused_backfill_of_message_ids_does_not_stop_the_sync() {
    for answer in [REFUSED, BROKEN] {
        let world = world(CONDSTORE).await;
        {
            let mut s = world.imap.lock();
            s.append("INBOX", &mail("one"), DAY_1, &[]);
            s.append("Shared", &mail("shared"), DAY_1, &[]);
        }
        let (_, cursor) = sync_all(&world.source(), None, 10).await;
        let mut json: serde_json::Value = serde_json::from_str(&cursor.0).unwrap();
        for folder in json["folders"].as_array_mut().unwrap() {
            let folder = folder.as_object_mut().unwrap();
            folder.remove("message_ids");
            folder.remove("ids_indexed");
        }
        {
            let mut s = world.imap.lock();
            s.append("INBOX", &mail("two"), DAY_2, &[]);
            s.refuse_mail("Shared", "BODY.PEEK[HEADER.FIELDS", answer);
        }
        let old = SyncCursor(json.to_string());
        let (changes, _, _) = sync(&world.source(), Some(&old), 10).await;
        assert_eq!(changes, ["new INBOX/101:2 two in INBOX"], "{answer}");
        let asked = world
            .imap
            .lock()
            .logged("UID FETCH 1 (UID BODY.PEEK[HEADER.FIELDS");
        assert!(!asked.is_empty());
    }
}

/// The Inbox, a limit of the account, a lost connection and a session that failed.
#[tokio::test]
async fn an_error_of_the_account_still_ends_the_sync() {
    for command in [SEARCH, DATES, HEADERS] {
        let (world, cursor) = changed(CONDSTORE).await;
        world.imap.lock().refuse_mail("INBOX", command, REFUSED);
        let result = world.source().sync(Some(&cursor), 10).await;
        let ended = matches!(
            result,
            Err(Error::Server {
                retry_after: None,
                ..
            })
        );
        assert!(ended, "{command}: {result:?}");

        for (answer, retry) in [
            ("NO [THROTTLED] slow down", true),
            ("* BYE the server stops", false),
        ] {
            let (world, cursor) = changed(CONDSTORE).await;
            world.imap.lock().refuse_mail("Shared", command, answer);
            let result = world.source().sync(Some(&cursor), 10).await;
            let ended = match &result {
                Err(Error::Server { retry_after, .. }) => retry && retry_after.is_some(),
                Err(Error::Offline(_)) => !retry,
                _ => false,
            };
            assert!(ended, "{command} {answer}: {result:?}");
        }
    }
    let (world, cursor) = changed(CONDSTORE).await;
    let failed = "BAD User is authenticated but not connected.";
    world.imap.lock().refuse_mail("Shared", "", failed);
    let result = world.source().sync(Some(&cursor), 10).await;
    assert!(matches!(result, Err(Error::Server { .. })), "{result:?}");
}

/// The mailbox opens, so the engine takes an answer without it as "no copy there".
#[tokio::test]
async fn a_checked_action_says_nothing_about_a_mailbox_that_refuses_its_mail() {
    let world = world(PLAIN).await;
    {
        let mut s = world.imap.lock();
        s.append("INBOX", &mail("one"), DAY_1, &[]);
        s.append("Shared", &mail("shared"), DAY_1, &[]);
        s.refuse_mail("Shared", "", REFUSED);
    }
    let ids = ["Shared/105:1".to_owned(), "INBOX/101:1".to_owned()];
    let changes = world.source().recheck_actions(&ids).await.unwrap();
    assert_eq!(lines(&changes), ["starred=false INBOX/101:1"]);
}

/// "Archive" names the message, "Shared" and the Inbox can have copies of it.
async fn with_file(copies: &[&str]) -> World {
    let world = world(CONDSTORE).await;
    {
        let mut s = world.imap.lock();
        s.append("Archive", &mail("file"), DAY_1, &[]);
        let m = s.message("Archive", 1);
        let part = r#"("APPLICATION" "PDF" ("NAME" "a.pdf") NIL NIL "BASE64" 10)"#;
        m.structure = Some(format!("({part}{part} \"MIXED\")"));
        m.parts = vec![("2".into(), b"aGVsbG8=".to_vec())];
        for path in copies {
            s.copy("Archive", 1, path);
        }
    }
    world
}

/// The mailbox of the main copy closes, or opens and refuses its mail.
fn close(world: &World, opens: bool, answer: &str) {
    let mut s = world.imap.lock();
    if opens {
        s.append("Archive", &mail("new"), DAY_2, &[]);
        s.refuse_mail("Archive", "", answer);
    } else {
        s.refuse("Archive", answer);
    }
}

const MAIN: &str = "Archive/102:1";

#[tokio::test]
async fn a_text_and_a_file_come_from_the_copy_in_an_open_mailbox() {
    for (opens, answer) in [
        (false, REFUSED),
        (false, BROKEN),
        (true, REFUSED),
        (true, BROKEN),
    ] {
        let world = with_file(&["Shared"]).await;
        let source = world.source();
        let (calls, cursor) = sync_all(&source, None, 10).await;
        assert_eq!(
            lines(&calls.concat()),
            ["new Archive/102:1 file in Archive+Shared"]
        );
        close(&world, opens, answer);
        sync(&source, Some(&cursor), 10).await;

        let text = mail("file").replace('\n', "\r\n").into_bytes();
        let case = format!("{opens} {answer}");
        assert_eq!(source.body(MAIN).await.unwrap(), text, "{case}");
        assert_eq!(source.prefetch_body(MAIN).await.unwrap(), text, "{case}");
        let ahead = source.try_prefetch_body(MAIN).await.unwrap();
        assert_eq!(ahead, Some(text.clone()), "{case}");
        assert_eq!(source.attachment(MAIN, "2").await.unwrap(), b"hello");

        // The main copy again, as soon as the server gives it.
        {
            let mut s = world.imap.lock();
            s.open_again("Archive");
            s.give_mail("Archive");
            s.expunge("Shared", 1);
        }
        assert_eq!(source.body(MAIN).await.unwrap(), text, "{case}");
    }
}

/// Nobody knows whether the message is gone: "It was deleted" would be wrong.
#[tokio::test]
async fn a_message_only_in_a_closed_mailbox_is_not_reported_as_gone() {
    for (opens, answer) in [(false, REFUSED), (false, BROKEN), (true, REFUSED)] {
        let world = with_file(&[]).await;
        let (_, cursor) = sync_all(&world.source(), None, 10).await;
        close(&world, opens, answer);
        // Before the first sync of a start, and after it.
        let source = world.source();
        for _ in 0..2 {
            for result in [
                source.body(MAIN).await,
                source.attachment(MAIN, "2").await,
                source.prefetch_body(MAIN).await,
            ] {
                let known = matches!(result, Err(Error::Rejected(_) | Error::Server { .. }));
                assert!(known, "{opens} {answer}: {result:?}");
            }
            sync(&source, Some(&cursor), 10).await;
        }
        {
            let mut s = world.imap.lock();
            s.open_again("Archive");
            s.give_mail("Archive");
        }
        assert!(source.body(MAIN).await.is_ok());
    }
}

/// The store has the message under the id of its gone copy, and the copy that is left is closed.
#[tokio::test]
async fn a_message_left_only_in_a_closed_mailbox_is_not_reported_as_gone() {
    let world = with_file(&["Shared"]).await;
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 10).await;
    {
        let mut s = world.imap.lock();
        s.refuse("Shared", REFUSED);
        s.expunge("Archive", 1);
    }
    let (changes, cursor, _) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(changes, ["moved Archive/102:1 to Shared"]);
    let result = source.body(MAIN).await;
    assert!(matches!(result, Err(Error::Rejected(_))), "{result:?}");

    // Now it is gone for sure.
    {
        let mut s = world.imap.lock();
        s.open_again("Shared");
        s.expunge("Shared", 1);
    }
    let (changes, _, _) = sync(&source, Some(&cursor), 10).await;
    assert_eq!(changes, ["gone Archive/102:1"]);
    let result = source.body(MAIN).await;
    assert!(matches!(result, Err(Error::NotFound(_))), "{result:?}");
}

/// A mailbox that is gone, with its messages.
#[tokio::test]
async fn a_message_of_a_deleted_mailbox_is_gone() {
    let world = with_file(&[]).await;
    let source = world.source();
    sync_all(&source, None, 10).await;
    (world.imap.lock().mailboxes).retain(|m| m.path != "Archive");
    let result = source.body(MAIN).await;
    assert!(matches!(result, Err(Error::NotFound(_))), "{result:?}");
}
