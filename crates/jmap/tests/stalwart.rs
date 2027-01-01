//! `hyperbox-jmap` against a real JMAP server: Stalwart from `tools/jmap_server.py up`, which
//! prints the environment these tests read. Without `HYPERBOX_JMAP_SERVER` they do nothing, so a
//! plain `cargo test` never needs Docker.
//!
//! The fixture mail is the tool's `MAIL`: five messages to Ada, four in the Inbox and one in
//! Travel, the two newest unread.

use std::collections::BTreeMap;
use std::sync::Arc;

use hyperbox_core::contract::model::{FlagChanges, Flags, FolderRole};
use hyperbox_core::contract::source::{
    Action, Applied, CALENDAR_PUSH, Change, FolderRights, MailSource, MailSubmission,
    PasswordSource, RemoteSummary, SentCopy, SyncCursor,
};
use hyperbox_core::contract::{BoxFuture, Error, Result};
use hyperbox_jmap::{Jmap, SignIn};
use serde_json::{Value, json};

/// The server's address, the session URL, the user and the password; `None` without a server.
struct Server {
    origin: String,
    session: String,
    user: String,
    password: String,
    /// The second account: it starts with no mail.
    user2: String,
    password2: String,
}

impl Server {
    fn from_env() -> Option<Self> {
        let var = |key: &str| std::env::var(key).ok();
        let Some(origin) = var("HYPERBOX_JMAP_SERVER") else {
            eprintln!("no HYPERBOX_JMAP_SERVER: run `tools/jmap_server.py up` first; skipped");
            return None;
        };
        Some(Self {
            origin,
            session: var("HYPERBOX_JMAP_SESSION")?,
            user: var("HYPERBOX_JMAP_USER")?,
            password: var("HYPERBOX_JMAP_PASSWORD")?,
            user2: var("HYPERBOX_JMAP_USER2")?,
            password2: var("HYPERBOX_JMAP_PASSWORD2")?,
        })
    }

    fn client(&self, password: &str) -> Jmap {
        self.client_of(&self.user, password)
    }

    fn client_of(&self, user: &str, password: &str) -> Jmap {
        let sign_in = SignIn::Password {
            user: user.to_owned(),
            password: Arc::new(Secret(password.to_owned())),
        };
        Jmap::routed(sign_in, &self.session, &[], &self.origin).unwrap()
    }

    /// One method call as the user, outside the crate: the change a test makes on the server.
    async fn call(&self, name: &str, args: Value) -> Value {
        self.call_as(&self.user, &self.password, name, args).await
    }

    async fn call_as(&self, user: &str, password: &str, name: &str, args: Value) -> Value {
        let body = json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
            "methodCalls": [[name, args, "0"]],
        });
        let answer: Value = reqwest::Client::new()
            .post(format!("{}/jmap/", self.origin))
            .basic_auth(user, Some(password))
            .json(&body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        answer["methodResponses"][0][1].clone()
    }
}

struct Secret(String);

impl PasswordSource for Secret {
    fn password(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

fn subject_of(summary: &RemoteSummary) -> String {
    String::from_utf8_lossy(&summary.headers)
        .lines()
        .find_map(|l| l.strip_prefix("Subject: "))
        .unwrap_or_default()
        .to_owned()
}

/// Every Summary of a first sync, also two with one subject.
async fn all_summaries(jmap: &Jmap) -> Vec<RemoteSummary> {
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let page = jmap.sync(cursor.as_ref(), 50).await.unwrap();
        all.extend(page.changes.into_iter().filter_map(|c| match c {
            Change::Summary(s) => Some(s),
            _ => None,
        }));
        if !page.more {
            return all;
        }
        cursor = Some(page.cursor);
    }
}

/// The first sync to its end: every Summary by subject, and the cursor after it.
async fn first_sync(jmap: &Jmap) -> (BTreeMap<String, RemoteSummary>, SyncCursor) {
    let mut all = BTreeMap::new();
    let mut cursor = None;
    loop {
        let page = jmap.sync(cursor.as_ref(), 2).await.unwrap();
        for change in page.changes {
            if let Change::Summary(s) = change {
                all.insert(subject_of(&s), s);
            }
        }
        if !page.more {
            return (all, page.cursor);
        }
        cursor = Some(page.cursor);
    }
}

#[tokio::test]
async fn stalwart_signs_in_with_a_password_and_lists_the_folders() {
    let Some(server) = Server::from_env() else {
        return;
    };
    let jmap = server.client(&server.password);
    let session = jmap.connect().await.unwrap();
    assert!(session.submission);
    let folders = jmap.folders().await.unwrap();
    let roles: Vec<_> = folders.iter().filter_map(|f| f.role).collect();
    for role in [
        FolderRole::Inbox,
        FolderRole::Sent,
        FolderRole::Drafts,
        FolderRole::Trash,
        FolderRole::Spam,
    ] {
        assert!(roles.contains(&role), "{role:?} in {folders:?}");
    }
    assert!(
        folders
            .iter()
            .any(|f| f.name == "Travel" && f.role.is_none())
    );
}

#[tokio::test]
async fn stalwart_gives_nested_folders_with_their_parent_and_their_order() {
    let Some(server) = Server::from_env() else {
        return;
    };
    let jmap = server.client(&server.password);
    let account = jmap.connect().await.unwrap().account.clone();
    let mut made: Vec<String> = Vec::new();
    for (name, parent, order) in [
        ("Clients", None, 2),
        ("Acme", Some(0), 20),
        ("2026", Some(1), 0),
        ("Private", None, 1),
        ("2026", Some(3), 0),
    ] {
        let create = json!({
            "name": name, "sortOrder": order, "parentId": parent.map(|i: usize| &made[i]),
        });
        let args = json!({ "accountId": account, "create": { "f": create } });
        let answer = server.call("Mailbox/set", args).await;
        let id = answer["created"]["f"]["id"].as_str();
        made.push(id.unwrap_or_else(|| panic!("{answer}")).to_owned());
    }

    let folders = jmap.folders().await.unwrap();
    let of = |id: &String| folders.iter().find(|f| f.remote_id == *id).unwrap();
    let got: Vec<_> = made
        .iter()
        .map(of)
        .map(|f| (&*f.name, f.parent.as_ref(), f.order))
        .collect();
    assert_eq!(
        got,
        [
            ("Clients", None, Some(2)),
            ("Acme", Some(&made[0]), Some(20)),
            ("2026", Some(&made[1]), Some(0)),
            ("Private", None, Some(1)),
            ("2026", Some(&made[3]), Some(0)),
        ]
    );
    assert_eq!(of(&made[0]).rights, FolderRights::all());

    // The other tests see the account as it was: the inner folders go first.
    for id in made.iter().rev() {
        let args = json!({ "accountId": account, "destroy": [id] });
        let answer = server.call("Mailbox/set", args).await;
        assert_eq!(answer["destroyed"], json!([id]), "{answer}");
    }
}

#[tokio::test]
async fn stalwart_refuses_a_wrong_password_as_auth() {
    let Some(server) = Server::from_env() else {
        return;
    };
    let jmap = server.client("not-the-password");
    assert!(matches!(jmap.connect().await, Err(Error::Auth(_))));
}

#[tokio::test]
async fn stalwart_first_sync_brings_the_fixture_mail_and_its_bodies() {
    let Some(server) = Server::from_env() else {
        return;
    };
    let jmap = server.client(&server.password);
    let folders = jmap.folders().await.unwrap();
    let travel = &folders
        .iter()
        .find(|f| f.name == "Travel")
        .unwrap()
        .remote_id;
    let (mail, _) = first_sync(&jmap).await;
    assert_eq!(mail.len(), 5, "{:?}", mail.keys());
    assert_eq!(
        mail["Your flight is confirmed"].folders,
        std::slice::from_ref(travel)
    );
    assert!(!mail["Lunch on Friday"].flags.seen);
    assert!(mail["Welcome to the team"].flags.seen);
    let body = jmap.body(&mail["Lunch on Friday"].remote_id).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("A test message for Hyperbox"));
}

#[tokio::test]
async fn stalwart_changes_bring_a_flag_set_on_the_server() {
    let Some(server) = Server::from_env() else {
        return;
    };
    let jmap = server.client(&server.password);
    let session = jmap.connect().await.unwrap();
    let (mail, cursor) = first_sync(&jmap).await;
    let id = mail["The quarterly report"].remote_id.clone();
    // Flip the flag, whatever an earlier run left.
    let got = server
        .call(
            "Email/get",
            json!({ "accountId": session.account, "ids": [id], "properties": ["keywords"] }),
        )
        .await;
    let flagged = got["list"][0]["keywords"]["$flagged"] != true;
    let set = server
        .call(
            "Email/set",
            json!({
                "accountId": session.account,
                "update": { &id: { "keywords/$flagged": if flagged { json!(true) } else { Value::Null } } },
            }),
        )
        .await;
    assert!(set["updated"].get(&id).is_some(), "{set}");

    let page = jmap.sync(Some(&cursor), 50).await.unwrap();
    let flags = page.changes.iter().find_map(|c| match c {
        Change::Flags { remote_id, flags } if *remote_id == id => Some(*flags),
        Change::Summary(s) if s.remote_id == id => Some(s.flags),
        _ => None,
    });
    assert_eq!(
        flags.map(|f| f.starred),
        Some(flagged),
        "{:?}",
        page.changes
    );
}

#[tokio::test]
async fn stalwart_takes_flags_moves_and_trash() {
    let Some(server) = Server::from_env() else {
        return;
    };
    let jmap = server.client(&server.password);
    let session = jmap.connect().await.unwrap();
    let folders = jmap.folders().await.unwrap();
    let id_of = |role: Option<FolderRole>, name: &str| {
        folders
            .iter()
            .find(|f| f.role == role && (role.is_some() || f.name == name))
            .unwrap()
            .remote_id
            .clone()
    };
    let (inbox, trash) = (
        id_of(Some(FolderRole::Inbox), ""),
        id_of(Some(FolderRole::Trash), ""),
    );
    let travel = id_of(None, "Travel");
    let (mail, _) = first_sync(&jmap).await;
    let id = mail["Photos from the trip"].remote_id.clone();
    let stored = |property: &'static str| {
        let (server, account, id) = (&server, &session.account, &id);
        async move {
            let args = json!({ "accountId": account, "ids": [id], "properties": [property] });
            server.call("Email/get", args).await["list"][0][property].clone()
        }
    };
    let apply = |action: Action| {
        let jmap = &jmap;
        async move { assert_eq!(jmap.apply(&action).await.unwrap(), Applied::Unchanged) }
    };
    let moved = |add: &str, remove: &str| Action::Move {
        remote_id: id.clone(),
        add: vec![add.to_owned()],
        remove: vec![remove.to_owned()],
    };
    let flags = |starred| Action::SetFlags {
        remote_id: id.clone(),
        changes: FlagChanges {
            seen: None,
            starred: Some(starred),
            answered: None,
        },
    };

    apply(flags(true)).await;
    assert_eq!(stored("keywords").await["$flagged"], true);
    apply(flags(false)).await;
    assert!(stored("keywords").await.get("$flagged").is_none());

    apply(moved(&travel, &inbox)).await;
    assert_eq!(stored("mailboxIds").await, json!({ &travel: true }));
    apply(Action::Trash {
        remote_id: id.clone(),
    })
    .await;
    assert_eq!(stored("mailboxIds").await, json!({ &trash: true }));
    // Back where the fixture had it.
    apply(moved(&inbox, &trash)).await;
    assert_eq!(stored("mailboxIds").await, json!({ &inbox: true }));
}

#[tokio::test]
async fn stalwart_deletes_forever_only_what_is_in_the_trash_or_spam() {
    let Some(server) = Server::from_env() else {
        return;
    };
    // Bob's mail: Ada's fixture mail stays as the other tests expect it.
    let bob = server.client_of(&server.user2, &server.password2);
    let session = bob.connect().await.unwrap();
    let account = &session.account;
    let call = |name: &'static str, args: Value| {
        server.call_as(&server.user2, &server.password2, name, args)
    };
    let folders = bob.folders().await.unwrap();
    let role = |role| {
        let folder = folders.iter().find(|f| f.role == Some(role));
        folder.unwrap().remote_id.clone()
    };
    let inbox = role(FolderRole::Inbox);
    let trash = role(FolderRole::Trash);
    let spam = role(FolderRole::Spam);

    let kept = json!({ &inbox: true });
    for (name, mailboxes, applied, left) in [
        ("trash", vec![&trash], Applied::Gone, None),
        ("spam", vec![&spam], Applied::Gone, None),
        (
            "both",
            vec![&trash, &inbox],
            Applied::Unchanged,
            Some(&kept),
        ),
        ("inbox", vec![&inbox], Applied::Unchanged, Some(&kept)),
    ] {
        // A subject of its own, so a run finds its own message among earlier runs'.
        let subject = format!("To delete from {name} at {}", std::process::id());
        let raw = format!("From: bob@example.com\r\nSubject: {subject}\r\n\r\nHello.\r\n");
        bob.append(mailboxes[0], raw.as_bytes(), Flags::default())
            .await
            .unwrap();
        let mail = all_summaries(&bob).await;
        let mine = mail.iter().find(|s| subject_of(s) == subject).unwrap();
        let id = &mine.remote_id;
        let get = || {
            let args = json!({ "accountId": account, "ids": [id], "properties": ["mailboxIds"] });
            call("Email/get", args)
        };
        let before = get().await["state"].clone();
        let all: Value = mailboxes.iter().map(|m| ((*m).clone(), true)).collect();
        let patch = json!({ "mailboxIds": all, "keywords/$flagged": true });
        let put = json!({ "accountId": account, "update": { id: patch } });
        let answer = call("Email/set", put).await;
        assert!(answer["updated"].get(id).is_some(), "{name}: {answer}");
        // The server refuses a delete that names the state before this change.
        let old = json!({ "accountId": account, "ifInState": before, "destroy": [id] });
        assert_eq!(call("Email/set", old).await["type"], "stateMismatch");

        let delete = Action::Delete {
            remote_id: id.clone(),
        };
        // Once more after a lost answer: the same result.
        for _ in 0..2 {
            assert_eq!(bob.apply(&delete).await.unwrap(), applied, "{name}");
        }
        let got = get().await;
        assert_eq!(got["list"].get(0).map(|e| &e["mailboxIds"]), left, "{name}");
    }
}

#[tokio::test]
async fn stalwart_sends_and_keeps_the_sent_copy() {
    let Some(server) = Server::from_env() else {
        return;
    };
    // Bob writes to himself: Ada's fixture mail stays as the other tests expect it.
    let bob = server.client_of(&server.user2, &server.password2);
    // A subject of its own, so a run finds its own message among earlier runs'.
    let subject = format!("Sent by the test at {}", std::process::id());
    let raw = format!(
        "From: Bob <{0}>\r\nTo: Bob <{0}>\r\nSubject: {subject}\r\n\
         Message-ID: <{1}@example.com>\r\n\r\nHello.\r\n",
        server.user2,
        std::process::id()
    );
    let sent = bob.send(raw.as_bytes(), None).await.unwrap();
    let SentCopy::ServerKept(Some(id)) = sent else {
        panic!("{sent:?}");
    };
    let folders = bob.folders().await.unwrap();
    let role = |role| {
        folders
            .iter()
            .find(|f| f.role == Some(role))
            .unwrap()
            .remote_id
            .clone()
    };
    let (sent_folder, inbox) = (role(FolderRole::Sent), role(FolderRole::Inbox));

    // Delivery is local but not at once.
    for _ in 0..50 {
        let mine: Vec<RemoteSummary> = all_summaries(&bob)
            .await
            .into_iter()
            .filter(|s| subject_of(s) == subject)
            .collect();
        let copy = mine.iter().find(|s| s.remote_id == id).unwrap();
        assert_eq!(copy.folders, std::slice::from_ref(&sent_folder));
        assert!(!copy.flags.draft);
        if mine.iter().any(|s| s.folders.contains(&inbox)) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    panic!("the message never came to the Inbox");
}

#[tokio::test]
async fn stalwart_pushes_a_change_on_the_event_stream() {
    let Some(server) = Server::from_env() else {
        return;
    };
    let bob = server.client_of(&server.user2, &server.password2);
    let folders = bob.folders().await.unwrap();
    let inbox = folders
        .iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .unwrap()
        .remote_id
        .clone();
    let pushed = tokio::sync::Notify::new();
    let changed = |folder: &str| {
        assert_eq!(folder, inbox);
        pushed.notify_one();
    };
    let watched = [inbox.clone()];
    let watch = bob.watch(&watched, &changed);
    let change = async {
        // Let the stream open first.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let raw = format!(
            "From: {0}\r\nTo: {0}\r\nSubject: Pushed\r\n\r\nHello.\r\n",
            server.user2
        );
        bob.send(raw.as_bytes(), None).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), pushed.notified()).await
    };
    tokio::select! {
        end = watch => panic!("the stream ended: {end:?}"),
        got = change => assert!(got.is_ok(), "no push in 10 s"),
    }
}

#[tokio::test]
async fn stalwart_pushes_a_caldav_change_as_a_calendar_change() {
    let Some(server) = Server::from_env() else {
        return;
    };
    let bob = server
        .client_of(&server.user2, &server.password2)
        .with_calendar_push();
    let folders = bob.folders().await.unwrap();
    let inbox = folders
        .iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .unwrap()
        .remote_id
        .clone();
    let calendar = tokio::sync::Notify::new();
    // The opening catches up once; only a later calendar change counts.
    let opened = std::sync::atomic::AtomicBool::new(false);
    let changed = |folder: &str| {
        if folder == CALENDAR_PUSH && opened.swap(true, std::sync::atomic::Ordering::SeqCst) {
            calendar.notify_one();
        }
    };
    let watched = [inbox];
    let watch = bob.watch(&watched, &changed);
    let change = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let uid = format!("push-{}", std::process::id());
        let ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Hyperbox test//EN\r\nBEGIN:VEVENT\r\n\
             UID:{uid}@example.com\r\nDTSTAMP:20261218T100000Z\r\nDTSTART:20261220T100000Z\r\n\
             DTEND:20261220T110000Z\r\nSUMMARY:Pushed\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let user = server.user2.replace('@', "%40");
        let put = reqwest::Client::new()
            .put(format!(
                "{}/dav/cal/{user}/default/{uid}.ics",
                server.origin
            ))
            .basic_auth(&server.user2, Some(&server.password2))
            .header("Content-Type", "text/calendar")
            .body(ics)
            .send()
            .await
            .unwrap();
        assert!(put.status().is_success(), "{}", put.status());
        tokio::time::timeout(std::time::Duration::from_secs(10), calendar.notified()).await
    };
    tokio::select! {
        end = watch => panic!("the stream ended: {end:?}"),
        got = change => assert!(got.is_ok(), "no calendar push in 10 s"),
    }
}

#[tokio::test]
async fn stalwart_pages_a_folder() {
    let Some(server) = Server::from_env() else {
        return;
    };
    let jmap = server.client(&server.password);
    let folders = jmap.folders().await.unwrap();
    let travel = &folders
        .iter()
        .find(|f| f.name == "Travel")
        .unwrap()
        .remote_id;
    let page = jmap.folder_page(travel, None, 10).await.unwrap();
    let subjects: Vec<String> = page
        .changes
        .iter()
        .filter_map(|c| match c {
            Change::Summary(s) => Some(subject_of(s)),
            _ => None,
        })
        .collect();
    assert_eq!(subjects, ["Your flight is confirmed"]);
    assert!(!page.more);
}
