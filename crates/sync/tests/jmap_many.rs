//! Changes of many emails that the queue sends to a JMAP server which fails in the middle: the
//! real client on the fake server.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::gmail::FakeToken;
use hyperbox_conformance::jmap::{self, FakeJmap, Fault, SESSION, SetFault, TOKEN};
use hyperbox_conformance::mail::Fake;
use hyperbox_core::contract::model::{
    Account, CredentialRef, MailBackend, MailSemantics, ServiceConfig, ThreadRow,
};
use hyperbox_core::contract::query::{Query, parse_search};
use hyperbox_core::contract::session::Session;
use hyperbox_jmap::{Jmap, SignIn};
use hyperbox_sync::{Change, DEFAULT_POLL};
use serde_json::json;

const EMAILS: usize = 15;

/// An engine that synced `EMAILS` emails from the Inbox of a server that takes 5 in one request.
async fn synced() -> (Setup, FakeJmap) {
    let server = FakeJmap::start().await;
    server.set_limit("maxObjectsInSet", json!(5));
    let received = jiff::Timestamp::now().to_string();
    for n in 0..EMAILS {
        server.add_email(jmap::email(&format!("e{n}"), "mb-inbox", &received));
    }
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
    t.engine
        .start(t.account, Session::single(Arc::new(source)), DEFAULT_POLL)
        .unwrap();
    wait("the first sync", async || inbox(&t).await.len() == EMAILS).await;
    (t, server)
}

async fn inbox(t: &Setup) -> Vec<ThreadRow> {
    t.threads(parse_search("in:inbox").unwrap()).await
}

/// The server is a real one on this computer, so the time here is real too.
async fn wait(what: &str, mut ready: impl AsyncFnMut() -> bool) {
    for _ in 0..600 {
        if ready().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no end: {what}");
}

/// The emails that are in this mailbox and in no other.
fn in_mailbox(server: &FakeJmap, mailbox: &str) -> usize {
    let only = json!({ mailbox: true });
    let state = server.state();
    let emails = state.emails.iter().filter(|e| e["mailboxIds"] == only);
    emails.count()
}

async fn archive_all(t: &Setup) {
    for row in t.threads(Query::default()).await {
        t.engine.archive(row.id).await.unwrap();
    }
}

fn refused(status: u16, retry_after: Option<u64>) -> SetFault {
    SetFault::Refused(Fault {
        status,
        retry_after,
        body: json!({}),
    })
}

/// Every email ends in the Archive, also when the second request and the one after it fail.
async fn all_archived_after(fault: SetFault) {
    let (mut t, server) = synced().await;
    {
        // Twice: a refused token is refreshed once.
        let faults = &mut server.state().set_faults;
        faults.extend([(2, fault.clone()), (3, fault)]);
    }
    t.events();
    archive_all(&t).await;
    wait("all are in the Archive", async || {
        // After a refused sign-in the account waits for the person.
        t.engine.wake(t.account);
        in_mailbox(&server, "mb-archive") == EMAILS
    })
    .await;
    assert!(!action_failed(&t.events()));
    assert!(inbox(&t).await.is_empty());
}

#[tokio::test]
async fn a_refused_sign_in_in_the_middle_loses_no_change() {
    all_archived_after(refused(401, None)).await;
}

#[tokio::test]
async fn a_busy_server_in_the_middle_loses_no_change() {
    all_archived_after(refused(429, Some(1))).await;
}

#[tokio::test]
async fn a_server_error_in_the_middle_loses_no_change() {
    all_archived_after(refused(500, None)).await;
}

#[tokio::test]
async fn a_lost_answer_in_the_middle_loses_no_change() {
    all_archived_after(SetFault::Cut).await;
}

/// The Archive goes away at the server after the app put the changes in its queue.
#[tokio::test]
async fn an_archive_that_is_gone_at_the_server_gives_the_emails_back() {
    let (mut t, server) = synced().await;
    t.events();
    server.state().delay = Duration::from_millis(500);
    archive_all(&t).await;
    {
        let mut state = server.state();
        state.mailboxes.retain(|m| m["id"] != "mb-archive");
        state.delay = Duration::ZERO;
    }
    let mut failed = false;
    wait("the emails come back", async || {
        failed |= action_failed(&t.events());
        let back = in_mailbox(&server, "mb-inbox");
        failed && back > 0 && inbox(&t).await.len() == back
    })
    .await;
}

async fn in_travel(t: &Setup) -> Vec<ThreadRow> {
    t.threads(parse_search("in:travel").unwrap()).await
}

/// Another device takes the email out of its other folder while this app takes it out of Travel.
/// The server refuses to leave it in no folder, and the app shows Travel again.
#[tokio::test]
async fn the_last_folder_comes_back_when_the_server_refuses() {
    let (mut t, server) = synced().await;
    let travel = json!({ "mb-inbox": true, "mb-travel": true });
    let set = |mailboxes: serde_json::Value| {
        let change = |e: &mut serde_json::Value| e["mailboxIds"] = mailboxes;
        server.state().update_email("e0", change);
    };
    set(travel);
    t.engine.wake(t.account);
    wait("the email is in Travel", async || {
        in_travel(&t).await.len() == 1
    })
    .await;
    let thread = in_travel(&t).await[0].id;
    let folder = t.folder_id("mb-travel").await;

    server.state().delay = Duration::from_millis(500);
    set(json!({ "mb-travel": true }));
    let change = Change::Folders {
        thread,
        add: Vec::new(),
        remove: vec![folder],
    };
    let done = t.engine.change(vec![change]).await.unwrap();
    assert!(matches!(&done[0], Ok(moved) if moved.len() == 1));
    assert!(in_travel(&t).await.is_empty());
    server.state().delay = Duration::ZERO;
    let mut events = Vec::new();
    wait("the email is in Travel again", async || {
        events.extend(t.events());
        // The next sync brings what the other device did.
        action_failed(&events)
            && in_travel(&t).await.len() == 1
            && inbox(&t).await.len() == EMAILS - 1
    })
    .await;
    assert_eq!(in_mailbox(&server, "mb-travel"), 1);
}
