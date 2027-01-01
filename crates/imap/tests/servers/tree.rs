//! The Folders inside others: the delimiter of each mailbox, the rows that hold no mail, and what
//! the user may do in each Folder (`MYRIGHTS`).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use hyperbox_core::contract::Error;
use hyperbox_core::contract::query::parse;
use hyperbox_core::contract::source::{Action, FolderRights, MailSource, RemoteFolder};
use hyperbox_imap::ImapSource;

use crate::connect::FakeClock;
use crate::imap::{PLAIN, QRESYNC, World, sync_all};
use hyperbox_conformance::servers::message;

const DAY1: &str = "01-Nov-2026 10:00:00 +0000";

async fn folders(source: &ImapSource) -> Vec<RemoteFolder> {
    source.folders().await.unwrap()
}

fn named<'a>(folders: &'a [RemoteFolder], name: &str) -> &'a RemoteFolder {
    let found = folders.iter().find(|f| f.name == name);
    found.unwrap_or_else(|| panic!("no {name} in {folders:?}"))
}

/// A server with a parent that holds no mail and one that it does not list.
async fn world(capabilities: &[&str]) -> World {
    let world = World::new(capabilities).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("Work", &["\\Noselect"], 0);
        s.add_mailbox("Work/Travel", &[], 105);
        s.add_mailbox("Clients/North", &[], 106);
        for (n, path) in ["INBOX", "Work/Travel", "Clients/North"].iter().enumerate() {
            let id = format!("{n}@example.com");
            s.append(path, &message(&id, "summer report"), DAY1, &[]);
        }
    }
    world
}

#[tokio::test]
async fn each_mailbox_has_the_delimiter_that_the_server_gives_for_it() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        s.delimiters = vec![
            ("Shared/".into(), Some('/')),
            ("One.Two".into(), None),
            (String::new(), Some('.')),
        ];
        s.add_mailbox("INBOX.Travel", &[], 105);
        s.add_mailbox("INBOX.Travel.2026/27", &[], 106);
        s.add_mailbox("Shared/Team.A", &[], 107);
        s.add_mailbox("One.Two", &[], 108);
    }
    let folders = folders(&world.source()).await;
    let parent = |name| named(&folders, name).parent.as_deref();
    assert_eq!(parent("Travel"), Some("INBOX"));
    assert_eq!(parent("2026/27"), Some("INBOX.Travel"));
    assert_eq!(parent("One.Two"), None);
    let shared = named(&folders, "Shared");
    assert!(!shared.holds_mail);
    assert_eq!(parent("Team.A"), Some(&*shared.remote_id));
}

/// The server gets no command for a row without mail, whatever Hyperbox does with it.
#[tokio::test]
async fn no_command_names_a_row_without_mail() {
    for capabilities in [
        PLAIN,
        QRESYNC,
        &["UIDPLUS", "MOVE", "LIST-STATUS", "ESEARCH"],
    ] {
        let world = world(capabilities).await;
        let source = world.source();
        let folders = folders(&source).await;
        let rows: Vec<&RemoteFolder> = folders.iter().filter(|f| !f.holds_mail).collect();
        assert_eq!(rows.len(), 2, "{rows:?}");

        let (calls, cursor) = sync_all(&source, None, 10).await;
        assert!(!calls.is_empty());
        sync_all(&source, Some(cursor), 10).await;
        let stored = HashSet::new();
        for (query, found) in [("in:work summer", 0), ("in:work/travel summer", 1)] {
            let query = parse(query).unwrap();
            let page = source.search(&query, 5, None, &stored);
            assert_eq!(page.await.unwrap().messages.len(), found, "{query:?}");
        }

        for row in rows {
            let id = row.remote_id.clone();
            assert!(!row.rights.add_mail && !row.rights.remove_mail);
            let listed = source.folder_ids(&id, false).await;
            assert!(matches!(listed, Err(Error::NotFound(_))), "{listed:?}");
            let into = Action::Move {
                remote_id: "INBOX/101:1".into(),
                add: vec![id.clone()],
                remove: vec!["INBOX".into()],
            };
            let moved = source.apply(&into).await;
            assert!(matches!(moved, Err(Error::Rejected(_))), "{moved:?}");
            for remote_id in [format!("{id}/1:1"), "Work/1:1".into()] {
                for action in [
                    Action::Trash {
                        remote_id: remote_id.clone(),
                    },
                    Action::Delete { remote_id },
                ] {
                    let _ = source.apply(&action).await;
                }
            }
            let _ = source.body(&format!("{id}/1:1")).await;
        }
        let s = world.imap.lock();
        let bad = s.log.iter().find(|line| {
            line.contains('\u{1}') || line.contains("Clients\"") || line.contains("Clients ")
        });
        assert_eq!(bad, None);
        assert_eq!(
            s.mailboxes.iter().map(|m| m.messages.len()).sum::<usize>(),
            3
        );
    }
}

fn asked(world: &World) -> usize {
    let s = world.imap.lock();
    s.log.iter().filter(|l| l.contains("MYRIGHTS")).count()
}

/// [`world`] on a server that tells the rights, with a clock that the test moves.
async fn with_rights(capabilities: &[&str]) -> (World, ImapSource, Arc<FakeClock>) {
    let world = World::new(capabilities).await;
    world.imap.lock().add_mailbox("Plans", &[], 105);
    let clock = FakeClock::new();
    let source = world.source().with_clock(clock.clone());
    (world, source, clock)
}

fn set(world: &World, path: &str, letters: &str) {
    let mut s = world.imap.lock();
    s.rights.retain(|(p, _)| p != path);
    s.rights.push((path.into(), letters.into()));
}

#[tokio::test]
async fn a_folder_has_the_rights_of_the_server() {
    for capabilities in [&["ACL"][..], &["ACL", "LIST-MYRIGHTS"], &["LIST-MYRIGHTS"]] {
        let (world, source, _) = with_rights(capabilities).await;
        set(&world, "Plans", "lrs");
        let folders = folders(&source).await;
        let rights = named(&folders, "Plans").rights;
        assert!(!rights.add_mail && !rights.remove_mail && !rights.delete);
        assert_eq!(named(&folders, "Inbox").rights, FolderRights::all());
    }
}

#[tokio::test]
async fn a_server_that_refuses_the_one_command_for_all_gets_a_question_for_each() {
    let (world, source, _) = with_rights(&["ACL", "LIST-MYRIGHTS"]).await;
    set(&world, "Plans", "lrs");
    // The first LIST is the one for the folders.
    world
        .imap
        .lock()
        .fail_after("LIST", 1, "BAD unknown option");
    assert!(!named(&folders(&source).await, "Plans").rights.add_mail);
    assert_eq!(asked(&world), 6);
}

/// Ten syncs ask once for each of 200 folders, in writes that hold a hundred questions, then for
/// a new one, and after an hour for all of them.
#[tokio::test]
async fn the_rights_are_asked_once_an_hour() {
    let (world, source, clock) = with_rights(&["ACL"]).await;
    for n in 0..195 {
        let mut s = world.imap.lock();
        s.add_mailbox(&format!("Folder {n}"), &[], 200 + n);
    }
    for _ in 0..10 {
        folders(&source).await;
    }
    assert_eq!(asked(&world), 200);

    world.imap.lock().add_mailbox("New", &[], 999);
    set(&world, "New", "lr");
    assert!(!named(&folders(&source).await, "New").rights.add_mail);
    assert_eq!(asked(&world), 201);

    set(&world, "Plans", "lrs");
    clock.set(FakeClock::START + 3599);
    assert!(named(&folders(&source).await, "Plans").rights.add_mail);
    clock.set(FakeClock::START + 3600);
    assert!(!named(&folders(&source).await, "Plans").rights.add_mail);
    assert_eq!(asked(&world), 402);

    // The clock went back: the time of the last answer means nothing.
    clock.set(FakeClock::START);
    folders(&source).await;
    assert_eq!(asked(&world), 603);
}

/// A refusal, a late answer or an answer that cannot be read never stops the sync, and the folder
/// keeps all rights.
#[tokio::test]
async fn an_answer_without_rights_leaves_all_of_them() {
    for answer in [
        "NO [NOPERM] not for you",
        "BAD what",
        "(l r)",
        "",
        "\"\"\"",
        "\u{e9}",
    ] {
        let (world, source, _) = with_rights(&["ACL", "UIDPLUS"]).await;
        set(&world, "Plans", answer);
        set(&world, "Archive", "lrs");
        let folders = folders(&source).await;
        assert!(!named(&folders, "Archive").rights.add_mail, "{answer}");
        if !answer.is_empty() {
            let rights = named(&folders, "Plans").rights;
            assert_eq!(rights, FolderRights::all(), "{answer}");
        }
        sync_all(&source, None, 10).await;
    }
}

#[tokio::test]
async fn a_late_answer_or_a_lost_connection_does_not_lose_the_folders() {
    let (world, source, _) = with_rights(&["ACL", "UIDPLUS"]).await;
    set(&world, "Plans", "lrs");
    let (release, hold) = tokio::sync::oneshot::channel();
    world.imap.lock().pause = Some(("MYRIGHTS".into(), hold));
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = release.send(());
    });
    assert!(!named(&folders(&source).await, "Plans").rights.add_mail);

    let (world, source, _) = with_rights(&["ACL", "UIDPLUS"]).await;
    world
        .imap
        .lock()
        .fail_next("MYRIGHTS \"Plans\"", "* BYE too many questions");
    let listed = folders(&source).await;
    assert_eq!(named(&listed, "Plans").rights, FolderRights::all());
    let before = asked(&world);
    assert_eq!(folders(&source).await, listed);
    assert_eq!(asked(&world), before, "not again at each sync");
}

#[tokio::test]
async fn a_server_without_acl_gets_no_question() {
    let (world, source, _) = with_rights(PLAIN).await;
    folders(&source).await;
    assert_eq!(asked(&world), 0);
}
