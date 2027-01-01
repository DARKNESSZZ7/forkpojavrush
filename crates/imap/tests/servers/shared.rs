//! A delete takes only the person's own copies to Trash. The copies in the folders of a team or
//! of another person stay (NAMESPACE, RFC 2342), whichever copy names the Message.

use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::{Action, Applied, Change, MailSource};

use crate::imap::{PLAIN, QRESYNC, World, sync_all};
use hyperbox_conformance::servers::message;

const DAY1: &str = "01-Nov-2026 10:00:00 +0000";
const TEAM: &str = "Shared/Team";
const ANN: &str = "Other/ann";

/// [`World::new`] with a folder more, a folder of a team and a folder of another person.
async fn world(capabilities: &[&str]) -> World {
    let world = World::new(capabilities).await;
    {
        let mut s = world.imap.lock();
        s.capabilities.push("NAMESPACE".into());
        s.namespace = r#"(("" "/")) (("Other/" "/")) (("Shared/" "/"))"#.into();
        s.add_mailbox("Projects", &[], 105);
        s.add_mailbox(TEAM, &[], 106);
        s.add_mailbox(ANN, &[], 107);
    }
    world
}

/// One message in the first of `paths`, and its copies in the others. The copies are the first
/// messages of their mailboxes.
fn put(world: &World, paths: &[&str]) {
    let mut s = world.imap.lock();
    let uid = s.append(paths[0], &message("1@example.com", "one"), DAY1, &[]);
    for path in &paths[1..] {
        s.copy(paths[0], uid, path);
    }
}

/// How many copies are in each of `paths`.
fn copies<const N: usize>(world: &World, paths: [&str; N]) -> [usize; N] {
    let mut s = world.imap.lock();
    paths.map(|path| s.uids(path).len())
}

fn trash(remote_id: &str) -> Action {
    Action::Trash {
        remote_id: remote_id.into(),
    }
}

#[tokio::test]
async fn trash_leaves_the_copies_of_a_team_and_of_another_person() {
    for capabilities in [PLAIN, QRESYNC] {
        let world = world(capabilities).await;
        put(&world, &["INBOX", TEAM, ANN]);
        let applied = world.source().apply(&trash("INBOX/101:1")).await.unwrap();
        // The copies that stay name the Message now, so the next sync says which one.
        assert_eq!(applied, Applied::Unknown);
        assert_eq!(copies(&world, ["INBOX", "Trash", TEAM, ANN]), [0, 1, 1, 1]);
    }
}

#[tokio::test]
async fn trash_by_the_shared_copy_takes_the_own_copy() {
    for capabilities in [PLAIN, QRESYNC] {
        let world = world(capabilities).await;
        let source = world.source();
        put(&world, &[TEAM]);
        let (_, cursor) = sync_all(&source, None, 10).await;
        world.imap.lock().copy(TEAM, 1, "INBOX");
        let (_, cursor) = sync_all(&source, Some(cursor), 10).await;

        let shared = format!("{TEAM}/106:1");
        let applied = source.apply(&trash(&shared)).await.unwrap();
        assert_eq!(applied, Applied::Unchanged);
        assert_eq!(copies(&world, ["INBOX", "Trash", TEAM]), [0, 1, 1]);
        let (calls, _) = sync_all(&source, Some(cursor), 10).await;
        let folders = Change::Folders {
            remote_id: shared,
            folders: vec![TEAM.into(), "Trash".into()],
        };
        assert!(calls.concat().contains(&folders), "{calls:?}");
    }
}

/// The recheck of a delete that left the shared copy. A folder can be in the list when the person
/// has no right to read it. The sync does not see its mail either, so it does not hold up the
/// answer.
#[tokio::test]
async fn a_recheck_leaves_out_a_folder_that_does_not_open() {
    let world = world(QRESYNC).await;
    put(&world, &[TEAM, "Trash"]);
    world
        .imap
        .lock()
        .fail_next("EXAMINE Other/ann", "NO [NOPERM] no right to read");
    let shared = format!("{TEAM}/106:1");
    let source = world.source();
    let ids = std::slice::from_ref(&shared);
    let changes = source.recheck_actions(ids).await.unwrap();
    let folders = Change::Folders {
        remote_id: shared.clone(),
        folders: vec![TEAM.into(), "Trash".into()],
    };
    assert!(changes.contains(&folders), "{changes:?}");
}

/// The sync joins copies by their Message-ID, so a message without one has no other copy.
#[tokio::test]
async fn a_recheck_of_a_message_without_an_id_names_its_folder() {
    let world = world(QRESYNC).await;
    let raw = "Subject: no id\r\n\r\nOne.\r\n";
    world.imap.lock().append("Trash", raw, DAY1, &[]);
    let ids = ["Trash/104:1".to_string()];
    let changes = world.source().recheck_actions(&ids).await.unwrap();
    let folders = Change::Folders {
        remote_id: ids[0].clone(),
        folders: vec!["Trash".into()],
    };
    assert!(changes.contains(&folders), "{changes:?}");
}

#[tokio::test]
async fn trash_takes_every_own_copy_and_leaves_the_shared_one() {
    let own = ["INBOX", "Archive", "Projects"];
    for named in ["INBOX/101:1", "Projects/105:1", "Shared/Team/106:1"] {
        let world = world(QRESYNC).await;
        put(&world, &["INBOX", "Archive", "Projects", TEAM]);
        world.source().apply(&trash(named)).await.unwrap();
        assert_eq!(copies(&world, own), [0, 0, 0], "{named}");
        assert_eq!(copies(&world, ["Trash", TEAM]), [1, 1], "{named}");
    }
}

/// The person has no other copy: the message leaves the shared folder, and there is one copy of
/// it in Trash.
#[tokio::test]
async fn trash_of_a_message_that_is_only_in_a_shared_folder_moves_it() {
    for capabilities in [PLAIN, QRESYNC] {
        let world = world(capabilities).await;
        put(&world, &[TEAM]);
        let applied = world
            .source()
            .apply(&trash("Shared/Team/106:1"))
            .await
            .unwrap();
        assert_eq!(applied, Applied::Renamed("Trash/104:1".into()));
        assert_eq!(copies(&world, [TEAM, "Trash"]), [0, 1]);
    }
}

/// Two shared folders have the message and the person has no copy: only the copy that names the
/// Message leaves its folder.
#[tokio::test]
async fn trash_takes_one_shared_copy_at_the_most() {
    let world = world(QRESYNC).await;
    put(&world, &[TEAM, ANN]);
    let applied = world
        .source()
        .apply(&trash("Shared/Team/106:1"))
        .await
        .unwrap();
    assert_eq!(applied, Applied::Unknown);
    assert_eq!(copies(&world, [TEAM, ANN, "Trash"]), [0, 1, 1]);
}

/// The server did a delete and its answer was lost, so the engine sends it again. The own copy
/// is in Trash already: the shared copy must not follow it.
#[tokio::test]
async fn trash_that_is_sent_again_leaves_the_shared_copy() {
    let world = world(QRESYNC).await;
    put(&world, &[TEAM, "INBOX"]);
    let source = world.source();
    for _ in 0..2 {
        let applied = source.apply(&trash("Shared/Team/106:1")).await.unwrap();
        assert_eq!(applied, Applied::Unchanged);
        assert_eq!(copies(&world, ["INBOX", "Trash", TEAM]), [0, 1, 1]);
    }
}

/// The Message is deleted already, and its copy in Trash names it.
#[tokio::test]
async fn trash_by_the_copy_in_the_trash_leaves_the_shared_copy() {
    let world = world(QRESYNC).await;
    put(&world, &["Trash", TEAM]);
    let applied = world.source().apply(&trash("Trash/104:1")).await.unwrap();
    assert_eq!(applied, Applied::Unchanged);
    assert_eq!(copies(&world, ["Trash", TEAM]), [1, 1]);
}

/// The server does not search for a Message-ID, so nobody can tell if the person has a copy of
/// their own. The delete is refused, and the copy of the team stays.
#[tokio::test]
async fn trash_by_the_shared_copy_needs_the_header_search() {
    let world = world(QRESYNC).await;
    put(&world, &[TEAM, "INBOX"]);
    world.imap.lock().reject_search_keys = vec!["HEADER".into()];
    let source = world.source();
    let refused = source.apply(&trash("Shared/Team/106:1")).await;
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    assert_eq!(copies(&world, ["INBOX", "Trash", TEAM]), [1, 0, 1]);
    // The own copy still goes when it names the Message.
    let applied = source.apply(&trash("INBOX/101:1")).await.unwrap();
    assert_eq!(applied, Applied::Unknown);
    assert_eq!(copies(&world, ["INBOX", "Trash", TEAM]), [0, 1, 1]);
}

/// Nobody can tell if the server did this delete before, because the trash does not open. The
/// copy of the team stays.
#[tokio::test]
async fn trash_of_a_shared_message_needs_a_trash_that_opens() {
    let world = world(QRESYNC).await;
    put(&world, &[TEAM]);
    world
        .imap
        .lock()
        .fail_next("EXAMINE Trash", "NO [NOPERM] no right to read");
    let refused = world.source().apply(&trash("Shared/Team/106:1")).await;
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    assert_eq!(copies(&world, [TEAM, "Trash"]), [1, 0]);
}

/// A virtual mailbox shows mail that is somewhere else. Its copy can name the Message, and then
/// the delete takes the real copy of the person.
#[tokio::test]
async fn trash_by_a_virtual_copy_takes_the_own_copy() {
    let world = world(QRESYNC).await;
    world.imap.lock().add_mailbox("All", &["\\All"], 108);
    put(&world, &["All", "INBOX", TEAM]);
    let applied = world.source().apply(&trash("All/108:1")).await.unwrap();
    assert_eq!(applied, Applied::Unchanged);
    let left = copies(&world, ["All", "INBOX", "Trash", TEAM]);
    assert_eq!(left, [1, 0, 1, 1]);
}

/// Without namespaces every mailbox counts as an own mailbox, as before NAMESPACE was read.
#[tokio::test]
async fn without_namespaces_every_mailbox_is_an_own_one() {
    let failed = |s: &mut hyperbox_conformance::imap::Server, answer: &str| {
        s.fail_next("NAMESPACE", answer);
    };
    for case in ["none", "NO", "BAD", "empty", "unreadable"] {
        let world = world(QRESYNC).await;
        put(&world, &["INBOX", TEAM]);
        {
            let mut s = world.imap.lock();
            match case {
                "none" => s.capabilities.retain(|c| c != "NAMESPACE"),
                "NO" => failed(&mut s, "NO not for you"),
                "BAD" => failed(&mut s, "BAD unknown command"),
                "empty" => s.namespace = "NIL NIL NIL".into(),
                _ => s.namespace = r#"(("" "/")) (("Other/" "/")) (("Shared/"#.into(),
            }
        }
        world.source().apply(&trash("INBOX/101:1")).await.unwrap();
        let left = copies(&world, ["INBOX", "Trash", TEAM]);
        assert_eq!(left, [0, 1, 0], "{case}");
        let asked = world.imap.lock().logged("NAMESPACE").len();
        assert_eq!(asked, usize::from(case != "none"), "{case}");
    }
}

/// A passing problem does not make every mailbox an own one: the delete waits for its next try.
#[tokio::test]
async fn trash_waits_when_the_server_is_too_busy_for_its_namespaces() {
    let world = world(QRESYNC).await;
    put(&world, &["INBOX", TEAM]);
    world
        .imap
        .lock()
        .fail_next("NAMESPACE", "NO [UNAVAILABLE] try again");
    let source = world.source();
    let busy = source.apply(&trash("INBOX/101:1")).await;
    assert!(matches!(busy, Err(Error::Server { .. })), "{busy:?}");
    assert_eq!(copies(&world, ["INBOX", "Trash", TEAM]), [1, 0, 1]);
    source.apply(&trash("INBOX/101:1")).await.unwrap();
    assert_eq!(copies(&world, ["INBOX", "Trash", TEAM]), [0, 1, 1]);
}

#[tokio::test]
async fn a_connection_reads_its_namespaces_once() {
    let world = world(QRESYNC).await;
    put(&world, &["INBOX", TEAM]);
    put(&world, &["INBOX", TEAM]);
    let source = world.source();
    for uid in [1, 2] {
        let own = format!("INBOX/101:{uid}");
        source.apply(&trash(&own)).await.unwrap();
    }
    assert_eq!(world.imap.lock().logged("NAMESPACE").len(), 1);
}

/// Undo names each folder that the message was in. The copy in the shared folder never left it,
/// so only the own copy moves back, whichever copy names the Message.
#[tokio::test]
async fn undo_puts_the_own_copy_back_and_adds_no_shared_copy() {
    for named in ["Trash/104:1", "Shared/Team/106:1"] {
        for add in [["INBOX", TEAM], [TEAM, "INBOX"]] {
            let world = world(QRESYNC).await;
            put(&world, &["Trash", TEAM]);
            let undo = Action::Move {
                remote_id: named.into(),
                add: add.map(String::from).to_vec(),
                remove: vec!["Trash".into()],
            };
            world.source().apply(&undo).await.unwrap();
            let left = copies(&world, ["INBOX", "Trash", TEAM]);
            assert_eq!(left, [1, 0, 1], "{named} to {add:?}");
        }
    }
}

/// Another app put a copy back in the Inbox before the Undo. The copy in the trash still moves:
/// the source deletes no copy that it was not asked to delete.
#[tokio::test]
async fn undo_moves_the_copy_also_when_each_folder_has_one() {
    let world = world(QRESYNC).await;
    put(&world, &["Trash", "INBOX", TEAM]);
    let undo = Action::Move {
        remote_id: "Trash/104:1".into(),
        add: vec!["INBOX".into(), TEAM.into()],
        remove: vec!["Trash".into()],
    };
    world.source().apply(&undo).await.unwrap();
    assert_eq!(copies(&world, ["INBOX", "Trash", TEAM]), [2, 0, 1]);
}

/// The person sent an archive, and its answer was lost. The second try finds the copy that the
/// first one made, and makes no other.
#[tokio::test]
async fn a_copy_that_is_sent_again_makes_no_second_copy() {
    let world = world(QRESYNC).await;
    put(&world, &[TEAM]);
    let copy = Action::Move {
        remote_id: "Shared/Team/106:1".into(),
        add: vec!["Projects".into()],
        remove: Vec::new(),
    };
    let source = world.source();
    for _ in 0..2 {
        source.apply(&copy).await.unwrap();
        assert_eq!(copies(&world, [TEAM, "Projects"]), [1, 1]);
    }
}
