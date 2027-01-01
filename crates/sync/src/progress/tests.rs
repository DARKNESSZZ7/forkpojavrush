use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use hyperbox_conformance::engine::outlook_account;
use hyperbox_conformance::mail::{Fake, imap_folders, inbox};
use hyperbox_core::contract::Error;
use hyperbox_core::contract::session::Session;
use hyperbox_store::SqliteStore;

use super::*;
use crate::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine};

/// Says that a future can go on, and does not poll it.
#[derive(Default)]
struct Ready(AtomicBool);

impl Wake for Ready {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The Read lane has the numbers of a change that still waits, and before it tells them the last
/// answer comes and the Changes lane tells the end.
#[tokio::test]
async fn no_lane_tells_a_change_after_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(
        Box::new(SqliteStore::open(dir.path().join("mail.sqlite")).unwrap()),
        dir.path().join("queue.sqlite"),
        DEFAULT_UNDO_WINDOW,
    )
    .await
    .unwrap();
    let account = engine.add_account(outlook_account()).await.unwrap();
    let fake = Fake::new(imap_folders());
    fake.page(vec![inbox(1)], "c1", false);
    let session = Session::single(fake);
    engine.start(account, session, DEFAULT_POLL).unwrap();
    let worker = Arc::clone(&engine.loops().running[&account].worker);
    let synced = async {
        while worker.synced.all().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    (tokio::time::timeout(Duration::from_secs(20), synced).await).expect("the first sync");
    assert!(worker.two_lanes());

    let run = |sql: &'static str| {
        worker
            .db
            .call(move |s| s.queue.conn.execute_batch(sql).db())
    };
    let id = (worker.db)
        .call(move |s| {
            let read = FolderChange::Read;
            start(&s.queue.conn, account, FolderId(1), read, 0, None)
        })
        .await
        .unwrap();
    assert_eq!(id.id, 1);
    run("INSERT INTO actions (account, job, state, change)
         SELECT account, '{}', 'held', id FROM folder_changes, (SELECT 1 UNION SELECT 2)")
    .await
    .unwrap();
    let mut events = engine.events();

    // The store is busy until the first look at the Read lane, so its answer comes after that.
    let (busy, mut is_busy) = tokio::sync::mpsc::unbounded_channel();
    let (free, wait) = std::sync::mpsc::channel::<()>();
    let db = worker.db.clone();
    let holder = tokio::spawn(async move {
        db.call(move |_| {
            busy.send(()).unwrap();
            wait.recv().unwrap();
            Ok(())
        })
        .await
    });
    is_busy.recv().await.unwrap();

    let ready = Arc::new(Ready::default());
    let waker = Waker::from(Arc::clone(&ready));
    let mut read_lane = pin!(worker.tell_progress(true));
    let first = read_lane.as_mut().poll(&mut Context::from_waker(&waker));
    assert_eq!(first, Poll::Pending);
    free.send(()).unwrap();
    holder.await.unwrap().unwrap();
    while !ready.0.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    run("DELETE FROM actions; UPDATE folder_changes SET done = 2")
        .await
        .unwrap();
    *worker.refused() = Some(Error::Rejected("no permission".into()));
    let mut changes_lane = pin!(worker.tell_end_of_queue());
    // It waits for the other one: then only the order of the two below is left.
    let alone = tokio::time::timeout(Duration::from_millis(200), changes_lane.as_mut()).await;
    read_lane.await;
    if alone.is_err() {
        changes_lane.await;
    }

    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            Event::LargeChange(change) => {
                assert_eq!(change.id, id);
                told.push(Some((change.done, change.ended)));
            }
            Event::DeleteRefused { .. } => told.push(None),
            _ => {}
        }
    }
    assert_eq!(told, [Some((0, false)), None, Some((2, true))]);
    engine.shutdown().await;
}
