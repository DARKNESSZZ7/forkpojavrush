//! Rename a folder: the same id, and no list and no stop brings the old name back.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::model::{AccountId, Flags, Folder};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event};

fn folders() -> Vec<RemoteFolder> {
    let mut list = imap_folders();
    list.push(folder("Work", "Work", None));
    list.push(RemoteFolder {
        parent: Some("Work".into()),
        ..folder("2026", "2026", None)
    });
    list
}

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

async fn row(engine: &Engine, account: AccountId, remote_id: &str) -> Folder {
    let all = engine.read(move |s| s.folders(account)).await.unwrap();
    all.into_iter().find(|f| f.remote_id == remote_id).unwrap()
}

async fn work(t: &Setup) -> Folder {
    row(&t.engine, t.account, "Work").await
}

async fn rename(t: &Setup, name: &str) -> Result<Folder> {
    let id = work(t).await.id;
    t.engine.rename_folder(t.account, id, name).await
}

fn on_server(fake: &Fake) -> String {
    let script = fake.script();
    let found = script.folders.iter().find(|f| f.remote_id == "Work");
    found.unwrap().name.clone()
}

fn asked(fake: &Fake) -> Vec<String> {
    let script = fake.script();
    script
        .folder_renames
        .iter()
        .map(|(_, name)| name.clone())
        .collect()
}

fn waiting(dir: &tempfile::TempDir) -> i64 {
    let queue = rusqlite::Connection::open(dir.path().join("queue.sqlite3")).unwrap();
    queue
        .query_row("SELECT count(*) FROM folder_renames", [], |r| r.get(0))
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_folder_has_its_name_at_once_and_keeps_its_id() {
    let mut t = synced().await;
    let before = work(&t).await;
    t.events();
    let done = rename(&t, "  Projects ").await.unwrap();
    assert_eq!(
        done,
        Folder {
            name: "Projects".into(),
            ..before.clone()
        }
    );
    let changed = |e: &Event| matches!(e, Event::ThreadsChanged { .. });
    assert!(t.events().iter().any(changed));
    assert_eq!(on_server(&t.fake), "Projects");
    sync_now(&t).await;
    assert_eq!(work(&t).await, done);
    let inside = row(&t.engine, t.account, "2026").await;
    assert_eq!(inside.parent, Some(before.id));
    assert_eq!(asked(&t.fake), ["Projects"]);
    assert_eq!(waiting(&t.dir), 0);
}

#[tokio::test(start_paused = true)]
async fn a_list_from_before_the_rename_keeps_the_name() {
    let t = synced().await;
    for names in [&["Projects"][..], &["Clients", "Work", "Travel"]] {
        // The list is read before the renames, and its answer comes after them.
        t.fake.script().folders_delay = Some(Duration::from_secs(5));
        t.engine.wake(t.account);
        run_for(1).await;
        for name in names {
            rename(&t, name).await.unwrap();
        }
        let last = names.last().unwrap();
        run_for(10).await;
        assert_eq!(work(&t).await.name, *last);
        t.fake.script().folders_delay = None;
        sync_now(&t).await;
        assert_eq!(work(&t).await.name, *last);
    }
    // Another device gives it the first name again.
    for folder in &mut t.fake.script().folders {
        if folder.remote_id == "Work" {
            folder.name = "Work".into();
        }
    }
    sync_now(&t).await;
    assert_eq!(work(&t).await.name, "Work");
}

#[tokio::test(start_paused = true)]
async fn an_error_keeps_the_old_name() {
    let t = synced().await;
    let empty = rename(&t, "  ").await;
    assert!(matches!(empty, Err(Error::Invalid(_))), "{empty:?}");
    let line = rename(&t, "A\r\nDELETE INBOX").await;
    assert!(matches!(line, Err(Error::Rejected(_))), "{line:?}");
    assert!(t.fake.script().folder_renames.is_empty());

    let refusal = Error::Rejected("no".into());
    let answer = Err(refusal.clone());
    t.fake.script().rename_answers.push_back(answer);
    assert_eq!(rename(&t, "Projects").await, Err(refusal));

    t.fake.script().down = Some(Error::Offline("no network".into()));
    let offline = rename(&t, "Projects").await;
    assert!(matches!(offline, Err(Error::Offline(_))), "{offline:?}");
    assert_eq!(waiting(&t.dir), 0);
    t.fake.script().down = None;
    sync_now(&t).await;
    assert_eq!(work(&t).await.name, "Work");

    let id = work(&t).await.id;
    t.fake.script().folders.retain(|f| f.remote_id != "Work");
    let gone = rename(&t, "Projects").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    sync_now(&t).await;
    let gone = t.engine.rename_folder(t.account, id, "Projects").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
}

/// The source began and lost the connection: the person sees the new name, and the sync goes on.
#[tokio::test(start_paused = true)]
async fn a_rename_that_was_cut_off_ends_with_the_next_sync() {
    let t = synced().await;
    let offline = || Err(Error::Offline("no network".into()));
    t.fake.script().rename_answers = [Ok(false), offline(), Ok(false)].into();
    assert_eq!(rename(&t, "Projects").await.unwrap().name, "Projects");
    for _ in 0..100 {
        run_for(10).await;
        assert_eq!(work(&t).await.name, "Projects");
    }
    assert_eq!(on_server(&t.fake), "Projects");
    assert_eq!(asked(&t.fake), ["Projects"; 4]);
    assert_eq!(waiting(&t.dir), 0);
}

fn broken(retry_after: Option<u64>) -> Result<bool> {
    Err(Error::Server {
        message: "broken".into(),
        retry_after,
    })
}

/// A label always fails: the mail comes all the same, and the folders keep their places.
#[tokio::test(start_paused = true)]
async fn a_lasting_server_error_does_not_stop_the_sync() {
    let t = synced().await;
    let before = work(&t).await;
    let inside = row(&t.engine, t.account, "2026").await;
    t.fake.script().rename_answers = [Ok(false), broken(None), broken(Some(600))].into();
    rename(&t, "Projects").await.unwrap();
    {
        // Half of it is done: the label inside has its new path, and nothing has that name yet.
        let mut script = t.fake.script();
        let label = script.folders.iter_mut().find(|f| f.remote_id == "2026");
        let label = label.unwrap();
        (label.name, label.parent) = ("Projects/2026".into(), None);
        script.sync_delay = Some(Duration::from_secs(5));
    }
    // The page names a folder that came after the list, so this round reads the list again.
    let later = new(2, &["INBOX", "New"], Flags::default(), None);
    t.fake.page(vec![later], "c2", false);
    run_for(2).await;
    t.fake.script().folders.push(folder("New", "New", None));
    run_for(5).await;
    t.fake.script().sync_delay = None;
    assert_eq!(asked(&t.fake).len(), 2, "once in a round");
    let new_folder = row(&t.engine, t.account, "New").await;
    assert!(t.find(2).await.1.folders.contains(&new_folder.id));
    let places = async || {
        let root = work(&t).await;
        assert_eq!((root.id, root.name.as_str()), (before.id, "Projects"));
        assert_eq!(row(&t.engine, t.account, "2026").await, inside);
    };
    places().await;

    // The second error asks to wait for ten minutes. The mail does not wait.
    sync_now(&t).await;
    assert_eq!(asked(&t.fake).len(), 3);
    t.fake.page(vec![inbox(3)], "c3", false);
    run_for(500).await;
    t.find(3).await;
    places().await;
    assert_eq!((asked(&t.fake).len(), waiting(&t.dir)), (3, 1));

    run_for(200).await;
    assert_eq!((asked(&t.fake).len(), waiting(&t.dir)), (4, 0));
    assert_eq!(on_server(&t.fake), "Projects");
    assert_eq!(work(&t).await.name, "Projects");
}

#[tokio::test(start_paused = true)]
async fn a_server_that_asks_for_an_endless_wait_does_not_stop_the_sync() {
    let t = synced().await;
    t.fake.script().rename_answers = [Ok(false), broken(Some(u64::MAX))].into();
    rename(&t, "Projects").await.unwrap();
    t.fake.page(vec![inbox(2)], "c2", false);
    run_for(5).await;
    t.find(2).await;
    assert_eq!((asked(&t.fake).len(), waiting(&t.dir)), (2, 1));
}

/// Nothing changes this answer, so the rename does not wait for a better one.
#[tokio::test(start_paused = true)]
async fn an_invalid_rename_ends() {
    let t = synced().await;
    let invalid = Err(Error::Invalid("no".into()));
    t.fake.script().rename_answers = [Ok(false), invalid].into();
    rename(&t, "Projects").await.unwrap();
    run_for(5).await;
    assert_eq!(work(&t).await.name, "Work");
    assert_eq!((asked(&t.fake).len(), waiting(&t.dir)), (2, 0));
}

#[tokio::test(start_paused = true)]
async fn a_late_refusal_gives_the_old_name_back() {
    let t = synced().await;
    let refused = Err(Error::Rejected("exists".into()));
    t.fake.script().rename_answers = [Ok(false), refused].into();
    rename(&t, "Projects").await.unwrap();
    run_for(5).await;
    assert_eq!(work(&t).await.name, "Work");
    assert_eq!((asked(&t.fake).len(), waiting(&t.dir)), (2, 0));
}

#[tokio::test(start_paused = true)]
async fn the_next_rename_first_ends_the_one_before() {
    let t = synced().await;
    t.fake.script().rename_answers = [Ok(false)].into();
    rename(&t, "Projects").await.unwrap();
    rename(&t, "Travel").await.unwrap();
    run_for(5).await;
    assert_eq!(asked(&t.fake), ["Projects", "Projects", "Travel"]);
    assert_eq!(on_server(&t.fake), "Travel");
    assert_eq!(work(&t).await.name, "Travel");
}

/// The app ends while the server works. The next start ends the rename before it takes a list.
#[tokio::test(start_paused = true)]
async fn a_kill_does_not_leave_half_of_a_rename() {
    for refused in [false, true] {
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
        let before = row(&engine, account, "Work").await;
        fake.script().apply_delay = Some(Duration::from_secs(60));
        let running = engine.rename_folder(account, before.id, "Projects");
        let cut = tokio::time::timeout(Duration::from_secs(2), running).await;
        assert!(cut.is_err());
        engine.shutdown().await;
        drop(engine);
        assert_eq!(waiting(&dir), 1);

        fake.script().apply_delay = None;
        fake.script().down = Some(Error::Offline("no network".into()));
        let engine = open().await.unwrap();
        start(&engine, account, &fake);
        run_for(5).await;
        assert_eq!((asked(&fake).len(), waiting(&dir)), (0, 1));
        fake.script().down = None;
        if refused {
            let answer = Err(Error::Rejected("exists".into()));
            fake.script().rename_answers.push_back(answer);
        }
        engine.wake(account);
        run_for(5).await;
        let name = if refused { "Work" } else { "Projects" };
        let want = Folder {
            name: name.into(),
            ..before
        };
        assert_eq!(row(&engine, account, "Work").await, want);
        assert_eq!((asked(&fake).len(), waiting(&dir)), (1, 0));
        engine.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_sync_does_not_wait_for_a_rename_that_runs() {
    let t = synced().await;
    t.fake.script().apply_delay = Some(Duration::from_secs(30));
    let id = work(&t).await.id;
    let rename = t.engine.rename_folder(t.account, id, "Projects");
    let sync = async {
        run_for(1).await;
        t.fake.page(vec![inbox(2)], "c2", false);
        sync_now(&t).await;
        assert_eq!(t.fake.script().pages.len(), 0);
    };
    let (done, ()) = tokio::join!(rename, sync);
    assert_eq!(done.unwrap().name, "Projects");
    assert_eq!(asked(&t.fake), ["Projects"]);
}

/// A move that waits names the folder by its id on the server, so it still finds it.
#[tokio::test(start_paused = true)]
async fn a_move_into_the_folder_waits_through_a_rename() {
    let t = synced().await;
    let to = work(&t).await;
    t.fake.script().down = Some(Error::Offline("no network".into()));
    let (thread, _) = t.find(1).await;
    t.engine.move_thread(thread, to.id, None).await.unwrap();
    t.fake.script().down = None;
    rename(&t, "Projects").await.unwrap();
    sync_now(&t).await;
    let sent = format!("{:?}", t.fake.script().applied);
    assert!(sent.contains("\"Work\""), "{sent}");
}

#[tokio::test(start_paused = true)]
async fn an_account_that_goes_away_takes_its_rename_along() {
    let t = synced().await;
    t.fake.script().rename_answers = [Ok(false), Err(Error::Offline("no".into()))].into();
    rename(&t, "Projects").await.unwrap();
    run_for(1).await;
    assert_eq!(waiting(&t.dir), 1);
    t.engine.remove_account(t.account).await.unwrap();
    assert_eq!(waiting(&t.dir), 0);
}
