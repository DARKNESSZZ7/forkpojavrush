//! The mail of a folder that is gone from a Graph account leaves this computer, after the first
//! whole round without the folder, and never the mail that is only on its way to another folder.

use std::sync::Arc;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{
    Account, CredentialRef, FlagChanges, Flags, GrantId, MailBackend, MailSemantics, ProfileId,
    ServiceConfig, SubmitBackend,
};
use hyperbox_core::contract::query::{Query, Term};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Change, Changes, SyncCursor};
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event};

fn graph_account() -> Account {
    let oauth = CredentialRef::OAuth {
        grant: GrantId::Mail,
    };
    Account {
        profile: ProfileId::Microsoft,
        mail: ServiceConfig::new(MailBackend::Graph, oauth.clone()),
        submit: ServiceConfig::new(SubmitBackend::Graph, oauth),
        ..imap_account()
    }
}

fn on(n: u32, folders: &[&str]) -> Change {
    new(n, folders, Flags::default(), None)
}

fn now_on(n: u32, folder: &str) -> Change {
    Change::Folders {
        remote_id: format!("m{n}"),
        folders: vec![folder.into()],
    }
}

fn without_travel(fake: &Fake) {
    let mut script = fake.script();
    script.folders.retain(|f| f.remote_id != "Travel");
}

/// 1 is in the Inbox, 2 and 3 in Travel.
fn mail() -> Vec<Change> {
    vec![on(1, &["INBOX"]), on(2, &["Travel"]), on(3, &["Travel"])]
}

async fn synced(account: Account) -> Setup {
    let fake = Fake::new(imap_folders());
    fake.page(mail(), "c1", false);
    let t = setup(account, fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn sync_now(t: &Setup) {
    t.engine.wake(t.account);
    run_for(1).await;
}

/// How many threads a search for the text of every test message finds.
async fn found(t: &Setup) -> usize {
    let words = Query::default().and(Term::Text("gate".into()));
    t.threads(words).await.len()
}

fn new_mail(events: &[Event]) -> bool {
    events.iter().any(|e| matches!(e, Event::NewMail { .. }))
}

#[tokio::test(start_paused = true)]
async fn a_search_does_not_find_the_mail_of_a_folder_that_is_gone() {
    let mut t = synced(graph_account()).await;
    assert_eq!(found(&t).await, 3);
    without_travel(&t.fake);
    sync_now(&t).await;
    let all = ["m1: INBOX", "m2: ", "m3: "];
    assert_eq!(stored(&t.engine, t.account).await, all, "one round waits");
    t.events();
    sync_now(&t).await;
    assert_eq!(stored(&t.engine, t.account).await, ["m1: INBOX"]);
    assert_eq!(found(&t).await, 1);
    let changed = |e: &Event| matches!(e, Event::ThreadsChanged { .. });
    assert!(t.events().iter().any(changed));
}

#[tokio::test(start_paused = true)]
async fn a_message_that_moved_before_its_folder_went_stays_and_is_not_new() {
    let mut t = synced(graph_account()).await;
    without_travel(&t.fake);
    t.fake.page(vec![now_on(2, "INBOX")], "c2", false);
    t.events();
    sync_now(&t).await;
    sync_now(&t).await;
    sync_now(&t).await;
    let kept = ["m1: INBOX", "m2: INBOX"];
    assert_eq!(stored(&t.engine, t.account).await, kept);
    assert!(!new_mail(&t.events()));
}

/// The round goes on after a restart. It read the Inbox before the move, so only the next round
/// names the new folder of 2.
#[tokio::test(start_paused = true)]
async fn a_restart_between_the_folder_list_and_the_end_of_the_round_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let queue = dir.path().join("queue.sqlite3");
    let open = || Engine::open(file_store(&dir), &queue, DEFAULT_UNDO_WINDOW);
    let fake = Fake::new(imap_folders());
    fake.page(mail(), "c1", false);
    let engine = open().await.unwrap();
    let account = engine.add_account(graph_account()).await.unwrap();
    let start = |engine: &Engine, fake: &Arc<Fake>| {
        let session = Session::single(fake.clone());
        engine.start(account, session, DEFAULT_POLL).unwrap();
    };
    start(&engine, &fake);
    run_for(1).await;
    without_travel(&fake);
    fake.page(Vec::new(), "half", true);
    for _ in 0..50 {
        let offline = Err(Error::Offline("no network".into()));
        fake.script().pages.push_back(offline);
    }
    engine.wake(account);
    run_for(1).await;
    let all = ["m1: INBOX", "m2: ", "m3: "];
    assert_eq!(stored(&engine, account).await, all);
    engine.shutdown().await;
    drop(engine);

    let fake = Fake::new(imap_folders());
    without_travel(&fake);
    fake.page(Vec::new(), "c2", false);
    fake.page(vec![now_on(2, "INBOX")], "c3", false);
    let engine = open().await.unwrap();
    start(&engine, &fake);
    run_for(1).await;
    let half = Some(SyncCursor("half".into()));
    assert_eq!(fake.script().sync_cursors, [half]);
    assert_eq!(stored(&engine, account).await, all);
    engine.wake(account);
    run_for(1).await;
    let kept = ["m1: INBOX", "m2: INBOX"];
    assert_eq!(stored(&engine, account).await, kept);
}

#[tokio::test(start_paused = true)]
async fn a_message_with_a_waiting_change_stays_until_the_change_ends() {
    let t = synced(graph_account()).await;
    let waits = Err(Error::Server {
        message: "busy".into(),
        retry_after: Some(600),
    });
    t.fake.script().apply_answers.push_back(waits);
    let (_, m2) = t.find(2).await;
    let star = FlagChanges {
        starred: Some(true),
        ..FlagChanges::default()
    };
    let account = t.account;
    t.engine.set_flags(m2.id, star).await.unwrap();
    without_travel(&t.fake);
    for _ in 0..3 {
        sync_now(&t).await;
    }
    assert_eq!(
        stored(&t.engine, account).await,
        ["m1: INBOX", "m2: "],
        "3 has no change"
    );
    run_for(900).await;
    assert_eq!(stored(&t.engine, account).await, ["m1: INBOX"]);
}

/// The closed folder can hold the message now.
#[tokio::test(start_paused = true)]
async fn a_folder_that_does_not_open_keeps_the_mail() {
    let t = synced(graph_account()).await;
    without_travel(&t.fake);
    for n in 0..3 {
        t.fake.script().pages.push_back(Ok(Changes {
            changes: Vec::new(),
            cursor: SyncCursor(format!("c{n}")),
            more: false,
            unopened: vec!["Archive".into()],
        }));
        sync_now(&t).await;
    }
    let all = ["m1: INBOX", "m2: ", "m3: "];
    assert_eq!(stored(&t.engine, t.account).await, all);
    t.fake.page(vec![now_on(2, "Archive")], "c5", false);
    sync_now(&t).await;
    sync_now(&t).await;
    let kept = ["m1: INBOX", "m2: Archive"];
    assert_eq!(stored(&t.engine, t.account).await, kept);
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_comes_back_has_its_mail() {
    for rounds_away in 1..4 {
        let mut t = synced(graph_account()).await;
        without_travel(&t.fake);
        for _ in 0..rounds_away {
            sync_now(&t).await;
        }
        t.fake.script().folders = imap_folders();
        // The folder starts with all its mail again.
        t.fake.page(mail()[1..].to_vec(), "c9", false);
        for _ in 0..3 {
            sync_now(&t).await;
        }
        assert_eq!(
            stored(&t.engine, t.account).await,
            ["m1: INBOX", "m2: Travel", "m3: Travel"],
            "away for {rounds_away} rounds"
        );
        t.events();
    }
}

/// Their servers name the mail of a gone folder, and an email can be in no folder there.
#[tokio::test(start_paused = true)]
async fn the_other_providers_lose_nothing() {
    let jmap = Account {
        mail: ServiceConfig::new(
            MailBackend::Jmap {
                session: "https://example.com/jmap".into(),
            },
            CredentialRef::Password,
        ),
        semantics: MailSemantics {
            many_folders: true,
            ..MailSemantics::folders()
        },
        ..imap_account()
    };
    for account in [gmail_account(), jmap, imap_account()] {
        let t = synced(account).await;
        without_travel(&t.fake);
        for _ in 0..3 {
            sync_now(&t).await;
        }
        assert_eq!(stored(&t.engine, t.account).await.len(), 3);
    }
}
