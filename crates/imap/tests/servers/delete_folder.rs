//! The delete of a Folder: into Trash with one RENAME, a label with DELETE and no other command,
//! and an empty Folder for good.

use hyperbox_conformance::gmail_imap;
use hyperbox_conformance::servers::{Mode, closed_port, message, password, settings, source};
use hyperbox_conformance::{imap::PASSWORD, tls::localhost};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};

use crate::imap::World;

const PLAIN: &[&str] = &["UIDPLUS", "MOVE"];
const DAY: &str = "01-Jan-2026 10:00:00 +0000";

/// The commands that change a mailbox or take mail out of one.
const CHANGES: [&str; 8] = [
    "RENAME",
    "DELETE",
    "CREATE",
    "APPEND",
    "UID STORE",
    "UID MOVE",
    "UID COPY",
    "UID EXPUNGE",
];

async fn world(paths: &[&str]) -> World {
    let world = World::new(PLAIN).await;
    for (n, path) in (200..).zip(paths) {
        add(&world, path, n);
    }
    world
}

fn add(world: &World, path: &str, uidvalidity: u32) {
    world.imap.lock().add_mailbox(path, &[], uidvalidity);
}

fn mail(world: &World, path: &str) {
    let raw = message("m@example.com", "hello");
    world.imap.lock().append(path, &raw, DAY, &[]);
}

/// The paths without the special ones, in order.
fn paths(world: &World) -> Vec<String> {
    let s = world.imap.lock();
    let own = s.mailboxes.iter().filter(|m| m.uidvalidity >= 200);
    let mut paths: Vec<String> = own.map(|m| m.path.clone()).collect();
    paths.sort();
    paths
}

fn changes(log: &[String]) -> Vec<String> {
    let changes = |line: &&String| {
        let plain = CHANGES.iter().any(|command| line.starts_with(command));
        plain || line.contains("EXPUNGE") || line.contains("\\Deleted")
    };
    log.iter().filter(changes).cloned().collect()
}

fn reason<T: std::fmt::Debug>(result: Result<T>) -> String {
    match result {
        Err(Error::Rejected(reason)) => reason,
        other => panic!("{other:?}"),
    }
}

async fn can_delete(source: &impl MailSource, id: &str) -> bool {
    let listed = source.folders().await.unwrap();
    let row = listed.iter().find(|f| f.remote_id == id);
    row.unwrap_or_else(|| panic!("no {id}")).rights.delete
}

#[tokio::test]
async fn one_rename_takes_the_folder_and_the_ones_inside_into_trash() {
    let world = world(&["Clients", "Clients/Acme", "Clients2"]).await;
    mail(&world, "Clients/Acme");
    let answer = world.source().trash_folder("Clients").await.unwrap();
    let answer = answer.unwrap();
    assert_eq!(
        (&*answer.remote_id, &*answer.name, answer.parent.as_deref()),
        ("Trash/Clients", "Clients", Some("Trash"))
    );
    assert_eq!(
        paths(&world),
        ["Clients2", "Trash/Clients", "Trash/Clients/Acme"]
    );
    let mut s = world.imap.lock();
    assert_eq!(changes(&s.log).len(), 1, "{:?}", s.log);
    assert_eq!(s.uids("Trash/Clients/Acme"), [1]);
}

#[tokio::test]
async fn a_name_that_trash_has_gets_a_number() {
    let world = world(&["Clients", "Trash/clients", "Trash/Clients 2"]).await;
    let answer = world.source().trash_folder("Clients").await.unwrap();
    let answer = answer.unwrap();
    assert_eq!(
        (&*answer.remote_id, &*answer.name),
        ("Trash/Clients 3", "Clients 3")
    );
    let sent = world.imap.lock().logged("RENAME").len();
    assert_eq!(sent, 1);
}

/// The server did it, and its answer did not come.
#[tokio::test]
async fn a_lost_answer_is_no_error_and_no_second_rename() {
    let world = world(&["Clients", "Clients/Acme"]).await;
    world.imap.lock().cut_next("RENAME", 0);
    let source = world.source();
    let answer = source.trash_folder("Clients").await.unwrap().unwrap();
    assert_eq!(answer.remote_id, "Trash/Clients");
    let again = source.trash_folder("Trash/Clients").await.unwrap();
    assert_eq!(again.unwrap().remote_id, "Trash/Clients");
    assert_eq!(world.imap.lock().logged("RENAME").len(), 1);
}

#[tokio::test]
async fn a_server_without_folders_in_trash_refuses_and_changes_nothing() {
    for told in [false, true] {
        let world = world(&["Clients", "Clients/Acme"]).await;
        {
            let mut s = world.imap.lock();
            match told {
                true => s.mailbox("Trash").attributes.push("\\Noinferiors".into()),
                false => s.no_folders_in = Some("Trash".into()),
            }
        }
        reason(world.source().trash_folder("Clients").await);
        assert_eq!(paths(&world), ["Clients", "Clients/Acme"]);
        assert_eq!(world.imap.lock().logged("RENAME").len(), usize::from(!told));
    }
}

#[tokio::test]
async fn only_an_empty_folder_goes_for_good() {
    let world = world(&["Clients", "Clients/Acme"]).await;
    world.imap.lock().subscribed = vec!["Clients".into(), "Clients/Acme".into()];
    let source = world.source();
    reason(source.delete_folder("Clients").await);
    mail(&world, "Clients/Acme");
    reason(source.delete_folder("Clients/Acme").await);
    assert_eq!(changes(&world.imap.lock().log), [""; 0]);

    world.imap.lock().mailbox("Clients/Acme").messages.clear();
    source.delete_folder("Clients/Acme").await.unwrap();
    assert_eq!(paths(&world), ["Clients"]);
    source.delete_folder("Clients/Acme").await.unwrap();
    assert_eq!(world.imap.lock().logged("DELETE").len(), 1);
    source.delete_folder("Clients").await.unwrap();
    assert_eq!(world.imap.lock().subscribed, [""; 0]);
}

/// A place that holds no mail is not in the list of Hyperbox when its last folder is gone. Most
/// servers forget it then, and another device can have put a folder with mail there.
#[tokio::test]
async fn a_place_without_mail_goes_with_its_last_folder() {
    let world = world(&["Clients", "Clients/Acme"]).await;
    world.imap.lock().mailbox("Clients").attributes = vec!["\\Noselect".into()];
    let source = world.source();
    let place = "\u{1}Clients";
    reason(source.delete_folder(place).await);
    assert_eq!(changes(&world.imap.lock().log), [""; 0]);
    source.delete_folder("Clients/Acme").await.unwrap();
    source.delete_folder(place).await.unwrap();
    let listed = source.folders().await.unwrap();
    assert!(listed.iter().all(|f| f.remote_id != place));
    assert_eq!(world.imap.lock().logged("DELETE").len(), 1);
}

/// A parent without mail moves folder after folder, and the server stops after the first one.
#[tokio::test]
async fn half_of_a_delete_is_no_answer() {
    let world = world(&["Clients", "Clients/Acme", "Clients/Zen"]).await;
    mail(&world, "Clients/Acme");
    mail(&world, "Clients/Zen");
    {
        let mut s = world.imap.lock();
        s.fixed_parents = true;
        s.mailbox("Clients").attributes = vec!["\\Noselect".into()];
        s.fail_after("RENAME", 2, "NO [UNAVAILABLE] later");
    }
    let answer = world.source().trash_folder("\u{1}Clients").await;
    assert!(matches!(answer, Err(Error::Server { .. })), "{answer:?}");
    let s = world.imap.lock();
    let emails: usize = s.mailboxes.iter().map(|m| m.messages.len()).sum();
    assert_eq!(emails, 2);
}

/// Each count alone can be wrong: STATUS of a server is old, and mail comes after the EXAMINE.
#[tokio::test]
async fn mail_that_one_count_does_not_see_keeps_the_folder() {
    let world = world(&["Old", "New", "Plain"]).await;
    mail(&world, "Old");
    world.imap.lock().stale_status = vec![("Old".into(), 1, 0)];
    let source = world.source();
    reason(source.delete_folder("Old").await);

    let raw = message("late@example.com", "hello");
    world.imap.lock().before = Some((
        "STATUS".into(),
        Box::new(move |s| {
            s.append("New", &raw, DAY, &[]);
        }),
    ));
    reason(source.delete_folder("New").await);

    // Without a count from STATUS the second one comes from EXAMINE.
    world.imap.lock().status_partial = true;
    source.delete_folder("Plain").await.unwrap();
    assert_eq!(paths(&world), ["New", "Old"]);
}

/// No other command comes between the last count and the DELETE.
#[tokio::test]
async fn the_delete_follows_the_last_count_at_once() {
    let world = world(&["Clients"]).await;
    world.source().delete_folder("Clients").await.unwrap();
    let log = world.imap.lock().log.clone();
    let at = log.iter().position(|l| l.starts_with("DELETE")).unwrap();
    assert!(log[at - 1].starts_with("STATUS"), "{log:?}");
}

#[tokio::test]
async fn a_delete_without_an_answer_is_looked_up() {
    let world = world(&["Clients"]).await;
    world.imap.lock().cut_next("DELETE", 0);
    world.source().delete_folder("Clients").await.unwrap();
    assert_eq!(paths(&world), [""; 0]);

    add(&world, "Clients", 300);
    world.imap.lock().fail_next("DELETE", "NO [CANNOT] busy");
    reason(world.source().delete_folder("Clients").await);
    assert_eq!(paths(&world), ["Clients"]);
}

/// Proton Mail Bridge: a label is a mailbox below `Labels/`, and its emails are in a Folder too.
#[tokio::test]
async fn a_proton_label_goes_alone() {
    let world = world(&["Folders/Work", "Labels/Blue", "Labels/Red"]).await;
    {
        let mut s = world.imap.lock();
        s.no_folders_in = Some("Trash".into());
        let raw = message("m@example.com", "hello");
        let uid = s.append("Folders/Work", &raw, DAY, &[]);
        s.copy("Folders/Work", uid, "Labels/Blue");
        s.copy("Folders/Work", uid, "Labels/Red");
    }
    let source = world.source().with_folder_root("Folders/");
    let answer = source.trash_folder("Labels/Blue").await.unwrap();
    assert_eq!(answer, None::<RemoteFolder>);
    assert_eq!(paths(&world), ["Folders/Work", "Labels/Red"]);
    {
        let mut s = world.imap.lock();
        assert_eq!(changes(&s.log), s.logged("DELETE"));
        assert_eq!(s.logged("DELETE").len(), 1);
        assert_eq!(
            (s.uids("Folders/Work"), s.uids("Labels/Red")),
            (vec![1], vec![1])
        );
    }
    // A label is no empty Folder, and a Folder of Proton goes the way of the Folders.
    reason(source.delete_folder("Labels/Red").await);
    reason(source.trash_folder("Folders/Work").await);
    assert_eq!(paths(&world), ["Folders/Work", "Labels/Red"]);
    for place in ["\u{1}Folders", "\u{1}Labels"] {
        assert!(!can_delete(&source, place).await, "{place}");
    }
}

#[tokio::test]
async fn a_gmail_label_goes_with_the_labels_inside_and_no_email() {
    let tls = localhost();
    for cut in [false, true] {
        let imap = gmail_imap::start(&tls, &[]).await;
        {
            let mut s = imap.lock();
            s.add_mailbox("Work/Acme", &[], 300);
            s.add_mailbox("Work/Acme/2026", &[], 301);
            let raw = message("1@example.com", "one");
            let labels = ["\\Inbox", "Work", "Work/Acme", "Travel"];
            gmail_imap::add(&mut s, 1, 1, &raw, &[], &labels);
            let raw = message("2@example.com", "two");
            gmail_imap::add(&mut s, 2, 2, &raw, &[], &["Work/Acme/2026"]);
            if cut {
                s.cut_next("DELETE", 0);
            }
        }
        let settings = settings((imap.address, Mode::Tls), (closed_port(), Mode::Tls));
        let source = source(settings, password(PASSWORD), &tls).with_gmail_extensions();
        assert_eq!(source.trash_folder("Work").await.unwrap(), None);
        {
            let mut s = imap.lock();
            let left = s.mailboxes.iter().filter(|m| m.path.starts_with("Work"));
            assert_eq!(left.count(), 0);
            let deleted: Vec<String> = (s.logged("DELETE").iter())
                .map(|line| line["DELETE ".len()..].trim_matches('"').to_owned())
                .collect();
            assert_eq!(deleted, ["Work/Acme/2026", "Work/Acme", "Work"]);
            assert_eq!(changes(&s.log), s.logged("DELETE"));
            assert_eq!(s.uids(gmail_imap::ALL).len(), 2);
            assert_eq!(s.uids("INBOX").len(), 1);
            assert_eq!(s.uids("Travel").len(), 1);
        }
        let gone = source.trash_folder("Work").await;
        assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    }
}

/// An account of Gmail that Hyperbox reads as a plain server: its labels look like folders.
#[tokio::test]
async fn labels_that_look_like_folders_and_folders_of_others_stay() {
    let tls = localhost();
    let imap = gmail_imap::start(&tls, &[]).await;
    let settings = settings((imap.address, Mode::Tls), (closed_port(), Mode::Tls));
    let plain = source(settings, password(PASSWORD), &tls);
    assert!(!can_delete(&plain, "Work").await);
    reason(plain.trash_folder("Work").await);
    assert_eq!(changes(&imap.lock().log), [""; 0]);

    let world = world(&["Clients", "Shared/Team"]).await;
    {
        let mut s = world.imap.lock();
        s.capabilities.push("NAMESPACE".into());
        s.namespace = r#"(("" "/")) NIL (("Shared/" "/"))"#.into();
    }
    let source = world.source();
    assert!(can_delete(&source, "Clients").await);
    assert!(!can_delete(&source, "Shared/Team").await);
    reason(source.trash_folder("Shared/Team").await);
    reason(source.delete_folder("Shared/Team").await);
    assert_eq!(changes(&world.imap.lock().log), [""; 0]);
}
