//! The rename of a Folder: one RENAME, the Folders inside, the subscriptions, and a second call
//! after a cut.

use hyperbox_core::contract::source::{Change, MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::Change as PathChange;
use hyperbox_imap::{new_cursor, new_ids};

use crate::imap::World;

pub(crate) const PLAIN: &[&str] = &["UIDPLUS", "MOVE"];

/// "Clients" with two Folders inside, "Clients2" and "Old/Clients", next to the special ones.
pub(crate) async fn world() -> World {
    let world = World::new(PLAIN).await;
    let mut s = world.imap.lock();
    for (n, path) in [
        "Clients",
        "Clients/Acme",
        "Clients/Acme/2026",
        "Clients2",
        "Old",
        "Old/Clients",
    ]
    .into_iter()
    .enumerate()
    {
        s.add_mailbox(path, &[], 200 + n as u32);
    }
    drop(s);
    world
}

/// "Clients" is no mailbox and the server does not rename it. `A`, `B` and `B/C` are inside.
pub(crate) async fn closed_parent() -> World {
    let world = World::new(PLAIN).await;
    let mut s = world.imap.lock();
    s.fixed_parents = true;
    s.add_mailbox("Clients", &["\\Noselect"], 200);
    for (n, path) in ["Clients/A", "Clients/B", "Clients/B/C"]
        .into_iter()
        .enumerate()
    {
        s.add_mailbox(path, &[], 201 + n as u32);
    }
    drop(s);
    world
}

pub(crate) fn paths(world: &World) -> Vec<String> {
    let s = world.imap.lock();
    let own = s.mailboxes.iter().filter(|m| m.uidvalidity >= 200);
    own.map(|m| m.path.clone()).collect()
}

pub(crate) fn asked(world: &World) -> usize {
    world.imap.lock().logged("RENAME").len()
}

pub(crate) fn reason(result: Result<RemoteFolder>) -> String {
    match result {
        Err(Error::Rejected(reason)) => reason,
        other => panic!("{other:?}"),
    }
}

/// What the server moved, of the Folders in its list before.
pub(crate) async fn moved(
    world: &World,
    before: &[&str],
    folder: &str,
    change: PathChange<'_>,
) -> Vec<(String, String)> {
    let before: Vec<String> = before.iter().map(|id| (*id).to_owned()).collect();
    let moved = world.source().moved_folders(&before, folder, change).await;
    moved.unwrap()
}

pub(crate) fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let pair = |(old, new): &(&str, &str)| ((*old).to_owned(), (*new).to_owned());
    pairs.iter().map(pair).collect()
}

#[tokio::test]
async fn one_command_takes_the_folders_inside_along_and_no_other() {
    let world = world().await;
    let before = [
        "Clients",
        "Clients/Acme",
        "Clients/Acme/2026",
        "Clients2",
        "Old/Clients",
    ];
    let answer = world.source().rename_folder("Clients", "Customers").await;
    let answer = answer.unwrap();
    assert_eq!(
        (&*answer.remote_id, &*answer.name),
        ("Customers", "Customers")
    );
    assert_eq!(
        paths(&world),
        [
            "Customers",
            "Customers/Acme",
            "Customers/Acme/2026",
            "Clients2",
            "Old",
            "Old/Clients"
        ]
    );
    assert_eq!(asked(&world), 1);
    assert_eq!(
        moved(&world, &before, "Clients", PathChange::Name("Customers")).await,
        pairs(&[
            ("Clients", "Customers"),
            ("Clients/Acme", "Customers/Acme"),
            ("Clients/Acme/2026", "Customers/Acme/2026"),
        ])
    );
    let inside = world
        .source()
        .rename_folder("Old/Clients", "Archive 1")
        .await;
    assert_eq!(inside.unwrap().parent.as_deref(), Some("Old"));
}

#[tokio::test]
async fn a_name_with_any_character_reaches_the_server_as_a_name() {
    for name in ["Entwürfe & 日本", r#"say "hi" \ 100% *"#, "a b", "clients"] {
        let world = world().await;
        let answer = world.source().rename_folder("Clients", name).await.unwrap();
        assert_eq!(answer.name, name);
        let listed = world.source().folders().await.unwrap();
        let row = listed.iter().find(|f| f.name == name).expect(name);
        assert_eq!(row, &answer);
        assert_eq!(asked(&world), 1);
        assert_eq!(listed.iter().filter(|f| f.name == "Acme").count(), 1);
    }
}

#[tokio::test]
async fn the_delimiter_of_the_server_ends_a_level() {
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
    assert!(reason(source.rename_folder("INBOX.Clients", "v1.2").await).contains("“.”"));
    let answer = source.rename_folder("INBOX.Clients", "A/B").await.unwrap();
    assert_eq!(answer.remote_id, "INBOX.A/B");
    assert_eq!(
        paths(&world),
        ["INBOX.A/B", "INBOX.A/B.Acme", "INBOX.Clients/x"]
    );
}

#[tokio::test]
async fn what_cannot_change_is_refused_before_the_command() {
    let world = world().await;
    let source = world.source();
    for taken in ["Clients2", "CLIENTS2", "inbox"] {
        assert!(reason(source.rename_folder("Clients", taken).await).contains("exists already"));
    }
    reason(source.rename_folder("INBOX", "Mail").await);
    reason(source.rename_folder("Sent", "Mail").await);
    assert!(reason(source.rename_folder("Clients", "a/b").await).contains("“/”"));
    let gone = source.rename_folder("Gone", "New").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    source.rename_folder("Clients", "Clients").await.unwrap();
    assert_eq!(asked(&world), 0);

    let world = World::new(&["UIDPLUS", "MOVE", "ACL"]).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("Team", &[], 200);
        s.rights = vec![("Team".into(), "lrswi".into())];
    }
    reason(world.source().rename_folder("Team", "New").await);
    assert_eq!(asked(&world), 0);
}

#[tokio::test]
async fn a_refusal_keeps_the_old_name() {
    for (answer, later) in [
        ("NO [CANNOT] not this one", false),
        ("NO [INUSE] it is open", true),
        ("NO [LIMIT] too fast", true),
    ] {
        let world = world().await;
        world.imap.lock().fail_next("RENAME", answer);
        let result = world.source().rename_folder("Clients", "New").await;
        assert_eq!(
            matches!(result, Err(Error::Server { .. })),
            later,
            "{result:?}"
        );
        assert!(result.is_err());
        assert!(paths(&world).contains(&"Clients".into()));
        assert!(
            moved(&world, &["Clients"], "Clients", PathChange::Name("New"))
                .await
                .is_empty()
        );
        world
            .source()
            .rename_folder("Clients", "New")
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_lost_answer_looks_at_the_list_before_a_second_try() {
    for bytes in [0, 5] {
        let world = world().await;
        world.imap.lock().cut_next("RENAME", bytes);
        let answer = world
            .source()
            .rename_folder("Clients", "New")
            .await
            .unwrap();
        assert_eq!(answer.name, "New");
        assert_eq!(asked(&world), 1);
    }
    // The server did it, and then nobody can ask: the old name means "call again".
    let world = world().await;
    {
        let mut s = world.imap.lock();
        s.cut_next("RENAME", 0);
        // The tree and the delimiter come before the rename.
        s.fail_after("LIST", 2, "* BYE");
    }
    let source = world.source();
    assert_eq!(
        source.rename_folder("Clients", "New").await.unwrap().name,
        "Clients"
    );
    assert_eq!(
        source.rename_folder("Clients", "New").await.unwrap().name,
        "New"
    );
    assert_eq!(asked(&world), 1);
}

#[tokio::test]
async fn the_subscriptions_follow_and_a_hidden_folder_stays_hidden() {
    for server_does_it in [false, true] {
        let world = world().await;
        {
            let mut s = world.imap.lock();
            s.subscribed = [
                "INBOX",
                "Clients",
                "Clients/Acme/2026",
                "Clients2",
                "New/Acme",
            ]
            .map(String::from)
            .to_vec();
            s.renames_subscriptions = server_does_it;
        }
        let source = world.source();
        let answer = source.rename_folder("Clients", "New").await.unwrap();
        assert!(!answer.hidden);
        let mut subscribed = world.imap.lock().subscribed.clone();
        subscribed.sort();
        assert_eq!(subscribed, ["Clients2", "INBOX", "New", "New/Acme/2026"]);
        let listed = source.folders().await.unwrap();
        let hidden: Vec<_> = listed
            .iter()
            .filter(|f| f.hidden)
            .map(|f| &*f.remote_id)
            .collect();
        assert_eq!(hidden, ["New/Acme", "Old", "Old/Clients"]);
        let answer = source.rename_folder("New/Acme", "Beta").await.unwrap();
        assert!(answer.hidden);
    }
}

#[tokio::test]
async fn a_cut_before_the_subscriptions_is_finished_by_the_next_call() {
    let world = world().await;
    {
        let mut s = world.imap.lock();
        s.subscribed = vec!["INBOX".into(), "Clients".into(), "Clients/Acme".into()];
        s.fail_next("SUBSCRIBE", "* BYE");
    }
    let source = world.source();
    assert_eq!(
        source.rename_folder("Clients", "New").await.unwrap().name,
        "Clients"
    );
    let answer = source.rename_folder("Clients", "New").await.unwrap();
    assert_eq!((&*answer.name, answer.hidden), ("New", false));
    let mut subscribed = world.imap.lock().subscribed.clone();
    subscribed.sort();
    assert_eq!(subscribed, ["INBOX", "New", "New/Acme"]);
}

#[tokio::test]
async fn a_parent_without_mail_changes_through_the_folders_inside() {
    let world = closed_parent().await;
    let answer = world.source().rename_folder("\u{1}Clients", "New").await;
    let answer = answer.unwrap();
    assert_eq!((&*answer.remote_id, answer.holds_mail), ("\u{1}New", false));
    assert_eq!(paths(&world), ["Clients", "New/A", "New/B", "New/B/C"]);
    let before = ["\u{1}Clients", "Clients/A", "Clients/B", "Clients/B/C"];
    assert_eq!(
        moved(&world, &before, "\u{1}Clients", PathChange::Name("New")).await,
        pairs(&[
            ("\u{1}Clients", "\u{1}New"),
            ("Clients/A", "New/A"),
            ("Clients/B", "New/B"),
            ("Clients/B/C", "New/B/C"),
        ])
    );
}

#[tokio::test]
async fn a_refusal_inside_puts_the_others_back() {
    let world = closed_parent().await;
    world
        .imap
        .lock()
        .fail_after("RENAME", 2, "NO [CANNOT] not this one");
    let result = world.source().rename_folder("\u{1}Clients", "New").await;
    assert!(reason(result).contains("not this one"));
    assert_eq!(
        paths(&world),
        ["Clients", "Clients/A", "Clients/B", "Clients/B/C"]
    );
}

#[tokio::test]
async fn a_cut_inside_goes_on_with_the_next_call() {
    let world = closed_parent().await;
    world
        .imap
        .lock()
        .fail_after("RENAME", 2, "NO [INUSE] it is open");
    let source = world.source();
    let answer = source.rename_folder("\u{1}Clients", "New").await.unwrap();
    assert_eq!(answer.name, "Clients");
    let before = ["\u{1}Clients", "Clients/A", "Clients/B"];
    assert_eq!(
        moved(&world, &before, "\u{1}Clients", PathChange::Name("New")).await,
        pairs(&[("Clients/A", "New/A")])
    );
    let answer = source.rename_folder("\u{1}Clients", "New").await.unwrap();
    assert_eq!(answer.name, "New");
    assert_eq!(paths(&world), ["Clients", "New/A", "New/B", "New/B/C"]);
}

/// The paths of a team are not the person's: one refusal is the end.
#[tokio::test]
async fn a_shared_place_is_not_renamed_piece_by_piece() {
    let world = World::new(&["UIDPLUS", "MOVE", "NAMESPACE"]).await;
    {
        let mut s = world.imap.lock();
        s.fixed_parents = true;
        s.add_mailbox("Shared", &["\\Noselect"], 200);
        s.add_mailbox("Shared/Team", &[], 201);
        s.namespace = r#"(("" "/")) NIL (("Shared/" "/"))"#.into();
    }
    reason(world.source().rename_folder("\u{1}Shared", "New").await);
    assert_eq!(asked(&world), 1);
    assert_eq!(paths(&world), ["Shared", "Shared/Team"]);
}

#[tokio::test]
async fn proton_renames_folders_and_labels_and_not_their_places() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        for (path, attributes) in [
            ("Folders", &["\\Noselect"][..]),
            ("Folders/Work", &[]),
            ("Labels", &["\\Noselect"]),
            ("Labels/Red", &[]),
        ] {
            s.add_mailbox(path, attributes, 200);
        }
    }
    let source = world.source().with_folder_root("Folders/");
    for place in ["\u{1}Folders", "\u{1}Labels"] {
        reason(source.rename_folder(place, "New").await);
    }
    let folder = source.rename_folder("Folders/Work", "New").await.unwrap();
    let label = source.rename_folder("Labels/Red", "Blue").await.unwrap();
    assert_eq!(
        (&*folder.remote_id, &*label.remote_id),
        ("Folders/New", "Labels/Blue")
    );
}

/// All mail of "Clients" and of the Folders inside, with the copies of one email in two Folders.
#[tokio::test]
async fn the_sync_after_it_reads_no_mail_again() {
    for uidvalidity in [None, Some(777)] {
        let world = world().await;
        let mail = |n: u32| format!("Message-ID: <m{n}@example.com>\nSubject: {n}\n\nhello\n");
        {
            let mut s = world.imap.lock();
            let date = "01-Jan-2026 10:00:00 +0000";
            for (path, n) in [
                ("Clients", 1),
                ("Clients", 2),
                ("Clients/Acme", 3),
                ("Clients2", 4),
                ("Clients2", 1),
            ] {
                s.append(path, &mail(n), date, &[]);
            }
            s.renamed_uidvalidity = uidvalidity;
        }
        let source = world.source().with_window(90_000);
        let mut page = source.sync(None, 500).await.unwrap();
        while page.more {
            page = source.sync(Some(&page.cursor), 500).await.unwrap();
        }
        source.rename_folder("Clients", "New").await.unwrap();
        let folders = moved(
            &world,
            &["Clients", "Clients/Acme", "Clients2"],
            "Clients",
            PathChange::Name("New"),
        )
        .await;
        let cursor = new_cursor(&page.cursor, &folders).unwrap();
        world.imap.lock().log.clear();
        let (mut changes, mut more, mut cursor) = (Vec::new(), true, cursor);
        while more {
            let page = source.sync(Some(&cursor), 500).await.unwrap();
            changes.extend(page.changes);
            (more, cursor) = (page.more, page.cursor);
        }
        let fetches = world.imap.lock().logged("UID FETCH");
        let headers = fetches.iter().filter(|l| l.contains("HEADER")).count();
        if uidvalidity.is_none() {
            assert_eq!((changes.len(), headers), (0, 0), "{changes:?}");
            continue;
        }
        // The server gave the mailboxes new numbers: their mail comes again, and the old ids go.
        let deleted: Vec<&str> = (changes.iter())
            .filter_map(|c| match c {
                Change::Deleted { remote_id } => Some(remote_id.as_str()),
                _ => None,
            })
            .collect();
        for id in ["New/200:2", "New/Acme/201:1"] {
            assert!(deleted.contains(&id), "{id} in {changes:?}");
        }
        assert!(!deleted.iter().any(|id| id.starts_with("Clients2/")));
    }
}

#[test]
fn the_ids_change_by_the_whole_path() {
    let folders = pairs(&[
        ("Clients", "New"),
        ("New", "Clients"),
        ("Clients/A", "New/A"),
    ]);
    let ids = [
        "Clients/5:1",
        "Clients/A/6:2",
        "Clients2/5:1",
        "Old/Clients/5:1",
        "New/5:1",
        "gm:12",
    ];
    assert_eq!(
        new_ids(ids, &folders),
        pairs(&[
            ("Clients/5:1", "New/5:1"),
            ("Clients/A/6:2", "New/A/6:2"),
            ("New/5:1", "Clients/5:1"),
        ])
    );
}
