//! The hidden Folders: the subscriptions of the user, and how one change keeps the others.

use hyperbox_conformance::servers::message;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::MailSource;
use hyperbox_imap::ImapSource;

use crate::imap::World;

const LSUB: &[&str] = &["UIDPLUS", "MOVE"];
const EXTENDED: &[&str] = &["UIDPLUS", "MOVE", "LIST-EXTENDED"];

/// INBOX and the special mailboxes of the fake server, and three Folders of the user.
async fn world(capabilities: &[&str], subscribed: &[&str]) -> World {
    let world = World::new(capabilities).await;
    {
        let mut s = world.imap.lock();
        for (n, path) in ["Work", "Work/Travel", "Receipts"].iter().enumerate() {
            s.add_mailbox(path, &[], 105 + n as u32);
        }
        s.subscribed = subscribed.iter().map(|p| (*p).to_owned()).collect();
    }
    world
}

async fn hidden(source: &ImapSource) -> Vec<String> {
    let folders = source.folders().await.unwrap();
    let hidden = folders.into_iter().filter(|f| f.hidden);
    hidden.map(|f| f.remote_id).collect()
}

fn count(world: &World, command: &str) -> usize {
    world.imap.lock().logged(command).len()
}

#[tokio::test]
async fn the_folders_without_a_subscription_are_hidden() {
    for capabilities in [LSUB, EXTENDED] {
        let world = world(capabilities, &["inbox", "Work", "Gone/Long ago"]).await;
        let source = world.source();
        assert_eq!(hidden(&source).await, ["Work/Travel", "Receipts"]);
        let (list, lsub) = (count(&world, "LIST"), count(&world, "LSUB"));
        let asked = if capabilities == LSUB { (1, 1) } else { (2, 0) };
        assert_eq!((list, lsub), asked, "one question for all the folders");
    }
}

#[tokio::test]
async fn without_a_choice_of_the_user_nothing_is_hidden() {
    for subscribed in [&[][..], &["Sent"], &["Gone"]] {
        for capabilities in [LSUB, EXTENDED] {
            let world = world(capabilities, subscribed).await;
            assert!(hidden(&world.source()).await.is_empty(), "{subscribed:?}");
        }
    }
}

#[tokio::test]
async fn names_and_delimiters_of_the_server_compare_as_they_are() {
    let world = World::new(LSUB).await;
    {
        let mut s = world.imap.lock();
        s.delimiters = vec![(String::new(), Some('.'))];
        for (n, path) in ["INBOX.R&AOk-sum&AOk-", "INBOX.B&APw-ro", "INBOX.a\\b"]
            .iter()
            .enumerate()
        {
            s.add_mailbox(path, &[], 105 + n as u32);
        }
        s.subscribed = vec!["INBOX.R&AOk-sum&AOk-".into(), "Inbox.a\\b".into()];
    }
    let source = world.source();
    assert_eq!(hidden(&source).await, ["INBOX.B&APw-ro"]);
    source.set_hidden("INBOX.B&APw-ro", false).await.unwrap();
    assert!(hidden(&source).await.is_empty());
}

#[tokio::test]
async fn a_refused_question_changes_nothing() {
    for (capabilities, command) in [(LSUB, "LSUB"), (EXTENDED, "LIST (SUBSCRIBED)")] {
        for refusal in ["NO not now", "BAD what"] {
            let world = world(capabilities, &["INBOX", "Work"]).await;
            let source = world.source();
            world.imap.lock().fail_next(command, refusal);
            assert!(hidden(&source).await.is_empty(), "not known yet");
            assert_eq!(hidden(&source).await, ["Work/Travel", "Receipts"]);
            world.imap.lock().subscribed.clear();
            world.imap.lock().fail_next(command, refusal);
            assert_eq!(hidden(&source).await, ["Work/Travel", "Receipts"]);
            assert!(hidden(&source).await.is_empty());
        }
    }
}

#[tokio::test]
async fn hide_and_show_change_only_that_folder() {
    for capabilities in [LSUB, EXTENDED] {
        let world = world(capabilities, &["INBOX", "Work", "Receipts"]).await;
        let source = world.source();
        source.set_hidden("Receipts", true).await.unwrap();
        assert_eq!(hidden(&source).await, ["Work/Travel", "Receipts"]);
        source.set_hidden("Receipts", true).await.unwrap();
        assert_eq!(count(&world, "UNSUBSCRIBE"), 1, "it was hidden");
        source.set_hidden("Work/Travel", false).await.unwrap();
        source.set_hidden("Work/Travel", false).await.unwrap();
        assert_eq!(hidden(&source).await, ["Receipts"]);
        assert_eq!(count(&world, "SUBSCRIBE"), 1);
    }
}

/// From the first subscription on, a mailbox without one is hidden, here and in the other apps.
#[tokio::test]
async fn the_first_hidden_folder_keeps_the_others() {
    let world = world(LSUB, &["Sent"]).await;
    let source = world.source();
    source.set_hidden("Receipts", true).await.unwrap();
    assert_eq!(hidden(&source).await, ["Receipts"]);
    let s = world.imap.lock();
    for m in s.mailboxes.iter().filter(|m| m.path != "Receipts") {
        assert!(s.subscribed.contains(&m.path), "{}", m.path);
    }
    assert!(s.logged("UNSUBSCRIBE").is_empty());
}

#[tokio::test]
async fn the_last_folder_that_shows_can_be_hidden() {
    let world = world(LSUB, &["Receipts"]).await;
    let source = world.source();
    source.set_hidden("Receipts", true).await.unwrap();
    assert_eq!(
        hidden(&source).await,
        ["Work", "Work/Travel", "Receipts"],
        "INBOX is the mark"
    );
    source.set_hidden("Work", false).await.unwrap();
    assert_eq!(hidden(&source).await, ["Work/Travel", "Receipts"]);
}

#[tokio::test]
async fn a_refused_subscription_hides_no_other_folder() {
    let world = world(LSUB, &[]).await;
    let source = world.source();
    for (answer, for_good) in [("NO [NOPERM] no", true), ("NO [INUSE] later", false)] {
        world.imap.lock().fail_next("SUBSCRIBE Work/Travel", answer);
        let error = source.set_hidden("Receipts", true).await.unwrap_err();
        assert_eq!(matches!(error, Error::Rejected(_)), for_good, "{error:?}");
        assert!(world.imap.lock().subscribed.is_empty());
        assert!(hidden(&source).await.is_empty());
    }
    source.set_hidden("Receipts", true).await.unwrap();
    assert_eq!(hidden(&source).await, ["Receipts"]);
}

#[tokio::test]
async fn special_missing_and_empty_rows_have_their_errors() {
    let world = world(LSUB, &["INBOX"]).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("Clients/North", &[], 120);
        s.append(
            "Clients/North",
            &message("a@example.com", "x"),
            "01-Nov-2026 10:00:00 +0000",
            &[],
        );
    }
    let source = world.source();
    let rows = source.folders().await.unwrap();
    let row = rows.iter().find(|f| !f.holds_mail).unwrap();
    for hide in [true, false] {
        for id in ["INBOX", "Sent"] {
            let answer = source.set_hidden(id, hide).await;
            assert!(matches!(answer, Err(Error::Rejected(_))), "{answer:?}");
        }
        for id in ["Gone", &row.remote_id] {
            let answer = source.set_hidden(id, hide).await;
            assert!(matches!(answer, Err(Error::NotFound(_))), "{answer:?}");
        }
    }
    assert_eq!(count(&world, "SUBSCRIBE") + count(&world, "UNSUB"), 0);
    world.imap.lock().fail_next("LSUB", "NO not now");
    let answer = source.set_hidden("Work", false).await;
    assert!(matches!(answer, Err(Error::Rejected(_))), "{answer:?}");
}
