//! One change of the flags of many Messages, of more than one Account ([`Engine::mark`]).

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::*;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{AccountId, FlagChanges, MessageMeta};
use hyperbox_core::contract::query::Query;
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::store::{Page, Store};
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event, Mark};

const READ: FlagChanges = FlagChanges {
    seen: Some(true),
    starred: None,
    answered: None,
};

/// An engine with two Accounts, each with its server and `count` unread Messages in the Inbox.
struct Two {
    engine: Engine,
    accounts: [AccountId; 2],
    servers: [Arc<Fake>; 2],
}

async fn open(dir: &Path, store: Box<dyn Store>) -> Engine {
    Engine::open(store, dir.join("queue.sqlite3"), DEFAULT_UNDO_WINDOW)
        .await
        .unwrap()
}

async fn two(dir: &Path, store: Box<dyn Store>, count: u32) -> Two {
    let engine = open(dir, store).await;
    let mut accounts = Vec::new();
    let servers = [Fake::new(imap_folders()), Fake::new(gmail_folders())];
    for (account, server) in [imap_account(), gmail_account()].into_iter().zip(&servers) {
        server.page((1..=count).map(inbox).collect(), "c1", false);
        let id = engine.add_account(account).await.unwrap();
        let session = Session::single(server.clone());
        engine.start(id, session, DEFAULT_POLL).unwrap();
        accounts.push(id);
    }
    run_for(1).await;
    Two {
        engine,
        accounts: accounts.try_into().unwrap(),
        servers,
    }
}

async fn mail(engine: &Engine) -> Vec<MessageMeta> {
    let page = Page {
        before: None,
        limit: 1000,
    };
    engine
        .read(move |store| {
            let mut mail = Vec::new();
            for row in store.threads(&Query::default(), page)? {
                mail.extend(store.thread(row.id)?.into_iter().map(|(meta, _)| meta));
            }
            Ok(mail)
        })
        .await
        .unwrap()
}

async fn marks(engine: &Engine) -> Vec<Mark> {
    let mail = mail(engine).await;
    mail.into_iter().map(|m| Mark::new(m, READ)).collect()
}

/// How many Messages of each Account are read.
async fn read(t: &Two) -> [usize; 2] {
    let mail = mail(&t.engine).await;
    t.accounts.map(|a| {
        mail.iter()
            .filter(|m| m.account == a && m.flags.seen)
            .count()
    })
}

fn changed(events: &mut tokio::sync::broadcast::Receiver<Event>) -> Vec<AccountId> {
    let mut accounts = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::ThreadsChanged { account } = event {
            accounts.push(account);
        }
    }
    accounts
}

#[tokio::test(start_paused = true)]
async fn the_writes_and_the_events_do_not_grow_with_the_messages() {
    for count in [2, 60] {
        let dir = tempfile::tempdir().unwrap();
        let writes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&writes);
        let mut store = FailingStore::new();
        store.edits_write_hook = Some(Box::new(move |_, _, after| {
            counted.fetch_add(usize::from(after), Ordering::Relaxed);
        }));
        let t = two(dir.path(), Box::new(store), count).await;
        for server in &t.servers {
            server.script().down = Some(Error::Offline(String::new()));
        }
        run_for(1).await;
        let marks = marks(&t.engine).await;
        assert_eq!(marks.len(), 2 * count as usize);

        let mut events = t.engine.events();
        let marked = t.engine.mark(marks).await.unwrap();
        assert_eq!(marked.messages.len(), 2 * count as usize);
        assert!(marked.error.is_none());
        assert_eq!(writes.load(Ordering::Relaxed), 2, "one for each account");
        assert_eq!(changed(&mut events), t.accounts, "one for each account");
        assert_eq!(read(&t).await, [count as usize; 2]);
        t.engine.shutdown().await;
    }
}

/// The disk is full at the second Account: the first keeps its change, and the answer says why
/// the rest did not change.
#[tokio::test(start_paused = true)]
async fn a_refusal_of_the_second_account_keeps_the_first_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = FailingStore::new();
    let fails: Arc<Mutex<Option<AccountId>>> = Arc::clone(&store.edits_fail_for);
    let t = two(dir.path(), Box::new(store), 3).await;
    let marks = marks(&t.engine).await;

    *fails.lock().unwrap() = Some(t.accounts[1]);
    let mut events = t.engine.events();
    let marked = t.engine.mark(marks.clone()).await.unwrap();
    let first = marks.iter().filter(|m| m.account == t.accounts[0]);
    let first: Vec<_> = first.map(|m| m.message).collect();
    assert_eq!(marked.messages, first);
    assert!(matches!(marked.error, Some(Error::Storage(_))));
    assert_eq!(changed(&mut events), [t.accounts[0]]);
    assert_eq!(read(&t).await, [3, 0]);

    // Nothing of the second one is left: it does not change later, here or on its server.
    *fails.lock().unwrap() = None;
    t.engine.wake(t.accounts[1]);
    run_for(10).await;
    assert_eq!(read(&t).await, [3, 0]);
    assert_eq!(t.servers[0].calls("apply").len(), 3);
    assert_eq!(t.servers[1].calls("apply").len(), 0);

    // The first Account refuses: an error, and nothing changed.
    *fails.lock().unwrap() = Some(t.accounts[1]);
    let second = marks.into_iter().filter(|m| m.account == t.accounts[1]);
    let refused = t.engine.mark(second.collect()).await;
    assert!(matches!(refused, Err(Error::Storage(_))));
    assert_eq!(read(&t).await, [3, 0]);
}

/// The process ends in the middle, in a child of this test. After the restart each Message has
/// the mark and its server gets it once.
#[tokio::test(start_paused = true)]
async fn a_process_exit_in_the_middle_finishes_all_accounts_after_the_restart() {
    const CUT: &str = "HYPERBOX_TEST_MARKS_CUT";
    const DIR: &str = "HYPERBOX_TEST_MARKS_DIR";
    const EXIT: i32 = 73;

    if let Some(dir) = std::env::var_os(DIR) {
        let dir = std::path::PathBuf::from(dir);
        let cut = std::env::var(CUT).unwrap();
        let armed = Arc::new(AtomicBool::new(false));
        let is_armed = Arc::clone(&armed);
        let mut store = FailingStore::on(dir.join("mail.sqlite3"));
        let writes = AtomicUsize::new(0);
        store.edits_write_hook = Some(Box::new(move |_, _, after| {
            if !is_armed.load(Ordering::SeqCst) {
                return;
            }
            let write = writes.fetch_add(usize::from(!after), Ordering::SeqCst);
            let here = match cut.as_str() {
                "journal" => write == 0 && !after,
                "first account" => after,
                _ => write == 2 && after,
            };
            if here {
                std::process::exit(EXIT);
            }
        }));
        let t = two(&dir, Box::new(store), 3).await;
        for server in &t.servers {
            server.script().down = Some(Error::Offline(String::new()));
        }
        let marks = marks(&t.engine).await;
        armed.store(true, Ordering::SeqCst);
        t.engine.mark(marks).await.unwrap();
        panic!("the process did not end");
    }

    for cut in ["journal", "first account", "second account"] {
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_process_exit_in_the_middle_finishes_all_accounts_after_the_restart",
                "--nocapture",
            ])
            .env(DIR, dir.path())
            .env(CUT, cut)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(EXIT),
            "{cut}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let engine = open(dir.path(), file_store(&dir)).await;
        let found = mail(&engine).await;
        assert_eq!(found.len(), 6, "{cut}");
        assert!(found.iter().all(|m| m.flags.seen), "{cut}: {found:?}");
        let mut accounts: Vec<_> = found.iter().map(|m| m.account).collect();
        accounts.sort_unstable();
        accounts.dedup();
        for (account, folders) in accounts.into_iter().zip([imap_folders(), gmail_folders()]) {
            let server = Fake::new(folders);
            server.seed(&(1..=3).map(inbox).collect::<Vec<_>>());
            let session = Session::single(server.clone());
            engine.start(account, session, DEFAULT_POLL).unwrap();
            run_for(10).await;
            assert_eq!(server.calls("apply").len(), 3, "{cut}: one job each");
            for n in 1..=3 {
                assert!(server.remote(&format!("m{n}")).unwrap().flags.seen);
            }
        }
        engine.shutdown().await;
    }
}
