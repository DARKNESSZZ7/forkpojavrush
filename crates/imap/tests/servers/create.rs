//! A new Folder: where the server keeps it, and never two of them.

use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};

use crate::imap::World;

const PLAIN: &[&str] = &["UIDPLUS", "MOVE"];
const NAMESPACE: &[&str] = &["UIDPLUS", "MOVE", "NAMESPACE"];

/// INBOX and the special mailboxes of the fake server, and "Work".
async fn world() -> World {
    let world = World::new(PLAIN).await;
    world.imap.lock().add_mailbox("Work", &[], 105);
    world
}

/// A server as Courier: each mailbox is inside INBOX, with `.` between the levels.
async fn dots(capabilities: &[&str]) -> World {
    let world = World::new(capabilities).await;
    let mut s = world.imap.lock();
    s.mailboxes.truncate(1);
    s.add_mailbox("INBOX.Work", &[], 105);
    s.delimiters = vec![(String::new(), Some('.'))];
    s.namespace = r#"(("INBOX." ".")) NIL NIL"#.into();
    drop(s);
    world
}

/// The answer, after a check that the next list has one such row, and the same one.
async fn create(world: &World, parent: Option<&str>, name: &str) -> Result<RemoteFolder> {
    let source = world.source();
    let made = source.create_folder(parent, name).await?;
    let listed = source.folders().await.unwrap();
    let same: Vec<_> = listed.iter().filter(|f| f.name == name).collect();
    assert_eq!(same, [&made]);
    Ok(made)
}

fn paths(world: &World) -> Vec<String> {
    let s = world.imap.lock();
    s.mailboxes.iter().map(|m| m.path.clone()).collect()
}

fn asked(world: &World) -> usize {
    world.imap.lock().logged("CREATE").len()
}

fn reason(result: Result<RemoteFolder>) -> String {
    match result {
        Err(Error::Rejected(reason)) => reason,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_folder_is_at_the_top_or_inside_another_one() {
    let world = world().await;
    let top = create(&world, None, "Acme").await.unwrap();
    assert_eq!((&*top.remote_id, top.parent), ("Acme", None));
    let inside = create(&world, Some("Work"), "Acme 2").await.unwrap();
    assert_eq!(inside.remote_id, "Work/Acme 2");
    assert_eq!(inside.parent.as_deref(), Some("Work"));
    let foreign = create(&world, None, "Entwürfe & 日本").await.unwrap();
    assert_eq!(foreign.remote_id, "Entw&APw-rfe &- &ZeVnLA-");
    let long = "ä".repeat(200);
    assert_eq!(create(&world, None, &long).await.unwrap().name, long);
}

#[tokio::test]
async fn a_refusal_gives_the_reason_and_no_folder() {
    let world = world().await;
    assert!(reason(create(&world, None, "Work").await).contains("exists already"));
    reason(create(&world, None, "inbox").await);
    assert!(reason(create(&world, None, "Clients/Acme").await).contains("“/”"));
    let gone = create(&world, Some("Gone"), "Acme").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert_eq!(asked(&world), 0);

    world
        .imap
        .lock()
        .fail_next("CREATE", "NO [OVERQUOTA] no space for more");
    assert!(reason(create(&world, None, "Acme").await).contains("no space for more"));
    assert!(!paths(&world).contains(&"Acme".into()));
}

#[tokio::test]
async fn a_lost_answer_never_makes_two_folders() {
    for bytes in [0, 5] {
        let world = world().await;
        world.imap.lock().cut_next("CREATE", bytes);
        create(&world, Some("Work"), "Acme").await.unwrap();
        assert_eq!(asked(&world), 1);
    }
    // The connection ended before the server made it: the person tries again.
    let world = world().await;
    world.imap.lock().fail_next("CREATE", "* BYE");
    let lost = create(&world, None, "Acme").await;
    assert!(matches!(lost, Err(Error::Offline(_))), "{lost:?}");
    create(&world, None, "Acme").await.unwrap();
}

#[tokio::test]
async fn a_sync_at_the_same_time_sees_one_folder() {
    let world = world().await;
    let source = world.source();
    let sync = async {
        for _ in 0..3 {
            source.folders().await.unwrap();
            source.sync(None, 50).await.unwrap();
        }
    };
    let (first, second, ()) = tokio::join!(
        source.create_folder(None, "Acme"),
        source.create_folder(None, "Acme"),
        sync
    );
    assert!(first.is_ok());
    // The second looked before the first was made, or after it.
    assert!(second.is_ok() || matches!(second, Err(Error::Rejected(_))));
    assert_eq!(paths(&world).iter().filter(|p| *p == "Acme").count(), 1);
}

#[tokio::test]
async fn the_prefix_and_the_delimiter_are_the_ones_of_the_server() {
    let with_prefix = dots(NAMESPACE).await;
    let top = create(&with_prefix, None, "Acme").await.unwrap();
    assert_eq!(top.remote_id, "INBOX.Acme");
    let inside = create(&with_prefix, Some("INBOX.Work"), "A/B").await;
    assert_eq!(inside.unwrap().remote_id, "INBOX.Work.A/B");
    assert!(reason(create(&with_prefix, None, "v1.2").await).contains("“.”"));

    // Without NAMESPACE the server tells only the delimiter.
    let world = dots(PLAIN).await;
    let inside = create(&world, Some("INBOX.Work"), "Acme").await.unwrap();
    assert_eq!(inside.remote_id, "INBOX.Work.Acme");
    assert!(reason(create(&world, None, "v1.2").await).contains("“.”"));
}

#[tokio::test]
async fn a_server_with_one_level_refuses_a_folder_inside() {
    let world = world().await;
    world.imap.lock().delimiters = vec![(String::new(), None)];
    create(&world, None, "a.b/c").await.unwrap();
    reason(create(&world, Some("Work"), "Acme").await);
    assert_eq!(asked(&world), 1);
}

#[tokio::test]
async fn the_new_folder_shows_and_hides_no_other() {
    let hidden = async |world: &World| {
        let folders = world.source().folders().await.unwrap();
        folders.iter().filter(|f| f.hidden).count()
    };
    // Nobody ever made a subscription: the first one would hide "Work".
    let none = world().await;
    create(&none, None, "Acme").await.unwrap();
    assert!(none.imap.lock().subscribed.is_empty());
    assert_eq!(hidden(&none).await, 0);

    // The subscriptions count: without its own, the new one is hidden.
    let some = world().await;
    some.imap.lock().subscribed = vec!["INBOX".into(), "Work".into()];
    assert!(!create(&some, None, "Acme").await.unwrap().hidden);
    assert_eq!(hidden(&some).await, 0);
}

#[tokio::test]
async fn one_place_has_all_the_folders_of_the_person() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("Folders", &["\\Noselect"], 105);
        s.add_mailbox("Folders/Work", &[], 106);
        s.add_mailbox("Labels/Red", &[], 107);
    }
    let source = world.source().with_folder_root("Folders/");
    let made = source.create_folder(None, "Acme").await.unwrap();
    assert_eq!(made.remote_id, "Folders/Acme");
    // The row without mail is a place for a new folder too.
    let root = made.parent.unwrap();
    let made = source.create_folder(Some(&root), "Beta").await.unwrap();
    assert_eq!(made.remote_id, "Folders/Beta");
    for closed in ["INBOX", "Labels/Red", "\u{1}Labels"] {
        reason(source.create_folder(Some(closed), "Acme").await);
    }
}
