//! The folders of an Outlook account in the engine: the real client on the fake Graph.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::gmail::FakeToken;
use hyperbox_conformance::graph::{Fault, Seen};
use hyperbox_conformance::graph_mail::{
    FakeFolder, FakeGraphMail, INBOX, TOKEN, TRASH, personal_folders,
};
use hyperbox_conformance::mail::Fake;
use hyperbox_core::contract::model::{
    Account, CredentialRef, FlagChanges, Folder, GrantId, MailBackend, ProfileId, ServiceConfig,
    SubmitBackend,
};
use hyperbox_core::contract::query::{FolderRef, Query, State, Term};
use hyperbox_core::contract::session::Session;
use hyperbox_core::folder_path::Paths;
use hyperbox_graph::{GraphMail, MailboxLimit};
use hyperbox_sync::{DEFAULT_POLL, Event};

/// The days of mail on this computer. Older mail is only on the server.
const WINDOW: u32 = 30;

/// The mailbox of [`personal_folders`] with one email in each "2026", in the Inbox and in the
/// calendar, and an engine that synced it.
async fn synced() -> (Setup, FakeGraphMail) {
    let server = FakeGraphMail::start().await;
    server.state().folders = personal_folders();
    server.state().folder_page = 100;
    let received = jiff::Timestamp::now().to_string();
    for (folder, id) in [
        (INBOX, "in"),
        ("f-travel-2026", "travel"),
        ("f-work-2026", "work"),
        ("f-calendar", "event"),
    ] {
        server.deliver(folder, id, &format!("Mail {id}"), &received);
    }
    let oauth = CredentialRef::OAuth {
        grant: GrantId::Mail,
    };
    let account = Account {
        profile: ProfileId::Microsoft,
        mail: ServiceConfig::new(MailBackend::Graph, oauth.clone()),
        submit: ServiceConfig::new(SubmitBackend::Graph, oauth),
        ..imap_account()
    };
    let t = setup(account, Fake::new(Vec::new())).await;
    let limit = MailboxLimit::new();
    let source = GraphMail::routed(FakeToken::new(TOKEN), &server.uri(), &limit).unwrap();
    let source = source.with_window(WINDOW);
    t.engine
        .start(t.account, Session::single(Arc::new(source)), DEFAULT_POLL)
        .unwrap();
    until(&t, "the first sync", async || {
        mail_in(&t, "INBOX/Travel/2026").await.len() == 1
            && mail_in(&t, "Work/2026").await.len() == 1
            && t.cursor().await.is_some()
    })
    .await;
    (t, server)
}

/// The server is a real one on this computer, so the time here is real too.
async fn until(t: &Setup, what: &str, ready: impl AsyncFn() -> bool) {
    for _ in 0..400 {
        if ready().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what} did not come: {:?}", paths(t).await);
}

async fn folders(t: &Setup) -> Vec<Folder> {
    let account = t.account;
    t.engine.read(move |s| s.folders(account)).await.unwrap()
}

async fn paths(t: &Setup) -> Vec<String> {
    let folders = folders(t).await;
    let all = Paths::new(&folders);
    folders.iter().map(|f| all.of(f)).collect()
}

/// The subjects that a search in the folder with this path finds.
async fn mail_in(t: &Setup, path: &str) -> Vec<String> {
    let query = Query::default().and(Term::In(FolderRef::Name(path.into())));
    let threads = t.threads(query).await;
    threads.into_iter().map(|row| row.subject).collect()
}

#[tokio::test]
async fn a_search_in_a_folder_takes_its_path_and_mail_outside_the_list_is_not_there() {
    let (t, _server) = synced().await;
    assert_eq!(mail_in(&t, "INBOX/Travel/2026").await, ["Mail travel"]);
    assert_eq!(mail_in(&t, "Work/2026").await, ["Mail work"]);
    assert_eq!(
        mail_in(&t, "2026").await.len(),
        2,
        "both have this own name"
    );
    assert_eq!(t.threads(Query::default()).await.len(), 3);
    assert!(!paths(&t).await.contains(&"Calendar".to_string()));
}

#[tokio::test]
async fn a_new_parent_keeps_the_folder_and_its_mail() {
    let (t, server) = synced().await;
    let id = |folders: Vec<Folder>| {
        let mut of = folders
            .into_iter()
            .filter(|f| f.remote_id == "f-travel-2026");
        of.next().unwrap().id
    };
    let before = id(folders(&t).await);
    {
        let mut state = server.state();
        let folder = state.folders.iter_mut().find(|f| f.id == "f-travel-2026");
        folder.unwrap().parent = Some("f-mailspring".into());
    }
    t.engine.wake(t.account);
    until(&t, "the new parent", async || {
        paths(&t).await.contains(&"Mailspring/2026".to_string())
    })
    .await;
    assert_eq!(id(folders(&t).await), before);
    assert_eq!(mail_in(&t, "Mailspring/2026").await, ["Mail travel"]);
}

/// Another program moves a message to the Inbox and deletes its folder with the rest.
#[tokio::test]
async fn a_folder_that_is_deleted_goes_with_its_mail_but_not_what_moved_away() {
    let (mut t, server) = synced().await;
    let received = jiff::Timestamp::now().to_string();
    server.deliver("f-travel-2026", "stays", "Mail stays", &received);
    t.engine.wake(t.account);
    until(&t, "the second message", async || {
        mail_in(&t, "INBOX/Travel/2026").await.len() == 2
    })
    .await;
    t.events();

    server.move_to("travel", INBOX);
    server.delete_folder("f-travel-2026");
    let subjects = async || {
        let rows = t.threads(Query::default()).await.into_iter();
        let mut subjects: Vec<String> = rows.map(|row| row.subject).collect();
        subjects.sort();
        subjects
    };
    let left = ["Mail in", "Mail travel", "Mail work"];
    until(&t, "the end of the folder", async || {
        t.engine.wake(t.account);
        tokio::time::sleep(Duration::from_millis(300)).await;
        subjects().await == left
    })
    .await;
    let new = |e: &Event| matches!(e, Event::NewMail { .. });
    assert!(!t.events().iter().any(new));

    // The folder comes back with its mail.
    let folder = FakeFolder::new("f-travel-2026", "2026", Some("f-travel"));
    server.state().folders.push(folder);
    server.deliver("f-travel-2026", "stays", "Mail stays", &received);
    t.engine.wake(t.account);
    until(&t, "the folder again", async || {
        mail_in(&t, "INBOX/Travel/2026").await == ["Mail stays"]
    })
    .await;
}

async fn move_folder(t: &Setup, id: &str, parent: Option<&str>) {
    let all = folders(t).await;
    let of = |id: &str| all.iter().find(|f| f.remote_id == id).unwrap().id;
    let parent = parent.map(of);
    let moved = t.engine.move_folder(t.account, of(id), parent).await;
    moved.unwrap();
}

/// The requests that moved a folder.
fn moves(seen: &[Seen]) -> usize {
    let is_move = |s: &&Seen| s.method == "POST" && s.path.contains("/mailFolders/");
    seen.iter().filter(is_move).count()
}

#[tokio::test]
async fn a_moved_folder_downloads_no_mail_again() {
    let (t, server) = synced().await;
    let received = jiff::Timestamp::now().to_string();
    for n in 0..3 {
        let inside = FakeFolder::new(&format!("f-in-{n}"), &format!("In {n}"), Some("f-travel"));
        server.state().folders.push(inside.of_class("IPF.Note"));
    }
    let tree = ["f-travel", "f-in-0", "f-in-1", "f-in-2"];
    for n in 0..5_000 {
        server.deliver(
            tree[n % 4],
            &format!("m{n}"),
            &format!("Old {n}"),
            &received,
        );
    }
    t.engine.wake(t.account);
    until(&t, "the mail", async || {
        stored(&t.engine, t.account).await.len() == 5_003
    })
    .await;
    sync_ended(&t, &server).await;
    let before = (folders(&t).await, stored(&t.engine, t.account).await);
    server.take_seen();

    move_folder(&t, "f-travel", Some("f-work")).await;
    assert!(paths(&t).await.contains(&"Work/Travel/In 2".to_string()));
    until(&t, "the move", async || {
        let state = server.state();
        let travel = state.folders.iter().find(|f| f.id == "f-travel");
        travel.unwrap().parent.as_deref() == Some("f-work")
    })
    .await;
    sync_ended(&t, &server).await;
    let seen = server.take_seen();
    assert_eq!(moves(&seen), 1);
    let fresh = |s: &&Seen| s.path.contains("/messages") && !s.query.contains("deltatoken");
    let fresh: Vec<&Seen> = seen.iter().filter(fresh).collect();
    assert!(fresh.is_empty(), "{fresh:?}");
    assert!(seen.len() < 60, "{} requests", seen.len());

    let after = folders(&t).await;
    for (old, new) in before.0.iter().zip(&after) {
        assert_eq!((old.id, &old.remote_id), (new.id, &new.remote_id));
    }
    assert!(stored(&t.engine, t.account).await == before.1);
}

/// Lets two whole rounds go by, so a list from before is saved too.
async fn sync_ended(t: &Setup, server: &FakeGraphMail) {
    for _ in 0..2 {
        let lists = || {
            let state = server.state();
            let list = |s: &&Seen| s.path.contains("/mailFolders/delta");
            state.seen.iter().filter(list).count()
        };
        let before = lists();
        t.engine.wake(t.account);
        until(t, "a round", async || lists() > before).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Microsoft says that the id of a folder is constant. When a server gives a new one, the move is
/// done, and the next sync reads the folder again.
#[tokio::test]
async fn a_move_that_gives_a_new_id_loses_nothing() {
    // With the slow server, a list and a page from before the move come after it.
    for slow in [0, 150] {
        a_move_gives_a_new_id(Duration::from_millis(slow)).await;
    }
}

async fn a_move_gives_a_new_id(slow: Duration) {
    let (mut t, server) = synced().await;
    server.state().delay = slow;
    t.events();
    let unread = Query::default().and(Term::Is(State::Unread));
    let (inbox, _) = t.find_remote("in").await;
    let (_, travel) = t.find_remote("travel").await;
    let wait = Fault {
        status: 503,
        retry_after: None,
        code: None,
    };
    for id in ["in", "travel"] {
        let mut state = server.state();
        state.part_faults.insert(id.into(), wait.clone());
    }
    let to = folders(&t).await;
    let to = to.iter().find(|f| f.remote_id == "f-travel-2026").unwrap();
    // One goes into the folder, and one of the folder becomes read. Both wait.
    t.engine.move_thread(inbox, to.id, None).await.unwrap();
    let read = FlagChanges {
        seen: Some(true),
        ..FlagChanges::default()
    };
    t.engine.set_flags(travel.id, read).await.unwrap();

    server.state().new_ids_for_moves = true;
    server.take_seen();
    t.engine.wake(t.account);
    tokio::time::sleep(slow / 2).await;
    move_folder(&t, "f-travel-2026", Some("f-work-2026")).await;
    let new_id = || {
        let state = server.state();
        let found = state
            .folders
            .iter()
            .find(|f| f.name == "2026" && f.parent.as_deref() == Some("f-work-2026"));
        found.map(|f| f.id.clone())
    };
    until(&t, "the move", async || new_id().is_some()).await;
    let new_id = new_id().unwrap();
    assert_ne!(new_id, "f-travel-2026");
    server.state().part_faults.clear();

    until(&t, "the two emails", async || {
        let both = mail_in(&t, "Work/2026/2026").await.len() == 2;
        let state = server.state();
        both && state.messages["in"].folder == new_id
            && state.messages["travel"].json["isRead"] == true
    })
    .await;
    sync_ended(&t, &server).await;
    assert_eq!(moves(&server.take_seen()), 1);
    assert_eq!(mail_in(&t, "Work/2026/2026").await.len(), 2);
    assert!(!paths(&t).await.contains(&"INBOX/Travel/2026".to_string()));
    assert_eq!(t.threads(Query::default()).await.len(), 3);
    assert_eq!(t.threads(unread).await.len(), 2);
    let bad = |e: &Event| {
        matches!(
            e,
            Event::FolderMoveRefused { .. } | Event::ActionFailed { .. }
        )
    };
    assert!(!t.events().iter().any(bad));
}

/// One request for the folder, the folders inside it and all their mail, also what is not here. And
/// one more for Undo.
#[tokio::test]
async fn a_deleted_folder_and_its_undo_download_no_mail_again() {
    const HERE: usize = 400;
    const ON_THE_SERVER: usize = 2_000;
    let (t, server) = synced().await;
    for n in 0..3 {
        let inside = FakeFolder::new(&format!("f-in-{n}"), &format!("In {n}"), Some("f-travel"));
        server.state().folders.push(inside.of_class("IPF.Note"));
    }
    let now = jiff::Timestamp::now();
    let old = now - jiff::SignedDuration::from_hours(24 * 3 * i64::from(WINDOW));
    let tree = ["f-travel", "f-in-0", "f-in-1", "f-in-2"];
    for n in 0..ON_THE_SERVER {
        let received = if n < HERE { now } else { old }.to_string();
        let id = format!("m{n}");
        server.deliver(tree[n % 4], &id, &format!("Old {n}"), &received);
    }
    t.engine.wake(t.account);
    until(&t, "the mail", async || {
        stored(&t.engine, t.account).await.len() == HERE + 3
    })
    .await;
    sync_ended(&t, &server).await;
    let before = (folders(&t).await, stored(&t.engine, t.account).await);
    let places = |server: &FakeGraphMail| {
        let state = server.state();
        let places = state.messages.iter();
        let mut places: Vec<_> = (places.map(|(id, m)| (id.clone(), m.folder.clone()))).collect();
        places.sort();
        places
    };
    let mail = places(&server);
    let parent = |server: &FakeGraphMail| {
        let state = server.state();
        let travel = state.folders.iter().find(|f| f.id == "f-travel");
        travel.unwrap().parent.clone().unwrap_or_default()
    };
    let nothing_new = async |server: &FakeGraphMail| {
        sync_ended(&t, server).await;
        let seen = server.take_seen();
        assert_eq!(moves(&seen), 1);
        let fresh = |s: &&Seen| s.path.contains("/messages") && !s.query.contains("deltatoken");
        let fresh: Vec<&Seen> = seen.iter().filter(fresh).collect();
        assert!(fresh.is_empty(), "{fresh:?}");
        assert!(seen.len() < 60, "{} requests", seen.len());
        assert_eq!(places(server), mail);
        assert!(stored(&t.engine, t.account).await == before.1);
    };
    server.take_seen();

    let travel = before.0.iter().find(|f| f.remote_id == "f-travel");
    let deleted = t.engine.delete_folder(t.account, travel.unwrap().id);
    let deleted = deleted.await.unwrap();
    until(&t, "the delete", async || parent(&server) == TRASH).await;
    nothing_new(&server).await;
    let trash = |path: &String| path.ends_with("/Travel/In 2") && !path.starts_with("INBOX/");
    assert!(paths(&t).await.iter().any(trash));

    t.engine.restore_folder(t.account, &deleted).await.unwrap();
    until(&t, "the undo", async || parent(&server) == "f-imported").await;
    nothing_new(&server).await;
    assert_eq!(folders(&t).await, before.0);
}
