//! Move a folder: the new place shows at once, and the server gets each move one time.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::model::{AccountId, Folder, FolderId};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::EXISTS;
use hyperbox_sync::{AccountState, DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event};

/// "Work" with "2026" inside, "Clients" and "Travel".
fn folders() -> Vec<RemoteFolder> {
    let mut list = imap_folders();
    list.push(folder("Work", "Work", None));
    list.push(inside("2026", "2026", "Work"));
    list.push(folder("Clients", "Clients", None));
    list
}

fn inside(id: &str, name: &str, parent: &str) -> RemoteFolder {
    RemoteFolder {
        parent: Some(parent.into()),
        ..folder(id, name, None)
    }
}

async fn synced_with(folders: Vec<RemoteFolder>) -> Setup {
    let fake = Fake::new(folders);
    fake.page(vec![inbox(1)], "c1", false);
    let t = setup(outlook_account(), fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn synced() -> Setup {
    synced_with(folders()).await
}

async fn sync_now(t: &Setup) {
    t.engine.wake(t.account);
    run_for(1).await;
}

async fn row(engine: &Engine, account: AccountId, remote_id: &str) -> Folder {
    let all = engine.read(move |s| s.folders(account)).await.unwrap();
    all.into_iter().find(|f| f.remote_id == remote_id).unwrap()
}

/// Moves a folder; the ids are the ones of the server.
async fn put(t: &Setup, id: &str, parent: Option<&str>) -> Result<Option<FolderId>> {
    let id = t.folder_id(id).await;
    let parent = match parent {
        Some(parent) => Some(t.folder_id(parent).await),
        None => None,
    };
    t.engine.move_folder(t.account, id, parent).await
}

/// The parent that the app shows.
async fn place(t: &Setup, id: &str) -> Option<String> {
    place_in(&t.engine, t.account, id).await
}

async fn place_in(engine: &Engine, account: AccountId, id: &str) -> Option<String> {
    let parent = row(engine, account, id).await.parent?;
    let all = engine.read(move |s| s.folders(account)).await.unwrap();
    let parent = all.into_iter().find(|f| f.id == parent);
    parent.map(|f| f.remote_id)
}

fn on_server(fake: &Fake, id: &str) -> Option<String> {
    let script = fake.script();
    let found = script.folders.iter().find(|f| f.remote_id == id);
    found.unwrap().parent.clone()
}

/// The requests, as "folder > parent".
fn asked(fake: &Fake) -> Vec<String> {
    let script = fake.script();
    let text = |(id, parent): &(String, Option<String>)| {
        format!("{id} > {}", parent.as_deref().unwrap_or("top"))
    };
    script.folder_moves.iter().map(text).collect()
}

fn waiting(dir: &tempfile::TempDir) -> i64 {
    let queue = rusqlite::Connection::open(dir.path().join("queue.sqlite3")).unwrap();
    queue
        .query_row("SELECT count(*) FROM folder_moves", [], |r| r.get(0))
        .unwrap()
}

fn offline(t: &Setup, now: bool) {
    t.fake.script().down = now.then(|| Error::Offline("no network".into()));
}

fn refusals(events: &[Event]) -> Vec<(&str, Option<FolderId>)> {
    let refusal = |e| match e {
        &Event::FolderMoveRefused {
            ref name, parent, ..
        } => Some((name.as_str(), parent)),
        _ => None,
    };
    events.iter().filter_map(refusal).collect()
}

fn broken(retry_after: Option<u64>) -> Result<()> {
    Err(Error::Server {
        message: "503".into(),
        retry_after,
    })
}

#[tokio::test(start_paused = true)]
async fn a_folder_goes_at_once_with_all_that_is_inside() {
    let mut t = synced().await;
    let before = row(&t.engine, t.account, "Work").await;
    let clients = t.folder_id("Clients").await;
    t.events();
    for (parent, old) in [(Some("Clients"), None), (None, Some(clients))] {
        assert_eq!(put(&t, "Work", parent).await, Ok(old));
        assert_eq!(place(&t, "Work").await.as_deref(), parent);
        let changed = |e: &Event| matches!(e, Event::ThreadsChanged { .. });
        assert!(t.events().iter().any(changed));
        run_for(1).await;
        assert_eq!(on_server(&t.fake, "Work").as_deref(), parent);
        sync_now(&t).await;
        assert_eq!(place(&t, "Work").await.as_deref(), parent);
        assert_eq!(place(&t, "2026").await.as_deref(), Some("Work"));
    }
    assert_eq!(row(&t.engine, t.account, "Work").await, before);
    assert_eq!(asked(&t.fake), ["Work > Clients", "Work > top"]);
    assert_eq!(waiting(&t.dir), 0);
    assert!(refusals(&t.events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_place_that_cannot_have_the_folder_changes_nothing() {
    let mut list = folders();
    list.push(inside("other", "WORK", "Clients"));
    let closed = RemoteFolder {
        rights: hyperbox_core::contract::source::FolderRights {
            add_folder: false,
            ..hyperbox_core::contract::source::FolderRights::all()
        },
        ..folder("closed", "Closed", None)
    };
    list.push(closed);
    let t = synced_with(list).await;
    for parent in ["Work", "2026", "Clients", "closed"] {
        let answer = put(&t, "Work", Some(parent)).await;
        assert!(matches!(answer, Err(Error::Rejected(_))), "{parent}");
    }
    let exists = put(&t, "Work", Some("Clients")).await;
    assert_eq!(exists, Err(Error::Rejected(EXISTS.into())));
    assert!(put(&t, "INBOX", Some("Travel")).await.is_err());
    assert_eq!(put(&t, "Work", None).await, Ok(None));
    sync_now(&t).await;
    assert!(asked(&t.fake).is_empty());
    assert_eq!(place(&t, "Work").await, None);
}

#[tokio::test(start_paused = true)]
async fn a_list_from_before_the_move_keeps_the_new_place() {
    let t = synced().await;
    for (from, to) in [(None, Some("Clients")), (Some("Clients"), Some("Travel"))] {
        put(&t, "Work", to).await.unwrap();
        run_for(1).await;
        assert_eq!(on_server(&t.fake, "Work").as_deref(), to);
        // The server gives an old list after it did the move.
        let set = |parent: Option<&str>| {
            let mut script = t.fake.script();
            let row = script.folders.iter_mut().find(|f| f.remote_id == "Work");
            row.unwrap().parent = parent.map(str::to_owned);
        };
        set(from);
        sync_now(&t).await;
        assert_eq!(place(&t, "Work").await.as_deref(), to);
        set(to);
        sync_now(&t).await;
        // Now it is a move of another device.
        set(None);
        sync_now(&t).await;
        assert_eq!(place(&t, "Work").await, None);
        set(to);
        sync_now(&t).await;
    }
    assert_eq!(asked(&t.fake).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_move_made_offline_goes_out_one_time_after_a_restart() {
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
    let account = engine.add_account(outlook_account()).await.unwrap();
    start(&engine, account, &fake);
    run_for(1).await;
    let down = Some(Error::Offline("no network".into()));
    fake.script().down.clone_from(&down);
    let id = async |engine: &Engine, name: &str| row(engine, account, name).await.id;
    let (work, clients) = (id(&engine, "Work").await, id(&engine, "Clients").await);
    let moved = engine.move_folder(account, work, Some(clients)).await;
    assert_eq!(moved, Ok(None));
    run_for(60).await;
    engine.shutdown().await;
    drop(engine);
    assert_eq!((asked(&fake).len(), waiting(&dir)), (0, 1));

    // Online again. The app stops after the request, before the answer.
    fake.script().down = None;
    fake.script().answer_delay = Some(Duration::from_secs(60));
    let engine = open().await.unwrap();
    assert_eq!(
        place_in(&engine, account, "Work").await.as_deref(),
        Some("Clients")
    );
    start(&engine, account, &fake);
    run_for(2).await;
    assert_eq!(on_server(&fake, "Work").as_deref(), Some("Clients"));
    engine.shutdown().await;
    drop(engine);
    assert_eq!((asked(&fake).len(), waiting(&dir)), (1, 1));

    fake.script().answer_delay = None;
    let engine = open().await.unwrap();
    start(&engine, account, &fake);
    run_for(5).await;
    assert_eq!(waiting(&dir), 0);
    assert_eq!(
        place_in(&engine, account, "Work").await.as_deref(),
        Some("Clients")
    );
    assert_eq!(on_server(&fake, "Work").as_deref(), Some("Clients"));
    assert_eq!(id(&engine, "Work").await, work);
    engine.shutdown().await;
}

/// A sync gives the old place while the move waits.
#[tokio::test(start_paused = true)]
async fn a_sync_during_the_wait_keeps_the_new_place() {
    let t = synced().await;
    t.fake.script().move_answers = [broken(Some(300))].into();
    put(&t, "Work", Some("Clients")).await.unwrap();
    for _ in 0..3 {
        sync_now(&t).await;
        assert_eq!(on_server(&t.fake, "Work"), None);
        assert_eq!(place(&t, "Work").await.as_deref(), Some("Clients"));
    }
    run_for(600).await;
    assert_eq!(on_server(&t.fake, "Work").as_deref(), Some("Clients"));
    assert_eq!(asked(&t.fake).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn only_the_last_place_goes_out() {
    let t = synced().await;
    offline(&t, true);
    let travel = t.folder_id("Travel").await;
    put(&t, "Work", Some("Travel")).await.unwrap();
    run_for(1).await;
    // The first try marks it as sent, so this is the time before it.
    let old = put(&t, "Work", Some("Clients")).await.unwrap();
    assert_eq!(old, Some(travel));
    offline(&t, false);
    sync_now(&t).await;
    assert_eq!(asked(&t.fake), ["Work > Clients"]);
    assert_eq!(waiting(&t.dir), 0);
}

#[tokio::test(start_paused = true)]
async fn a_move_back_before_it_went_out_asks_nothing() {
    let t = synced().await;
    // An action of an email holds the line, so the move does not go out.
    t.fake.script().apply_delay = Some(Duration::from_secs(5));
    let (thread, _) = t.find(1).await;
    let travel = t.folder_id("Travel").await;
    t.engine.move_thread(thread, travel, None).await.unwrap();
    run_for(1).await;
    put(&t, "Work", Some("Clients")).await.unwrap();
    assert_eq!(waiting(&t.dir), 1);
    put(&t, "Work", None).await.unwrap();
    assert_eq!(waiting(&t.dir), 0);
    run_for(20).await;
    assert!(asked(&t.fake).is_empty());
    assert_eq!(place(&t, "Work").await, None);
}

#[tokio::test(start_paused = true)]
async fn a_move_back_while_the_server_works_goes_out_after_it() {
    for lost in [false, true] {
        let mut t = synced().await;
        {
            let mut script = t.fake.script();
            script.answer_delay = Some(Duration::from_secs(5));
            script.lose_next_answer = lost;
        }
        put(&t, "Work", Some("Clients")).await.unwrap();
        run_for(1).await;
        put(&t, "Work", None).await.unwrap();
        run_for(60).await;
        sync_now(&t).await;
        assert_eq!(asked(&t.fake), ["Work > Clients", "Work > top"]);
        assert_eq!(on_server(&t.fake, "Work"), None);
        assert_eq!(place(&t, "Work").await, None);
        assert_eq!(waiting(&t.dir), 0);
        assert!(refusals(&t.events()).is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_puts_the_folder_back_and_says_it_once() {
    let mut t = synced().await;
    let no = || Err(Error::Rejected("no".into()));
    t.fake.script().move_answers = [no()].into();
    put(&t, "2026", Some("Clients")).await.unwrap();
    let clients = t.folder_id("Clients").await;
    run_for(1).await;
    assert_eq!(place(&t, "2026").await.as_deref(), Some("Work"));
    sync_now(&t).await;
    assert_eq!(place(&t, "2026").await.as_deref(), Some("Work"));
    let events = t.events();
    assert_eq!(refusals(&events), [("2026", Some(clients))]);
    assert_eq!((asked(&t.fake).len(), waiting(&t.dir)), (1, 0));

    // The person already wants another place, or the old one again: nothing to say.
    for later in ["Travel", "Work"] {
        t.fake.script().move_answers = [no()].into();
        t.fake.script().apply_delay = Some(Duration::from_secs(5));
        put(&t, "2026", Some("Clients")).await.unwrap();
        run_for(1).await;
        put(&t, "2026", Some(later)).await.unwrap();
        run_for(30).await;
        assert_eq!(place(&t, "2026").await.as_deref(), Some(later));
        assert_eq!(on_server(&t.fake, "2026").as_deref(), Some(later));
        assert_eq!(waiting(&t.dir), 0);
        t.fake.script().apply_delay = None;
        put(&t, "2026", Some("Work")).await.unwrap();
        run_for(1).await;
    }
    assert!(refusals(&t.events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_folder_or_a_place_that_another_device_deleted() {
    let mut t = synced().await;
    let remove = |id: &str| t.fake.script().folders.retain(|f| f.remote_id != id);
    remove("2026");
    put(&t, "2026", Some("Clients")).await.unwrap();
    sync_now(&t).await;
    let account = t.account;
    let all = t.engine.read(move |s| s.folders(account)).await.unwrap();
    assert!(all.iter().all(|f| f.remote_id != "2026"));

    remove("Clients");
    put(&t, "Work", Some("Clients")).await.unwrap();
    run_for(1).await;
    assert_eq!(place(&t, "Work").await, None);
    sync_now(&t).await;
    assert_eq!(waiting(&t.dir), 0);
    let events = t.events();
    let names: Vec<&str> = refusals(&events).iter().map(|(name, _)| *name).collect();
    assert_eq!(names, ["Work"]);
}

/// A server that fails for a long time: new mail and the other changes go on, then it is a refusal.
#[tokio::test(start_paused = true)]
async fn a_lasting_server_error_does_not_stop_the_mail() {
    for retry_after in [None, Some(900)] {
        let mut t = synced().await;
        t.fake.script().move_answers = (0..40).map(|_| broken(retry_after)).collect();
        put(&t, "Work", Some("Clients")).await.unwrap();
        run_for(1).await;
        for n in 2..6 {
            t.fake.page(vec![inbox(n)], &format!("c{n}"), false);
            run_for(DEFAULT_POLL.as_secs() + 5).await;
            let (thread, _) = t.find(n).await;
            let travel = t.folder_id("Travel").await;
            t.engine.move_thread(thread, travel, None).await.unwrap();
            run_for(1).await;
            assert_eq!(t.fake.script().applied.len() as u32, n - 1);
            assert_eq!(place(&t, "Work").await.as_deref(), Some("Clients"));
        }
        let bad = |e: &Event| {
            matches!(
                e,
                Event::Account {
                    state: AccountState::Offline(_) | AccountState::Failed(_),
                    ..
                }
            )
        };
        let events = t.events();
        assert!(!events.iter().any(bad), "{events:?}");
        assert!(refusals(&events).is_empty());
        let mut refused = 0;
        // In steps: the channel of the events holds only the last ones.
        for _ in 0..60 {
            run_for(5 * 60).await;
            refused += refusals(&t.events()).len();
        }
        assert_eq!(refused, 1);
        assert_eq!(asked(&t.fake).len(), 10);
        assert_eq!(place(&t, "Work").await, None);
    }
}

/// "Old/2026" leaves, and "Work/2026" takes its place.
#[tokio::test(start_paused = true)]
async fn a_folder_waits_for_the_one_that_makes_room() {
    let mut list = folders();
    list.push(folder("Old", "Old", None));
    list.push(inside("old-2026", "2026", "Old"));
    let mut t = synced_with(list).await;
    t.fake.script().move_answers = [broken(Some(60))].into();
    put(&t, "old-2026", Some("Travel")).await.unwrap();
    run_for(1).await;
    put(&t, "2026", Some("Old")).await.unwrap();
    // Out of "Old", which then goes into it: the tree of the server has no such place before.
    put(&t, "Clients", Some("Old")).await.unwrap();
    sync_now(&t).await;
    assert_eq!(place(&t, "2026").await.as_deref(), Some("Old"));
    assert_eq!(on_server(&t.fake, "Clients").as_deref(), Some("Old"));
    put(&t, "Clients", None).await.unwrap();
    put(&t, "Old", Some("Clients")).await.unwrap();
    run_for(120).await;
    assert_eq!(
        asked(&t.fake),
        [
            "old-2026 > Travel",
            "Clients > Old",
            "Clients > top",
            "Old > Clients",
            "old-2026 > Travel",
            "2026 > Old"
        ]
    );
    assert!(refusals(&t.events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_rename_first_ends_the_move() {
    let t = synced().await;
    t.fake.script().move_answers = [broken(Some(600)), broken(None)].into();
    put(&t, "Work", Some("Clients")).await.unwrap();
    run_for(1).await;
    let id = t.folder_id("Work").await;
    let refused = t.engine.rename_folder(t.account, id, "Projects").await;
    assert!(matches!(refused, Err(Error::Server { .. })), "{refused:?}");
    assert!(t.fake.script().folder_renames.is_empty());
    let done = t.engine.rename_folder(t.account, id, "Projects").await;
    assert_eq!(done.unwrap().name, "Projects");
    sync_now(&t).await;
    let row = row(&t.engine, t.account, "Work").await;
    assert_eq!(row.name, "Projects");
    assert_eq!(place(&t, "Work").await.as_deref(), Some("Clients"));
    assert_eq!(asked(&t.fake).len(), 3);
}

#[tokio::test(start_paused = true)]
async fn the_changes_of_its_mail_and_a_hide_go_out_too() {
    let t = synced().await;
    offline(&t, true);
    let to = t.folder_id("Work").await;
    let (thread, _) = t.find(1).await;
    t.engine.move_thread(thread, to, None).await.unwrap();
    put(&t, "Work", Some("Clients")).await.unwrap();
    let clients = t.folder_id("Clients").await;
    let hidden = t.engine.set_hidden(t.account, vec![clients], true).await;
    assert_eq!(hidden.unwrap(), [clients]);
    run_for(5).await;
    offline(&t, false);
    sync_now(&t).await;
    assert_eq!(on_server(&t.fake, "Work").as_deref(), Some("Clients"));
    let sent = format!("{:?}", t.fake.script().applied);
    assert!(sent.contains("\"Work\""), "{sent}");
    sync_now(&t).await;
    assert!(t.find(1).await.1.folders.contains(&to));
    assert!(row(&t.engine, t.account, "Clients").await.hidden);
    assert_eq!(place(&t, "Work").await.as_deref(), Some("Clients"));
}

#[tokio::test(start_paused = true)]
async fn an_account_that_goes_away_takes_its_moves_along() {
    let t = synced().await;
    offline(&t, true);
    put(&t, "Work", Some("Clients")).await.unwrap();
    run_for(1).await;
    assert_eq!(waiting(&t.dir), 1);
    t.engine.remove_account(t.account).await.unwrap();
    assert_eq!(waiting(&t.dir), 0);
}
