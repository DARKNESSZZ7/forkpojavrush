//! The folders of a JMAP server in the engine: the real client on the fake server.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::gmail::FakeToken;
use hyperbox_conformance::jmap::{self, FakeJmap, SESSION, TOKEN, mailbox};
use hyperbox_conformance::mail::Fake;
use hyperbox_core::contract::model::{
    Account, CredentialRef, Folder, MailBackend, MailSemantics, ServiceConfig,
};
use hyperbox_core::contract::query::{FolderRef, Query, Term};
use hyperbox_core::contract::session::Session;
use hyperbox_core::folder_path::Paths;
use hyperbox_jmap::{Jmap, SignIn};
use hyperbox_sync::DEFAULT_POLL;
use serde_json::{Value, json};

/// The days of mail on this computer. Older mail is only on the server.
const WINDOW: u32 = 30;

/// The fake server with "Clients/2026" and "Private/2026", one email in each, and an engine that
/// synced it.
async fn synced() -> (Setup, FakeJmap) {
    synced_with(|_| ()).await
}

/// The same, with more on the server from the start.
async fn synced_with(more: impl FnOnce(&FakeJmap)) -> (Setup, FakeJmap) {
    let server = FakeJmap::start().await;
    {
        let mut state = server.state();
        for (id, name, parent) in [
            // Before its parent.
            ("mb-c26", "2026", Some("mb-clients")),
            ("mb-clients", "Clients", None),
            ("mb-private", "Private", None),
            ("mb-p26", "2026", Some("mb-private")),
        ] {
            let mut mailbox = mailbox(id, name, None);
            mailbox["parentId"] = json!(parent);
            state.mailboxes.push(mailbox);
        }
    }
    let received = jiff::Timestamp::now().to_string();
    server.add_email(jmap::email("e1", "mb-c26", &received));
    server.add_email(jmap::email("e2", "mb-p26", &received));
    more(&server);
    let account = Account {
        mail: ServiceConfig::new(
            MailBackend::Jmap {
                session: SESSION.into(),
            },
            CredentialRef::Password,
        ),
        semantics: MailSemantics {
            many_folders: true,
            ..MailSemantics::folders()
        },
        ..imap_account()
    };
    let t = setup(account, Fake::new(Vec::new())).await;
    let sign_in = SignIn::Bearer(FakeToken::new(TOKEN));
    let source = Jmap::routed(sign_in, SESSION, &[], &server.uri()).unwrap();
    let source = source.with_window(WINDOW);
    t.engine
        .start(t.account, Session::single(Arc::new(source)), DEFAULT_POLL)
        .unwrap();
    until(&t, |folders| folders.iter().any(|f| f.name == "Clients")).await;
    (t, server)
}

async fn folders(t: &Setup) -> Vec<Folder> {
    let account = t.account;
    t.engine.read(move |s| s.folders(account)).await.unwrap()
}

/// Waits until the engine has folders for which `ready` is true. The server is a real one on
/// this computer, so the time here is real too.
async fn until(t: &Setup, ready: impl Fn(&[Folder]) -> bool) -> Vec<Folder> {
    for _ in 0..200 {
        let folders = folders(t).await;
        if ready(&folders) {
            return folders;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the folders did not come: {:?}", folders(t).await);
}

fn change(server: &FakeJmap, id: &str, value: &str, to: Value) {
    let mut state = server.state();
    let mailbox = state.mailboxes.iter_mut().find(|m| m["id"] == id);
    mailbox.unwrap()[value] = to;
}

fn paths(folders: &[Folder]) -> Vec<String> {
    let all = Paths::new(folders);
    let own = folders.iter().filter(|f| f.role.is_none());
    own.map(|f| all.of(f)).collect()
}

/// The threads that a search in the folder with this path finds.
async fn mail_in(t: &Setup, path: &str) -> Vec<String> {
    let query = Query::default().and(Term::In(FolderRef::Name(path.into())));
    let threads = t.threads(query).await;
    threads.into_iter().map(|row| row.subject).collect()
}

#[tokio::test]
async fn a_search_in_a_folder_takes_its_path() {
    let (t, _server) = synced().await;
    let folders = folders(&t).await;
    assert_eq!(
        paths(&folders),
        [
            "Travel",
            "Clients/2026",
            "Clients",
            "Private",
            "Private/2026"
        ]
    );
    for _ in 0..200 {
        if mail_in(&t, "2026").await.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(mail_in(&t, "Clients/2026").await, ["Mail e1"]);
    assert_eq!(mail_in(&t, "Private/2026").await, ["Mail e2"]);
}

#[tokio::test]
async fn a_change_of_the_order_or_the_parent_comes_with_the_next_sync() {
    let (mut t, server) = synced().await;
    let (_, before) = t.find_remote("e1").await;
    let old = folders(&t).await;

    change(&server, "mb-private", "sortOrder", json!(1));
    change(&server, "mb-clients", "sortOrder", json!(2));
    t.events();
    t.engine.wake(t.account);
    let order =
        |folders: &[Folder], id: &str| folders.iter().find(|f| f.remote_id == id).unwrap().order;
    let new = until(&t, |f| order(f, "mb-private") == Some(1)).await;
    assert_eq!(order(&new, "mb-clients"), Some(2));

    change(&server, "mb-c26", "parentId", json!("mb-private"));
    change(&server, "mb-c26", "name", json!("2025"));
    t.engine.wake(t.account);
    let new = until(&t, |f| paths(f).contains(&"Private/2025".into())).await;
    let ids = |folders: &[Folder]| folders.iter().map(|f| f.id).collect::<Vec<_>>();
    assert_eq!(
        ids(&new),
        ids(&old),
        "a folder keeps its ID in a new parent"
    );
    let (_, after) = t.find_remote("e1").await;
    assert_eq!(after.id, before.id, "and its mail stays");
    assert_eq!(mail_in(&t, "Private/2025").await, ["Mail e1"]);
}

/// The server can be wrong: a folder in itself and two in each other are at the top level.
#[tokio::test]
async fn folders_in_a_circle_are_at_the_top_level() {
    let (t, server) = synced().await;
    change(&server, "mb-travel", "parentId", json!("mb-travel"));
    change(&server, "mb-clients", "parentId", json!("mb-private"));
    change(&server, "mb-private", "parentId", json!("mb-clients"));
    change(&server, "mb-c26", "name", json!("2025"));
    t.engine.wake(t.account);
    let new = until(&t, |f| f.iter().any(|f| f.name == "2025")).await;
    assert_eq!(
        paths(&new),
        [
            "Travel",
            "Clients/2025",
            "Clients",
            "Private",
            "Private/2026"
        ]
    );
}

/// One request for the folder, the folders inside it and all their mail, also what is not here. And
/// one more for Undo.
#[tokio::test]
async fn a_deleted_folder_and_its_undo_download_no_mail_again() {
    const HERE: usize = 400;
    const ON_THE_SERVER: usize = 2_000;
    let now = jiff::Timestamp::now();
    let old = now - jiff::SignedDuration::from_hours(24 * 3 * i64::from(WINDOW));
    let tree = ["mb-clients", "mb-c26", "mb-in-1", "mb-in-2"];
    let (t, server) = synced_with(|server| {
        let mut state = server.state();
        for (id, name) in [("mb-in-1", "In 1"), ("mb-in-2", "In 2")] {
            let mut mailbox = mailbox(id, name, None);
            mailbox["parentId"] = json!("mb-clients");
            state.mailboxes.push(mailbox);
        }
        for n in 0..ON_THE_SERVER {
            let received = if n < HERE { now } else { old }.to_string();
            state.add_email(jmap::email(&format!("m{n}"), tree[n % 4], &received));
        }
    })
    .await;
    for _ in 0..800 {
        if stored(&t.engine, t.account).await.len() == HERE + 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let before = (folders(&t).await, stored(&t.engine, t.account).await);
    assert_eq!(before.1.len(), HERE + 2);
    let mail = server.state().emails.clone();
    let parent = || {
        let state = server.state();
        let clients = state.mailboxes.iter().find(|m| m["id"] == "mb-clients");
        clients.unwrap()["parentId"].clone()
    };
    // One `Mailbox/set`, and no email that the store has is read again.
    let nothing_new = async || {
        t.engine.wake(t.account);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let calls: Vec<Value> = server.calls().into_iter().flatten().collect();
        server.state().requests.clear();
        let count = |name: &str| calls.iter().filter(|call| call[0] == name).count();
        assert_eq!(count("Mailbox/set"), 1);
        assert_eq!(count("Email/query"), 0, "{calls:?}");
        assert!(calls.len() < 30, "{} calls", calls.len());
        assert!(server.state().emails == mail);
        assert!(stored(&t.engine, t.account).await == before.1);
    };
    server.state().requests.clear();

    let clients = before.0.iter().find(|f| f.remote_id == "mb-clients");
    let deleted = t.engine.delete_folder(t.account, clients.unwrap().id);
    let deleted = deleted.await.unwrap();
    until(&t, |_| parent() == "mb-trash").await;
    nothing_new().await;
    assert!(paths(&folders(&t).await).contains(&"Trash/Clients/In 2".to_string()));

    t.engine.restore_folder(t.account, &deleted).await.unwrap();
    until(&t, |_| parent().is_null()).await;
    nothing_new().await;
    assert_eq!(folders(&t).await, before.0);
}
