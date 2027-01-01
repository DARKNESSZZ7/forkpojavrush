//! A large change goes out in slices: a folder that opens, a search and the pages of a
//! sync wait for one slice of it, not for all of it.

use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{Address, Draft, FlagChanges, Flags};
use hyperbox_core::contract::query::{Query, parse_search};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Action, Change, Changes, SyncCursor};
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, EditorDraft, Engine};
use rusqlite::Connection;
use tokio::time::{Instant, sleep, timeout};

/// What the server needs for one change: a slice is 20 changes.
const CHANGE: Duration = Duration::from_millis(100);

/// Message `n` to the Archive, as the server gets it.
fn archive(n: u32) -> Action {
    Action::Move {
        remote_id: format!("m{n}"),
        add: vec!["Archive".into()],
        remove: vec!["INBOX".into()],
    }
}

fn starred() -> FlagChanges {
    FlagChanges {
        starred: Some(true),
        ..FlagChanges::default()
    }
}

fn star(remote_id: &str) -> Action {
    Action::SetFlags {
        remote_id: remote_id.into(),
        changes: starred(),
    }
}

fn bug() -> Error {
    Error::Server {
        message: "[SERVERBUG] internal error".into(),
        retry_after: None,
    }
}

/// An IMAP Account after its first sync. The server has Messages 1 to `n`, and needs [`CHANGE`]
/// for a change.
async fn synced(n: u32) -> Setup {
    let fake = Fake::new(imap_folders());
    fake.seed(&(1..=n).map(inbox).collect::<Vec<_>>());
    fake.script().apply_delay = Some(CHANGE);
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;
    t
}

/// Puts the changes into the queue in one step, as a large selection does.
fn wait_in_queue(t: &Setup, changes: impl Iterator<Item = Action>) -> Connection {
    let mut queue = Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
    let tx = queue.transaction().unwrap();
    for change in changes {
        let (Action::SetFlags { remote_id, .. }
        | Action::Move { remote_id, .. }
        | Action::Trash { remote_id }
        | Action::Delete { remote_id }) = &change;
        tx.execute(
            "INSERT INTO actions (account, remote_id, job) VALUES (?, ?, ?)",
            rusqlite::params![
                t.account.0,
                remote_id,
                serde_json::json!({ "Apply": change }).to_string()
            ],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    queue
}

fn draft() -> Draft {
    let addr = |email: &str| Address {
        name: None,
        email: email.into(),
    };
    Draft {
        from: Some(addr("me@example.com")),
        to: vec![addr("lina@example.com")],
        subject: "Boarding pass".into(),
        ..Draft::default()
    }
}

/// What the editor saves of a draft; its copy for the server is due at once.
fn edited(t: &Setup) -> EditorDraft {
    EditorDraft {
        key: "01234567-89ab-4cde-8fab-0123456789ab".into(),
        account: t.account,
        revision: 1,
        updated: 100,
        editor: "editor".into(),
        summary: "summary".into(),
        content: draft(),
    }
}

/// The person opens the Folder; the server has these Messages in it.
fn open_folder(t: &Setup, folder: &str, messages: Vec<Change>) {
    t.engine.select_folder(t.account, Some(folder.into()));
    t.fake.script().folder_pages.push_back(Ok(Changes {
        changes: messages,
        cursor: SyncCursor("end".into()),
        more: false,
        unopened: Vec::new(),
    }));
}

/// 5,000 changes wait. What the person does goes after the slice that runs: 20 changes or two
/// seconds of them, and never less than the change on its way.
#[tokio::test(start_paused = true)]
async fn a_large_change_holds_up_a_folder_a_search_and_a_draft_for_one_slice() {
    for change in [CHANGE, Duration::from_secs(3)] {
        let t = synced(5000).await;
        let fake = t.fake.clone();
        fake.script().apply_delay = Some(change);
        wait_in_queue(&t, (1..=5000).map(archive));
        t.engine.wake(t.account);
        sleep(Duration::from_millis(31_050)).await;

        let asked = Instant::now();
        t.engine.save_editor(edited(&t), None).await.unwrap();
        open_folder(&t, "Travel", Vec::new());
        let query = parse_search("gate").unwrap();
        let _ = timeout(Duration::from_secs(10), async {
            let folder = t.engine.folder_page(t.account, "Travel".into(), None);
            let search = t.engine.search_remote(t.account, &query, 10);
            let (folder, search) = tokio::join!(folder, search);
            folder.unwrap();
            search.unwrap();
        })
        .await;
        sleep(change * 2).await;
        for call in ["folder_page", "search", "mirror"] {
            let wait = fake.calls(call).first().map(|started| *started - asked);
            assert!(
                wait.is_some_and(|wait| wait <= Duration::from_secs(2) + change),
                "{call} waited for {wait:?}, and one change takes {change:?}"
            );
        }

        let taken = fake.script().applied.len();
        run_for(30).await;
        assert!(fake.script().applied.len() > taken, "the change goes on");
    }
}

/// A sync of several pages and a large change take turns, and both end.
#[tokio::test(start_paused = true)]
async fn between_two_pages_a_sync_does_one_slice() {
    let fake = Fake::new(imap_folders());
    for n in 1..=5 {
        fake.page(vec![inbox(n)], &format!("c{n}"), n < 5);
    }
    fake.seed(&(11..=160).map(inbox).collect::<Vec<_>>());
    fake.script().apply_delay = Some(CHANGE);
    fake.script().sync_delay = Some(Duration::from_secs(1));
    let t = setup(imap_account(), fake.clone()).await;
    t.start();
    // The first page is on its way: the local work before the sync is done.
    sleep(Duration::from_millis(500)).await;
    wait_in_queue(&t, (11..=160).map(archive));
    run_for(30).await;

    let calls: Vec<&str> = fake.script().calls.iter().map(|(call, _)| *call).collect();
    let turns: Vec<usize> = calls
        .split(|call| *call == "sync")
        .map(|between| between.iter().filter(|call| **call == "apply").count())
        .collect();
    assert_eq!(turns, [0, 20, 20, 20, 20, 70]);
    let applied: Vec<Action> = (11..=160).map(archive).collect();
    assert_eq!(fake.script().applied, applied);
    assert_eq!(t.threads(Query::default()).await.len(), 5);
    assert_eq!(t.cursor().await, Some(SyncCursor("c5".into())));
}

/// The first server error is the last change of a slice, the second one the first change of the
/// next slice: the server fails as a whole, and the changes after them do not spend a try.
#[tokio::test(start_paused = true)]
async fn two_server_errors_in_a_row_stop_the_batch_from_slice_to_slice() {
    let t = synced(60).await;
    t.fake.script().apply_answers = (1..=21)
        .map(|n| if n < 20 { Ok(()) } else { Err(bug()) })
        .collect();
    let queue = wait_in_queue(&t, (1..=60).map(archive));
    t.engine.wake(t.account);
    // The first try after the error waits for 2.5 s or more.
    sleep(CHANGE * 21 + Duration::from_secs(1)).await;
    assert_eq!(t.fake.calls("apply").len(), 21);
    let tried: Vec<(String, u32)> = queue
        .prepare("SELECT remote_id, attempts FROM actions WHERE attempts > 0 ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(tried, [("m20".into(), 1), ("m21".into(), 1)]);
}

/// The archive of a Message is the last change of a slice, and its star comes while the archive
/// is on its way. The star goes to the new id: in the next slice when the server says the id,
/// else after the sync that finds the Message. A Folder opens between the two slices; the
/// Archive gives the Message without its star, and the star stays on the screen.
#[tokio::test(start_paused = true)]
async fn the_changes_of_one_message_keep_their_order_from_slice_to_slice() {
    let Change::New(mut moved) = new(1, &["Archive"], Flags::default(), None) else {
        unreachable!()
    };
    moved.remote_id = "u1".into();
    for (ids, folder, page) in [
        (Ids::Copyuid, "Archive", vec![Change::New(moved)]),
        (Ids::Unknown, "Travel", Vec::new()),
    ] {
        let fake = Fake::new(imap_folders());
        fake.page(vec![inbox(1)], "c1", false);
        fake.seed(&(2..=20).map(inbox).collect::<Vec<_>>());
        fake.script().ids = ids;
        fake.script().apply_delay = Some(CHANGE);
        let mut t = setup(imap_account(), fake.clone()).await;
        t.start();
        run_for(1).await;
        let (thread, message) = t.find(1).await;
        wait_in_queue(&t, (2..=20).map(|n| star(&format!("m{n}"))));
        t.engine.archive(thread).await.unwrap();
        sleep(CHANGE * 19 + CHANGE / 2).await;
        t.engine.set_flags(message.id, starred()).await.unwrap();

        open_folder(&t, folder, page);
        t.engine
            .folder_page(t.account, folder.into(), None)
            .await
            .unwrap();
        let shown = t.engine.read(move |s| s.message(message.id)).await.unwrap();
        run_for(20).await;

        let calls: Vec<&str> = fake.script().calls.iter().map(|(call, _)| *call).collect();
        let slices: Vec<usize> = calls
            .split(|call| *call == "folder_page")
            .map(|slice| slice.iter().filter(|call| **call == "apply").count())
            .collect();
        assert_eq!(slices, [20, 1], "{ids:?}: the folder opened between them");
        assert!(shown.1.flags.starred, "{ids:?}: the star waits");
        assert_eq!(
            fake.script().applied[19..],
            [archive(1), star("u1")],
            "{ids:?}"
        );
        assert!(fake.remote("u1").unwrap().flags.starred, "{ids:?}");
        assert!(!action_failed(&t.events()), "{ids:?}");
    }
}

/// Hyperbox stops while a change of the second slice is on its way: the next start goes on
/// with that change, and each one goes to the server once.
#[tokio::test(start_paused = true)]
async fn a_stop_in_the_middle_of_a_slice_loses_no_change_and_repeats_none() {
    let fake = Fake::new(imap_folders());
    fake.seed(&(1..=50).map(inbox).collect::<Vec<_>>());
    fake.script().apply_delay = Some(CHANGE);
    let mail = tempfile::tempdir().unwrap();
    let t = setup_on(imap_account(), fake.clone(), file_store(&mail)).await;
    wait_in_queue(&t, (1..=50).map(archive));
    t.start();
    sleep(CHANGE * 25 + CHANGE / 2).await;
    let Setup {
        engine,
        account,
        dir,
        ..
    } = t;
    engine.shutdown().await;
    drop(engine);
    assert_eq!(fake.calls("apply").len(), 26);
    assert_eq!(fake.script().applied.len(), 25);

    let queue = dir.path().join("queue.sqlite3");
    let engine = Engine::open(file_store(&mail), queue, DEFAULT_UNDO_WINDOW)
        .await
        .unwrap();
    engine
        .start(account, Session::single(fake.clone()), DEFAULT_POLL)
        .unwrap();
    run_for(10).await;
    let once: Vec<Action> = (1..=50).map(archive).collect();
    assert_eq!(fake.script().applied, once);
    assert_eq!(fake.calls("apply").len(), 51, "only the cut one went again");
}

/// Changes that wait for their time, for a sync or for the person are no work for a slice: the
/// round goes on to its sync. This test has the real clock, so a loop without an end fails.
#[tokio::test]
async fn changes_that_cannot_go_now_end_the_local_work() {
    let fake = Fake::new(imap_folders());
    let t = setup(imap_account(), fake.clone()).await;
    let queue = wait_in_queue(&t, (1..=3).map(archive));
    queue
        .execute_batch(
            "UPDATE actions SET next_at = (unixepoch() + 3600) * 1000 WHERE remote_id = 'm1';
             UPDATE actions SET state = 'held' WHERE remote_id = 'm2';
             UPDATE actions SET state = 'failed' WHERE remote_id = 'm3';",
        )
        .unwrap();
    t.start();
    timeout(Duration::from_secs(10), async {
        while fake.calls("sync").is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the local work ended");
    assert!(fake.calls("apply").is_empty());
}

/// A draft that the server does not take now does not stop a large change after one slice, and
/// it does not go up again with each slice.
#[tokio::test(start_paused = true)]
async fn a_draft_that_fails_does_not_stop_a_large_change() {
    let t = synced(100).await;
    t.fake.script().mirror_answers = std::iter::repeat_n(Err(bug()), 50).collect();
    t.engine.save_editor(edited(&t), None).await.unwrap();
    wait_in_queue(&t, (1..=100).map(archive));
    sleep(CHANGE * 100 + Duration::from_secs(1)).await;
    assert_eq!(t.fake.script().applied.len(), 100);
    assert_eq!(
        t.fake.calls("mirror").len(),
        2,
        "after the first slice and after the last one"
    );
}
