//! The move of a Folder: the same RENAME as for a new name (`rename.rs`), to another parent.

use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::MailSource;
use hyperbox_core::new_folder::{Change, EXISTS};

use crate::imap::World;
use crate::rename::{PLAIN, asked, closed_parent, moved, pairs, paths, reason, world};

#[tokio::test]
async fn one_command_takes_the_folders_inside_along_and_no_other() {
    let world = world().await;
    let source = world.source();
    let into = source.move_folder("Clients", Some("Clients2")).await;
    let into = into.unwrap();
    assert_eq!(
        (&*into.remote_id, &*into.name, into.parent.as_deref()),
        ("Clients2/Clients", "Clients", Some("Clients2"))
    );
    assert_eq!(
        paths(&world),
        [
            "Clients2/Clients",
            "Clients2/Clients/Acme",
            "Clients2/Clients/Acme/2026",
            "Clients2",
            "Old",
            "Old/Clients"
        ]
    );
    let before = ["Clients", "Clients/Acme", "Clients2", "Old/Clients"];
    let change = Change::Parent(Some("Clients2"));
    assert_eq!(
        moved(&world, &before, "Clients", change).await,
        pairs(&[
            ("Clients", "Clients2/Clients"),
            ("Clients/Acme", "Clients2/Clients/Acme"),
        ])
    );
    let top = source.move_folder("Clients2/Clients/Acme", None).await;
    let top = top.unwrap();
    assert_eq!((&*top.remote_id, top.parent), ("Acme", None));
    assert_eq!(asked(&world), 2);
}

#[tokio::test]
async fn what_cannot_move_is_refused_before_the_command() {
    let world = world().await;
    world
        .imap
        .lock()
        .add_mailbox("Flat", &["\\Noinferiors"], 300);
    let source = world.source();
    let listed = source.folders().await.unwrap();
    let flat = listed.iter().find(|f| f.name == "Flat").unwrap();
    assert!(!flat.rights.add_folder);
    for (folder, parent) in [
        ("Clients", Some("Flat")),
        ("Clients", Some("Clients/Acme")),
        ("Clients", Some("Gone")),
        ("INBOX", Some("Clients")),
        ("Sent", Some("Clients")),
    ] {
        reason(source.move_folder(folder, parent).await);
    }
    for (folder, parent) in [("Clients", Some("Old")), ("Old/Clients", None)] {
        assert_eq!(reason(source.move_folder(folder, parent).await), EXISTS);
    }
    let gone = source.move_folder("Gone", Some("Clients")).await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    let there = source.move_folder("Clients/Acme", Some("Clients")).await;
    assert_eq!(there.unwrap().remote_id, "Clients/Acme");
    source.move_folder("Clients", None).await.unwrap();
    assert_eq!(asked(&world), 0);
}

#[tokio::test]
async fn a_name_stays_as_the_server_wrote_it() {
    for name in [
        "Entw&APw-rfe &- &ZeVnLA-",
        r#"say "hi" \ 100% *"#,
        "a b",
        "v1.2",
    ] {
        let world = world().await;
        let (old, new) = (format!("Clients/{name}"), format!("Old/{name}"));
        {
            let mut s = world.imap.lock();
            s.add_mailbox(&old, &[], 300);
            s.add_mailbox(&format!("{old}/Inside"), &[], 301);
        }
        let source = world.source();
        let before = source.folders().await.unwrap();
        let before = before.iter().find(|f| f.remote_id == old).expect(name);
        let answer = source.move_folder(&old, Some("Old")).await.unwrap();
        assert_eq!((&answer.remote_id, &answer.name), (&new, &before.name));
        assert!(paths(&world).contains(&format!("{new}/Inside")));
        let listed = source.folders().await.unwrap();
        assert!(listed.contains(&answer), "{answer:?}");
    }
}

/// The folders of the person are inside the Inbox: that is their top level.
#[tokio::test]
async fn the_top_level_can_be_inside_the_inbox() {
    let world = World::new(&["UIDPLUS", "MOVE", "NAMESPACE"]).await;
    {
        let mut s = world.imap.lock();
        s.mailboxes.truncate(1);
        for path in ["INBOX.Clients", "INBOX.Clients.Acme", "INBOX.Clients/x"] {
            s.add_mailbox(path, &[], 200);
        }
        s.delimiters = vec![(String::new(), Some('.'))];
        s.namespace = r#"(("INBOX." ".")) NIL NIL"#.into();
    }
    let source = world.source();
    for parent in [None, Some("INBOX")] {
        let top = source.move_folder("INBOX.Clients.Acme", parent).await;
        let top = top.unwrap();
        assert_eq!(
            (&*top.remote_id, top.parent.as_deref()),
            ("INBOX.Acme", parent)
        );
        // It is there already.
        let again = source.move_folder("INBOX.Acme", parent).await.unwrap();
        assert_eq!(again.parent.as_deref(), parent);
        let back = source.move_folder("INBOX.Acme", Some("INBOX.Clients"));
        assert_eq!(back.await.unwrap().remote_id, "INBOX.Clients.Acme");
    }
    assert_eq!(asked(&world), 4);
    assert!(paths(&world).contains(&"INBOX.Clients/x".into()));
}

/// The folders inside would get a name with the sign of the old place in it.
#[tokio::test]
async fn a_place_with_another_delimiter_is_refused() {
    let world = World::new(&["UIDPLUS", "MOVE", "NAMESPACE"]).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("Clients", &[], 200);
        s.add_mailbox("Clients/Acme", &[], 201);
        s.add_mailbox("Shared.Team", &[], 202);
        s.delimiters = vec![("Shared".into(), Some('.'))];
        s.namespace = r#"(("" "/")) NIL (("Shared." "."))"#.into();
    }
    let source = world.source();
    reason(source.move_folder("Clients", Some("Shared.Team")).await);
    assert_eq!(asked(&world), 0);
}

#[tokio::test]
async fn a_refusal_keeps_the_place() {
    for (answer, later) in [
        ("NO [CANNOT] not there", false),
        ("NO no folder inside", false),
        ("NO [INUSE] it is open", true),
        ("NO [LIMIT] too fast", true),
        ("NO [UNAVAILABLE] later", true),
        ("NO [SERVERBUG] oh", true),
    ] {
        let world = world().await;
        world.imap.lock().fail_next("RENAME", answer);
        let source = world.source();
        let result = source.move_folder("Clients", Some("Clients2")).await;
        let waits = matches!(result, Err(Error::Server { .. }));
        let refused = matches!(result, Err(Error::Rejected(_)));
        assert_eq!((waits, refused), (later, !later), "{answer}: {result:?}");
        let change = Change::Parent(Some("Clients2"));
        assert!(
            moved(&world, &["Clients"], "Clients", change)
                .await
                .is_empty()
        );
        let result = source.move_folder("Clients", Some("Clients2")).await;
        assert_eq!(result.unwrap().remote_id, "Clients2/Clients");
    }
}

#[tokio::test]
async fn a_lost_answer_looks_at_the_list_before_a_second_try() {
    let world = world().await;
    world.imap.lock().cut_next("RENAME", 0);
    let source = world.source();
    let answer = source.move_folder("Clients", Some("Clients2")).await;
    assert_eq!(answer.unwrap().parent.as_deref(), Some("Clients2"));
    assert_eq!(asked(&world), 1);

    // The server did it, and then nobody can ask: the old place means "call again".
    let world = crate::rename::world().await;
    {
        let mut s = world.imap.lock();
        s.cut_next("RENAME", 0);
        // The tree and the delimiter of the two places come before the rename.
        s.fail_after("LIST", 3, "* BYE");
    }
    let source = world.source();
    for parent in [None, Some("Clients2")] {
        let answer = source.move_folder("Clients", Some("Clients2")).await;
        assert_eq!(answer.unwrap().parent.as_deref(), parent);
    }
    assert_eq!(asked(&world), 1);
}

#[tokio::test]
async fn the_subscriptions_follow_also_after_a_cut() {
    for cut in [false, true] {
        let world = world().await;
        {
            let mut s = world.imap.lock();
            s.subscribed = ["INBOX", "Clients", "Clients/Acme", "Clients2"]
                .map(String::from)
                .to_vec();
            if cut {
                s.fail_next("SUBSCRIBE", "* BYE");
            }
        }
        let source = world.source();
        let mut answer = source.move_folder("Clients", Some("Clients2")).await;
        if cut {
            assert_eq!(answer.unwrap().parent, None, "not finished");
            answer = source.move_folder("Clients", Some("Clients2")).await;
        }
        let answer = answer.unwrap();
        assert_eq!(
            (answer.parent.as_deref(), answer.hidden),
            (Some("Clients2"), false)
        );
        let mut subscribed = world.imap.lock().subscribed.clone();
        subscribed.sort();
        assert_eq!(
            subscribed,
            [
                "Clients2",
                "Clients2/Clients",
                "Clients2/Clients/Acme",
                "INBOX"
            ]
        );
    }
}

#[tokio::test]
async fn a_parent_without_mail_moves_through_the_folders_inside() {
    let world = closed_parent().await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("Old", &[], 210);
        s.fail_after("RENAME", 2, "NO [INUSE] it is open");
    }
    let source = world.source();
    let before = ["\u{1}Clients", "Clients/A", "Clients/B", "Clients/B/C"];
    let change = Change::Parent(Some("Old"));
    let half = source.move_folder("\u{1}Clients", Some("Old")).await;
    assert_eq!(half.unwrap().parent, None, "not finished");
    assert_eq!(
        moved(&world, &before, "\u{1}Clients", change).await,
        pairs(&[("Clients/A", "Old/Clients/A")])
    );
    let all = source.move_folder("\u{1}Clients", Some("Old")).await;
    let all = all.unwrap();
    assert_eq!(
        (&*all.remote_id, all.parent.as_deref(), all.holds_mail),
        ("\u{1}Old/Clients", Some("Old"), false)
    );
    assert_eq!(
        moved(&world, &before, "\u{1}Clients", change).await.len(),
        4
    );
}

#[tokio::test]
async fn proton_moves_folders_in_their_one_place_and_no_label() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        for (path, attributes) in [
            ("Folders", &["\\Noselect"][..]),
            ("Folders/Work", &[]),
            ("Folders/Work/2026", &[]),
            ("Folders/Travel", &[]),
            ("Labels", &["\\Noselect"]),
            ("Labels/Red", &[]),
            ("Labels/Blue", &[]),
        ] {
            s.add_mailbox(path, attributes, 200);
        }
    }
    let source = world.source().with_folder_root("Folders/");
    for (folder, parent) in [
        ("Labels/Red", None),
        ("Labels/Red", Some("Labels/Blue")),
        ("Labels/Red", Some("Folders/Work")),
        ("Folders/Work", Some("Labels/Red")),
        ("Folders/Work", Some("\u{1}Labels")),
        ("\u{1}Folders", Some("Archive")),
    ] {
        let answer = source.move_folder(folder, parent).await;
        assert!(answer.is_err(), "{folder} {parent:?}: {answer:?}");
    }
    assert_eq!(asked(&world), 0);
    let into = source.move_folder("Folders/Work", Some("Folders/Travel"));
    assert_eq!(into.await.unwrap().remote_id, "Folders/Travel/Work");
    for parent in [Some("\u{1}Folders"), None] {
        let top = source.move_folder("Folders/Travel/Work", parent).await;
        let top = top.unwrap();
        assert_eq!(
            (&*top.remote_id, top.parent.as_deref()),
            ("Folders/Work", parent)
        );
        let back = source.move_folder("Folders/Work", Some("Folders/Travel"));
        back.await.unwrap();
    }
    assert!(paths(&world).contains(&"Folders/Travel/Work/2026".into()));
}
