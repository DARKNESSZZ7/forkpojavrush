//! `Action::Delete`: a message leaves Trash and Spam for good. Nothing brings it back, so each
//! test names every message that is left on the server.

use std::time::Duration;

use hyperbox_conformance::imap::{Gmail, Server};
use hyperbox_conformance::servers::message;
use hyperbox_core::contract::source::{Action, Applied, MailSource};
use hyperbox_core::contract::{Error, Result};
use hyperbox_imap::ImapSource;
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::imap::{PLAIN, QRESYNC, World};

const DAY: &str = "01-Nov-2026 10:00:00 +0000";
const TEAM: &str = "Shared/Team";
const TEAM_TRASH: &str = "Shared/Trash";

/// [`World::new`] with Spam, and with two folders of a team: one of them is a trash.
async fn world(capabilities: &[&str]) -> World {
    let world = World::new(capabilities).await;
    {
        let mut s = world.imap.lock();
        s.capabilities.push("NAMESPACE".into());
        s.namespace = r#"(("" "/")) NIL (("Shared/" "/"))"#.into();
        s.add_mailbox("Spam", &["\\Junk"], 105);
        s.add_mailbox(TEAM, &[], 106);
        s.add_mailbox(TEAM_TRASH, &["\\Trash"], 107);
    }
    world
}

/// A message in the first of `paths`, and its copies in the others.
fn put(world: &World, name: &str, paths: &[&str]) {
    let mut s = world.imap.lock();
    let raw = message(&format!("{name}@example.com"), name);
    let uid = s.append(paths[0], &raw, DAY, &[]);
    for path in &paths[1..] {
        s.copy(paths[0], uid, path);
    }
}

/// Every message on the server, as `<mailbox>:<UID>`.
fn left(world: &World) -> Vec<String> {
    let server = world.imap.lock();
    let messages = server.mailboxes.iter().flat_map(|mailbox| {
        let uids = mailbox.messages.iter().map(|m| m.uid);
        uids.map(|uid| format!("{}:{uid}", mailbox.path))
    });
    messages.collect()
}

fn forever(remote_id: &str) -> Action {
    Action::Delete {
        remote_id: remote_id.into(),
    }
}

async fn delete(world: &World, remote_id: &str) -> Result<Applied> {
    world.source().apply(&forever(remote_id)).await
}

/// The delete by `source`. Another app makes `change` just before the first command that starts
/// with `command`.
async fn delete_with(
    world: &World,
    source: ImapSource,
    remote_id: &str,
    command: &str,
    change: impl FnOnce(&mut Server),
) -> Result<Applied> {
    let (release, hold) = oneshot::channel::<()>();
    world.imap.lock().pause = Some((command.into(), hold));
    let action = forever(remote_id);
    let running = tokio::spawn(async move { source.apply(&action).await });
    let waiting = async {
        while world.imap.lock().pause.is_some() {
            tokio::task::yield_now().await;
        }
    };
    let reached = timeout(Duration::from_secs(5), waiting).await;
    assert!(reached.is_ok(), "the delete sends no {command}");
    change(&mut world.imap.lock());
    drop(release);
    running.await.unwrap()
}

#[tokio::test]
async fn only_the_chosen_message_goes() {
    for capabilities in [PLAIN, QRESYNC] {
        for (bin, validity) in [("Trash", 104), ("Spam", 105)] {
            let world = world(capabilities).await;
            for name in ["marked", "chosen", "other"] {
                put(&world, name, &[bin]);
            }
            // Another app deleted this one and did not expunge it.
            world.imap.lock().set_flags(bin, 1, &["\\Deleted"]);

            let applied = delete(&world, &format!("{bin}/{validity}:2")).await;
            assert_eq!(applied.unwrap(), Applied::Gone);
            assert_eq!(left(&world), [format!("{bin}:1"), format!("{bin}:3")]);
        }
    }
}

#[tokio::test]
async fn a_message_that_left_the_trash_stays() {
    let world = world(PLAIN).await;
    put(&world, "one", &["Trash", "INBOX"]);
    put(&world, "two", &["Trash"]);
    world.imap.lock().expunge("Trash", 1);

    let applied = delete(&world, "Trash/104:1").await;
    assert_eq!(applied.unwrap(), Applied::Unknown);
    assert_eq!(left(&world), ["INBOX:1", "Trash:2"]);
}

#[tokio::test]
async fn a_message_that_leaves_the_trash_during_the_delete_stays() {
    for (command, expected) in [
        ("SELECT Trash", Applied::Unknown),
        ("UID FETCH", Applied::Unknown),
        ("SELECT Spam", Applied::Unknown),
        // Too late to see it. The next sync finds the message in its new folder.
        ("UID STORE", Applied::Gone),
        ("UID EXPUNGE", Applied::Gone),
    ] {
        let world = world(PLAIN).await;
        put(&world, "one", &["Trash"]);
        put(&world, "two", &["Trash"]);
        let leaves = |s: &mut Server| {
            s.copy("Trash", 1, "INBOX");
            s.expunge("Trash", 1);
        };
        let applied = delete_with(&world, world.source(), "Trash/104:1", command, leaves).await;
        assert_eq!(applied.unwrap(), expected, "{command}");
        assert_eq!(left(&world), ["INBOX:1", "Trash:2"], "{command}");
    }
}

#[tokio::test]
async fn new_uids_in_the_trash_delete_nothing() {
    for command in ["SELECT Trash", "SELECT Spam"] {
        let world = world(PLAIN).await;
        put(&world, "one", &["Trash"]);
        put(&world, "two", &["Trash"]);
        let renumber = |s: &mut Server| {
            let trash = s.mailbox("Trash");
            trash.uidvalidity = 204;
            trash.messages[0].uid = 2;
            trash.messages[1].uid = 1;
        };
        let applied = delete_with(&world, world.source(), "Trash/104:1", command, renumber).await;
        assert_eq!(applied.unwrap(), Applied::Unknown, "{command}");
        assert_eq!(left(&world), ["Trash:2", "Trash:1"], "{command}");
    }
}

#[tokio::test]
async fn a_server_that_cannot_expunge_one_message_refuses() {
    let world = world(&["MOVE"]).await;
    put(&world, "one", &["Trash"]);

    let applied = delete(&world, "Trash/104:1").await;
    assert!(matches!(applied, Err(Error::Rejected(_))), "{applied:?}");
    assert_eq!(left(&world), ["Trash:1"]);
    assert!(world.imap.lock().flags_of("Trash", 1).is_empty());
}

#[tokio::test]
async fn the_copies_in_other_folders_stay() {
    for (id, expected) in [
        ("Trash/104:1", Applied::Gone),
        ("Archive/102:1", Applied::Unchanged),
        ("Shared/Team/106:1", Applied::Unchanged),
    ] {
        let world = world(PLAIN).await;
        put(&world, "one", &["Trash", "Archive", TEAM]);
        put(&world, "two", &["Trash"]);
        let stay = ["Archive:1", "Trash:2", "Shared/Team:1"];

        assert_eq!(delete(&world, id).await.unwrap(), expected, "{id}");
        assert_eq!(left(&world), stay, "{id}");

        // No copy is in Trash or Spam any more.
        let applied = delete(&world, "Archive/102:1").await;
        assert_eq!(applied.unwrap(), Applied::Unchanged, "{id}");
        assert_eq!(left(&world), stay, "{id}");
    }
}

#[tokio::test]
async fn every_copy_in_trash_and_spam_goes() {
    for id in ["Trash/104:1", "Trash/104:2", "Spam/105:1"] {
        let world = world(PLAIN).await;
        put(&world, "one", &["Trash", "Trash", "Spam"]);
        // The search of the server also finds a part of a Message-ID.
        put(&world, "not-one", &["Trash", "Spam"]);

        assert_eq!(delete(&world, id).await.unwrap(), Applied::Gone, "{id}");
        assert_eq!(left(&world), ["Trash:3", "Spam:2"], "{id}");
    }
}

#[tokio::test]
async fn without_a_message_id_only_the_named_message_goes() {
    let raw = "From: Omar <omar@example.com>\nSubject: one\n\none body\n";
    let world = world(PLAIN).await;
    for path in ["Trash", "Trash", "Spam", TEAM] {
        world.imap.lock().append(path, raw, DAY, &[]);
    }

    let applied = delete(&world, "Shared/Team/106:1").await;
    assert_eq!(applied.unwrap(), Applied::Unchanged);
    assert_eq!(
        left(&world),
        ["Trash:1", "Trash:2", "Spam:1", "Shared/Team:1"]
    );

    let applied = delete(&world, "Trash/104:1").await;
    assert_eq!(applied.unwrap(), Applied::Gone);
    assert_eq!(left(&world), ["Trash:2", "Spam:1", "Shared/Team:1"]);
}

#[tokio::test]
async fn without_a_search_only_the_named_message_goes() {
    let world = world(PLAIN).await;
    put(&world, "one", &["Trash", TEAM]);
    put(&world, "two", &["Trash"]);
    world.imap.lock().reject_search_keys = vec!["HEADER".into()];

    // Hyperbox cannot tell which message in the trash is the one of the team.
    let applied = delete(&world, "Shared/Team/106:1").await;
    assert!(matches!(applied, Err(Error::Rejected(_))), "{applied:?}");
    assert_eq!(left(&world), ["Trash:1", "Trash:2", "Shared/Team:1"]);

    let applied = delete(&world, "Trash/104:1").await;
    assert_eq!(applied.unwrap(), Applied::Gone);
    assert_eq!(left(&world), ["Trash:2", "Shared/Team:1"]);
}

#[tokio::test]
async fn a_trash_that_does_not_open_now_is_asked_again() {
    for answer in ["NO [INUSE] busy", "NO not now"] {
        for (id, expected) in [
            ("Trash/104:1", Applied::Gone),
            ("Shared/Team/106:1", Applied::Unchanged),
        ] {
            let world = world(PLAIN).await;
            put(&world, "one", &["Trash", TEAM]);
            world.imap.lock().refuse("Trash", answer);
            let applied = delete(&world, id).await;
            assert!(matches!(applied, Err(Error::Server { .. })), "{applied:?}");
            assert_eq!(left(&world), ["Trash:1", "Shared/Team:1"]);

            world.imap.lock().open_again("Trash");
            assert_eq!(delete(&world, id).await.unwrap(), expected);
            assert_eq!(left(&world), ["Shared/Team:1"]);
        }
    }
}

#[tokio::test]
async fn a_closed_spam_folder_does_not_stop_the_trash() {
    for answer in ["NO [INUSE] busy", "NO not now"] {
        for (id, expected) in [
            ("Trash/104:1", Applied::Gone),
            ("Shared/Team/106:1", Applied::Unchanged),
        ] {
            let world = world(PLAIN).await;
            put(&world, "one", &["Trash", TEAM]);
            world.imap.lock().refuse("Spam", answer);
            assert_eq!(delete(&world, id).await.unwrap(), expected);
            assert_eq!(left(&world), ["Shared/Team:1"]);
        }
    }
}

#[tokio::test]
async fn the_trash_of_a_team_keeps_its_messages() {
    let world = world(PLAIN).await;
    put(&world, "one", &[TEAM_TRASH]);
    let applied = delete(&world, "Shared/Trash/107:1").await;
    assert!(matches!(applied, Err(Error::Rejected(_))), "{applied:?}");
    assert_eq!(left(&world), ["Shared/Trash:1"]);

    world.imap.lock().copy(TEAM_TRASH, 1, "Trash");
    let applied = delete(&world, "Shared/Trash/107:1").await;
    assert_eq!(applied.unwrap(), Applied::Unchanged);
    assert_eq!(left(&world), ["Shared/Trash:1"]);
}

#[tokio::test]
async fn a_refused_expunge_takes_the_mark_off_again() {
    // Dovecot answers OK and does nothing when the person has no right to delete in the folder.
    for answer in ["NO [NOPERM] no", "OK nothing expunged"] {
        let world = world(PLAIN).await;
        put(&world, "one", &["Trash"]);
        world.imap.lock().fail_next("UID EXPUNGE", answer);

        let applied = delete(&world, "Trash/104:1").await;
        assert!(matches!(applied, Err(Error::Rejected(_))), "{applied:?}");
        assert_eq!(left(&world), ["Trash:1"]);
        // Another app expunges what has the mark.
        assert!(world.imap.lock().flags_of("Trash", 1).is_empty());
    }
}

#[tokio::test]
async fn a_delete_that_was_cut_off_goes_on_with_its_message_only() {
    for (command, skip) in [
        ("UID STORE", 0),
        ("UID EXPUNGE", 0),
        ("UID STORE", 1),
        ("UID EXPUNGE", 1),
    ] {
        let world = world(PLAIN).await;
        put(&world, "one", &["Trash", "Spam", TEAM]);
        put(&world, "two", &["Trash", "Spam"]);
        world.imap.lock().fail_after(command, skip, "* BYE");
        let source = world.source();

        let applied = source.apply(&forever("Trash/104:1")).await;
        assert!(matches!(applied, Err(Error::Offline(_))), "{applied:?}");
        // The id still names the message.
        assert!(left(&world).contains(&"Trash:1".into()), "{command} {skip}");

        let applied = source.apply(&forever("Trash/104:1")).await;
        assert_eq!(applied.unwrap(), Applied::Gone, "{command} {skip}");
        assert_eq!(left(&world), ["Trash:2", "Spam:2", "Shared/Team:1"]);
    }
}

#[tokio::test]
async fn an_answer_that_cannot_be_read_is_not_a_missing_message() {
    let world = world(PLAIN).await;
    put(&world, "one", &["Trash", TEAM]);

    // Its Message-ID finds the copy in the trash.
    world.imap.lock().garbled_fetches = 1;
    let applied = delete(&world, "Shared/Team/106:1").await;
    assert!(matches!(applied, Err(Error::Server { .. })), "{applied:?}");
    assert_eq!(left(&world), ["Trash:1", "Shared/Team:1"]);

    world.imap.lock().garbled_fetches = 1;
    let applied = delete(&world, "Trash/104:1").await;
    assert_eq!(applied.unwrap(), Applied::Gone);
    assert_eq!(left(&world), ["Shared/Team:1"]);
}

/// Gmail with its own ids: "All Mail" has each message that is not in Spam or Trash. Three
/// messages with one Message-ID, and their ids 1, 2 and 3.
async fn gmail(paths: [&str; 3]) -> (World, ImapSource) {
    let world = World::new(&["UIDPLUS", "X-GM-EXT-1"]).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("All Mail", &["\\All"], 106);
        s.add_mailbox("Spam", &["\\Junk"], 107);
        for (id, path) in (1..).zip(paths) {
            let uid = s.append(path, &message("same@example.com", "one"), DAY, &[]);
            s.message(path, uid).gmail = Some(Gmail {
                id,
                thread: id,
                labels: Default::default(),
            });
        }
    }
    let source = world.source().with_gmail_extensions();
    (world, source)
}

#[tokio::test]
async fn gmail_deletes_the_message_with_the_id() {
    for (path, expected, stay) in [
        ("Trash", Applied::Gone, ["Trash:2", "Spam:1"].as_slice()),
        ("Spam", Applied::Gone, &["Trash:1", "Spam:2"]),
        // It left the trash.
        (
            "All Mail",
            Applied::Unchanged,
            &["Trash:1", "All Mail:1", "Spam:1"],
        ),
    ] {
        let (world, source) = gmail([path, "Trash", "Spam"]).await;
        let applied = source.apply(&forever("gm:1")).await;
        assert_eq!(applied.unwrap(), expected, "{path}");
        assert_eq!(left(&world), stay, "{path}");
    }
}

#[tokio::test]
async fn a_gmail_message_that_the_server_keeps_is_not_gone() {
    let (world, source) = gmail(["Trash", "Trash", "Spam"]).await;
    world
        .imap
        .lock()
        .fail_next("UID EXPUNGE", "OK nothing expunged");
    let applied = source.apply(&forever("gm:1")).await;
    assert!(matches!(applied, Err(Error::Rejected(_))), "{applied:?}");
    assert_eq!(left(&world), ["Trash:1", "Trash:2", "Spam:1"]);
}

#[tokio::test]
async fn a_gmail_message_that_leaves_the_trash_during_the_delete_stays() {
    for (command, expected) in [
        ("SELECT Trash", Applied::Unchanged),
        ("UID STORE", Applied::Gone),
        ("UID EXPUNGE", Applied::Gone),
    ] {
        let (world, source) = gmail(["Trash", "Trash", "Spam"]).await;
        let leaves = |s: &mut Server| {
            s.copy("Trash", 1, "All Mail");
            s.expunge("Trash", 1);
        };
        let applied = delete_with(&world, source, "gm:1", command, leaves).await;
        assert_eq!(applied.unwrap(), expected, "{command}");
        assert_eq!(
            left(&world),
            ["Trash:2", "All Mail:1", "Spam:1"],
            "{command}"
        );
    }
}

#[tokio::test]
async fn a_gmail_message_that_comes_back_to_the_trash_is_asked_again() {
    let (world, source) = gmail(["All Mail", "Trash", "Spam"]).await;
    let returns = |s: &mut Server| {
        s.copy("All Mail", 1, "Trash");
        s.expunge("All Mail", 1);
    };
    let applied = delete_with(&world, source, "gm:1", "EXAMINE All Mail", returns).await;
    assert!(matches!(applied, Err(Error::Server { .. })), "{applied:?}");
    assert_eq!(left(&world), ["Trash:1", "Trash:2", "Spam:1"]);
}

#[tokio::test]
async fn a_gmail_message_is_gone_only_when_every_mailbox_was_searched() {
    let (world, source) = gmail(["Trash", "Trash", "Spam"]).await;
    let all = left(&world);
    let applied = source.apply(&forever("gm:9")).await;
    assert_eq!(applied.unwrap(), Applied::Gone);

    world.imap.lock().refuse("Trash", "NO [INUSE] busy");
    let applied = source.apply(&forever("gm:1")).await;
    assert!(matches!(applied, Err(Error::Server { .. })), "{applied:?}");

    // The person can hide All Mail from IMAP: an archived message is only there.
    {
        let mut server = world.imap.lock();
        server.open_again("Trash");
        server.mailboxes.retain(|m| m.path != "All Mail");
    }
    let applied = source.apply(&forever("gm:9")).await;
    assert_eq!(applied.unwrap(), Applied::Unchanged);
    assert_eq!(left(&world), all);
}

#[tokio::test]
async fn a_message_goes_out_of_a_folder_inside_the_trash() {
    let world = world(PLAIN).await;
    world.imap.lock().add_mailbox("Trash/Old", &[], 120);
    put(&world, "one", &["Trash/Old", "Archive"]);
    put(&world, "two", &["Trash/Old"]);
    let applied = delete(&world, "Trash/Old/120:1").await;
    assert_eq!(applied.unwrap(), Applied::Gone);
    assert_eq!(left(&world), ["Archive:1", "Trash/Old:2"]);
}

/// The folder that the person deleted was only a place for other ones.
#[tokio::test]
async fn a_message_goes_out_of_a_folder_below_a_place_without_mail() {
    let world = world(PLAIN).await;
    world.imap.lock().add_mailbox("Trash/Work/Plans", &[], 120);
    put(&world, "one", &["Trash/Work/Plans"]);
    let applied = delete(&world, "Trash/Work/Plans/120:1").await;
    assert_eq!(applied.unwrap(), Applied::Gone);
    assert_eq!(left(&world), [""; 0]);
}

/// "Empty Trash" keeps what is in the folders inside.
#[tokio::test]
async fn a_delete_from_the_trash_keeps_the_copy_in_a_folder_inside() {
    let world = world(PLAIN).await;
    world.imap.lock().add_mailbox("Trash/Old", &[], 120);
    put(&world, "one", &["Trash", "Trash/Old"]);
    let applied = delete(&world, "Trash/104:1").await;
    assert_eq!(applied.unwrap(), Applied::Gone);
    assert_eq!(left(&world), ["Trash/Old:1"]);
}
