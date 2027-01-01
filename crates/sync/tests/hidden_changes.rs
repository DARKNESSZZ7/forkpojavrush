//! Hide a folder and show it again: at once in the store, and once on the server, also offline,
//! after a restart and with a sync at the same time.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{AccountId, FolderId};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event};

fn folders() -> Vec<RemoteFolder> {
    let mut all = imap_folders();
    all.push(folder("Bills", "Bills", None));
    all.push(folder("News", "News", None));
    all
}

/// An Account with one Message, after its first sync.
async fn synced() -> Setup {
    let fake = Fake::new(folders());
    fake.page(vec![inbox(1)], "c1", false);
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn sync_now(t: &Setup) {
    t.engine.wake(t.account);
    run_for(1).await;
}

async fn hidden_in(engine: &Engine, account: AccountId) -> Vec<String> {
    let folders = engine.read(move |s| s.folders(account)).await.unwrap();
    let hidden = folders.into_iter().filter(|f| f.hidden);
    let mut names: Vec<String> = hidden.map(|f| f.remote_id).collect();
    names.sort();
    names
}

/// The hidden folders of the store.
async fn hidden(t: &Setup) -> Vec<String> {
    hidden_in(&t.engine, t.account).await
}

fn hidden_on_server(fake: &Fake) -> Vec<String> {
    let script = fake.script();
    let hidden = script.folders.iter().filter(|f| f.hidden);
    let mut names: Vec<String> = hidden.map(|f| f.remote_id.clone()).collect();
    names.sort();
    names
}

fn sent(fake: &Fake) -> Vec<(String, bool)> {
    fake.script().hides.clone()
}

fn hide(name: &str) -> (String, bool) {
    (name.into(), true)
}

fn show(name: &str) -> (String, bool) {
    (name.into(), false)
}

async fn set(t: &Setup, names: &[&str], hidden: bool) -> Vec<FolderId> {
    let mut ids = Vec::new();
    for name in names {
        ids.push(t.folder_id(name).await);
    }
    t.engine.set_hidden(t.account, ids, hidden).await.unwrap()
}

fn offline(t: &Setup, on: bool) {
    t.fake.script().down = on.then(|| Error::Offline("no network".into()));
}

fn refused(events: &[Event]) -> Vec<(String, bool)> {
    let of = |e: &Event| match e {
        Event::FolderRefused { name, hidden, .. } => Some((name.clone(), *hidden)),
        _ => None,
    };
    events.iter().filter_map(of).collect()
}

fn failing() -> Error {
    Error::Server {
        message: "try again".into(),
        retry_after: None,
    }
}

#[tokio::test(start_paused = true)]
async fn a_folder_hides_at_once_and_on_the_server() {
    let t = synced().await;
    t.fake.script().apply_delay = Some(Duration::from_secs(5));
    assert_eq!(set(&t, &["Travel"], true).await.len(), 1);
    assert_eq!(hidden(&t).await, ["Travel"], "before the answer");
    run_for(10).await;
    assert_eq!(hidden_on_server(&t.fake), ["Travel"]);
    assert_eq!(set(&t, &["Travel"], false).await.len(), 1);
    run_for(10).await;
    assert_eq!(sent(&t.fake), [hide("Travel"), show("Travel")]);
    sync_now(&t).await;
    assert!(hidden(&t).await.is_empty());
    assert_eq!(sent(&t.fake).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn only_the_folders_that_changed_come_back_for_the_undo() {
    let t = synced().await;
    set(&t, &["Bills"], true).await;
    run_for(1).await;
    let changed = set(&t, &["Travel", "Bills", "News", "Archive"], true).await;
    let own = [t.folder_id("Travel").await, t.folder_id("News").await];
    assert_eq!(changed.len(), 2, "not a hidden one, and not a special one");
    assert!(own.iter().all(|id| changed.contains(id)));
    t.engine
        .set_hidden(t.account, changed, false)
        .await
        .unwrap();
    run_for(1).await;
    assert_eq!(hidden(&t).await, ["Bills"]);
    assert_eq!(hidden_on_server(&t.fake), ["Bills"]);
}

#[tokio::test(start_paused = true)]
async fn hide_and_show_before_it_went_out_sends_nothing() {
    let t = synced().await;
    offline(&t, true);
    sync_now(&t).await;
    // The account waits for the network now, and nothing went out yet.
    let changed = set(&t, &["Travel", "News"], true).await;
    t.engine
        .set_hidden(t.account, changed, false)
        .await
        .unwrap();
    offline(&t, false);
    run_for(600).await;
    sync_now(&t).await;
    assert!(sent(&t.fake).is_empty());
    assert!(hidden(&t).await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn offline_and_after_a_restart_it_reaches_the_server_once() {
    let dir = tempfile::tempdir().unwrap();
    let queue = dir.path().join("queue.sqlite3");
    let open = || Engine::open(file_store(&dir), &queue, DEFAULT_UNDO_WINDOW);
    let start = |engine: &Engine, account, fake: &Arc<Fake>| {
        let session = Session::single(fake.clone());
        engine.start(account, session, DEFAULT_POLL).unwrap();
    };
    let fake = Fake::new(folders());
    fake.page(vec![inbox(1)], "c1", false);
    let engine = open().await.unwrap();
    let account = engine.add_account(imap_account()).await.unwrap();
    start(&engine, account, &fake);
    run_for(1).await;
    fake.script().down = Some(Error::Offline("no network".into()));
    let all = engine.read(move |s| s.folders(account)).await.unwrap();
    let travel = all.iter().find(|f| f.remote_id == "Travel").unwrap().id;
    engine
        .set_hidden(account, vec![travel], true)
        .await
        .unwrap();
    run_for(60).await;
    assert!(sent(&fake).is_empty());
    engine.shutdown().await;
    drop(engine);

    let engine = open().await.unwrap();
    assert_eq!(hidden_in(&engine, account).await, ["Travel"]);
    fake.script().down = None;
    start(&engine, account, &fake);
    run_for(5).await;
    engine.wake(account);
    run_for(5).await;
    assert_eq!(sent(&fake), [hide("Travel")]);
    assert_eq!(hidden_on_server(&fake), ["Travel"]);
    assert_eq!(hidden_in(&engine, account).await, ["Travel"]);
}

#[tokio::test(start_paused = true)]
async fn a_lost_answer_does_not_send_the_change_again() {
    let mut t = synced().await;
    t.fake.script().lose_next_answer = true;
    set(&t, &["Travel"], true).await;
    run_for(600).await;
    assert_eq!(sent(&t.fake), [hide("Travel")]);
    assert_eq!(hidden(&t).await, ["Travel"]);
    assert!(refused(&t.events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_opposite_click_after_a_lost_answer_wins() {
    let t = synced().await;
    t.fake.script().lose_next_answer = true;
    set(&t, &["Travel"], true).await;
    run_for(1).await;
    assert_eq!(hidden_on_server(&t.fake), ["Travel"]);
    set(&t, &["Travel"], false).await;
    run_for(600).await;
    assert_eq!(sent(&t.fake), [hide("Travel"), show("Travel")]);
    assert!(hidden(&t).await.is_empty());
    assert!(hidden_on_server(&t.fake).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_opposite_click_after_a_failed_try_sends_nothing_more() {
    let t = synced().await;
    t.fake.script().hide_answers = [Err(failing())].into();
    set(&t, &["Travel"], true).await;
    run_for(1).await;
    set(&t, &["Travel"], false).await;
    run_for(600).await;
    assert_eq!(sent(&t.fake), [hide("Travel")]);
    assert!(hidden(&t).await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_sync_does_not_undo_a_click() {
    let t = synced().await;
    // The list of this sync is older than the click.
    t.fake.script().folders_delay = Some(Duration::from_secs(10));
    t.engine.wake(t.account);
    run_for(2).await;
    set(&t, &["Travel"], true).await;
    run_for(2).await;
    assert!(sent(&t.fake).is_empty(), "the sync still reads the list");
    for _ in 0..30 {
        assert_eq!(hidden(&t).await, ["Travel"]);
        run_for(1).await;
    }
    assert_eq!(sent(&t.fake), [hide("Travel")]);
    sync_now(&t).await;
    run_for(15).await;
    assert_eq!(hidden(&t).await, ["Travel"]);
}

#[tokio::test(start_paused = true)]
async fn a_first_hide_that_was_cut_hides_no_other_folder() {
    let t = synced().await;
    // The server hides each folder without a mark, and the connection broke before all had one.
    t.fake.script().cut_hide = Some(vec!["News".into(), "Bills".into()]);
    set(&t, &["Travel"], true).await;
    run_for(1).await;
    assert_eq!(hidden_on_server(&t.fake), ["Bills", "News"]);
    assert_eq!(hidden(&t).await, ["Travel"]);
    // The first repair fails too, so the next list still has the two hidden.
    t.fake.script().hide_answers = [Err(failing())].into();
    sync_now(&t).await;
    assert_eq!(hidden_on_server(&t.fake), ["Bills", "News"]);
    assert_eq!(hidden(&t).await, ["Travel"], "not after a sync");
    run_for(600).await;
    sync_now(&t).await;
    assert_eq!(hidden_on_server(&t.fake), ["Travel"]);
    assert_eq!(hidden(&t).await, ["Travel"]);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_fails_for_a_time_gets_the_change_later() {
    let mut t = synced().await;
    t.fake.script().hide_answers = [Err(failing()), Err(failing())].into();
    set(&t, &["Travel"], true).await;
    run_for(3600).await;
    assert_eq!(sent(&t.fake).len(), 3);
    assert_eq!(hidden_on_server(&t.fake), ["Travel"]);
    assert_eq!(hidden(&t).await, ["Travel"]);
    assert!(refused(&t.events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_server_that_always_fails_is_a_refusal() {
    let mut t = synced().await;
    t.fake.script().hide_answers = (0..50).map(|_| Err(failing())).collect();
    set(&t, &["Travel"], true).await;
    let mut said = Vec::new();
    for _ in 0..12 {
        run_for(3600).await;
        said.extend(refused(&t.events()));
    }
    assert_eq!(sent(&t.fake).len(), 10);
    assert!(hidden(&t).await.is_empty());
    assert_eq!(said, [hide("Travel")]);
}

#[tokio::test(start_paused = true)]
async fn a_refusal_brings_the_folders_back_with_one_message() {
    let mut t = synced().await;
    let no = || Err(Error::Rejected("no".into()));
    t.fake.script().hide_answers = [no(), Ok(()), no()].into();
    set(&t, &["Travel", "Bills", "News"], true).await;
    run_for(600).await;
    assert_eq!(sent(&t.fake).len(), 3, "a refusal is not tried again");
    let left = hidden(&t).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left, hidden_on_server(&t.fake));
    assert_eq!(refused(&t.events()).len(), 1);

    // The next click has its own message.
    t.fake.script().hide_answers = [no()].into();
    let left = left[0].clone();
    set(&t, &[&left], false).await;
    run_for(5).await;
    assert_eq!(refused(&t.events()), [show(&left)]);
    assert_eq!(hidden(&t).await, [left]);
}

#[tokio::test(start_paused = true)]
async fn a_refusal_after_the_undo_says_nothing() {
    let mut t = synced().await;
    {
        let mut script = t.fake.script();
        script.apply_delay = Some(Duration::from_secs(5));
        script.hide_answers = [Err(Error::Rejected("no".into()))].into();
    }
    let changed = set(&t, &["Travel"], true).await;
    run_for(1).await;
    t.engine
        .set_hidden(t.account, changed, false)
        .await
        .unwrap();
    run_for(60).await;
    assert_eq!(sent(&t.fake), [hide("Travel")]);
    assert!(hidden(&t).await.is_empty());
    assert!(refused(&t.events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_was_deleted_elsewhere_is_no_error() {
    let mut t = synced().await;
    set_folders_without(&t, "Travel");
    set(&t, &["Travel", "News"], true).await;
    run_for(5).await;
    sync_now(&t).await;
    assert_eq!(hidden(&t).await, ["News"]);
    assert!(refused(&t.events()).is_empty());
}

fn set_folders_without(t: &Setup, name: &str) {
    t.fake.script().folders.retain(|f| f.remote_id != name);
}

#[tokio::test(start_paused = true)]
async fn a_change_of_another_device_comes_with_the_next_sync() {
    let t = synced().await;
    set(&t, &["Travel"], true).await;
    run_for(1).await;
    for f in &mut t.fake.script().folders {
        f.hidden = f.remote_id == "News";
    }
    sync_now(&t).await;
    assert_eq!(hidden(&t).await, ["News"]);
    assert_eq!(sent(&t.fake).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn each_account_has_its_own_changes() {
    let t = synced().await;
    let second = Fake::new(folders());
    second.page(vec![], "c1", false);
    let other = t.engine.add_account(imap_account()).await.unwrap();
    let session = Session::single(second.clone());
    t.engine.start(other, session, DEFAULT_POLL).unwrap();
    run_for(1).await;
    t.fake.script().down = Some(Error::Offline("no network".into()));
    set(&t, &["Travel"], true).await;
    let all = t.engine.read(move |s| s.folders(other)).await.unwrap();
    let news = all.iter().find(|f| f.remote_id == "News").unwrap().id;
    let travel = t.folder_id("Travel").await;
    let changed = t.engine.set_hidden(other, vec![news, travel], true).await;
    assert_eq!(changed.unwrap(), [news], "not a folder of the first");
    run_for(5).await;
    assert_eq!(sent(&second), [hide("News")], "it does not wait");
    assert_eq!(hidden_in(&t.engine, other).await, ["News"]);
    assert_eq!(hidden(&t).await, ["Travel"]);
}

#[tokio::test(start_paused = true)]
async fn an_account_that_goes_away_takes_its_changes_along() {
    let t = synced().await;
    offline(&t, true);
    set(&t, &["Travel"], true).await;
    run_for(1).await;
    t.engine.remove_account(t.account).await.unwrap();
    offline(&t, false);
    let queue = rusqlite::Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
    let left: i64 = queue
        .query_row("SELECT count(*) FROM hidden_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
    run_for(600).await;
    assert!(sent(&t.fake).is_empty());
}
