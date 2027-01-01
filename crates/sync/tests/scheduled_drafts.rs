//! A scheduled Message is a draft on the server until its time: another device can send it first.

use std::time::{SystemTime, UNIX_EPOCH};

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{Address, Draft, Flags, FolderRole};
use hyperbox_core::contract::source::{Change, RemoteMessage};
use hyperbox_sync::{
    DEFAULT_UNDO_WINDOW, EditorDraft, Engine, Event, OutboxId, OutboxState, Watch,
};

const HOUR: u64 = 3600;
const KEY: &str = "44444444-1234-4123-8123-444444444444";
const HELD: &str =
    "Another device sent, changed or deleted this draft. Check Sent before you retry.";

fn draft() -> Draft {
    let person = |email: &str| Address {
        name: None,
        email: email.into(),
    };
    Draft {
        from: Some(person("omar@example.org")),
        to: vec![person("lina@example.com")],
        subject: "The offer".into(),
        text: "The price is 100.".into(),
        ..Draft::default()
    }
}

/// A draft in the Drafts Folder of the server.
fn copy(remote_id: &str, raw: Vec<u8>) -> Change {
    Change::New(RemoteMessage {
        remote_id: remote_id.into(),
        provider_thread: None,
        folders: vec!["Drafts".into()],
        flags: Flags {
            draft: true,
            seen: true,
            ..Flags::default()
        },
        received: None,
        raw,
    })
}

async fn online() -> Setup {
    let mut folders = imap_folders();
    folders.push(folder("Drafts", "Drafts", Some(FolderRole::Drafts)));
    let t = setup(imap_account(), Fake::new(folders)).await;
    t.start();
    run_for(2).await;
    t
}

fn editor(t: &Setup) -> EditorDraft {
    EditorDraft {
        key: KEY.into(),
        account: t.account,
        revision: 1,
        updated: 100,
        editor: "1".into(),
        summary: String::new(),
        content: draft(),
    }
}

/// Hyperbox saved the draft, and the last sync brought its server copy `remote-1`.
async fn saved(t: &Setup) -> Vec<u8> {
    t.engine.save_editor(editor(t), None).await.unwrap();
    t.engine.wake(t.account);
    run_for(2).await;
    let raw = t.fake.script().mirrored[0].1.clone().unwrap();
    t.fake
        .page(vec![copy("remote-1", raw.clone())], "copy", false);
    t.engine.wake(t.account);
    run_for(2).await;
    raw
}

/// Sends the draft, in an hour when it is `scheduled`.
async fn send(t: &Setup, scheduled: bool) -> OutboxId {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    // The time of the test runs ahead of the clock by less than two minutes here.
    let at = scheduled.then(|| (now.as_secs() + 120 + HOUR) as i64);
    let watch = Watch::default();
    (t.engine)
        .send_editor(KEY.into(), t.account, draft(), None, at, watch, None)
        .await
        .unwrap()
}

async fn outbox(t: &Setup) -> Vec<OutboxState> {
    let items = t.engine.outbox().await.unwrap();
    items.into_iter().map(|i| i.state).collect()
}

fn sent(t: &Setup) -> usize {
    t.fake.script().sent.len()
}

#[tokio::test(start_paused = true)]
async fn a_scheduled_draft_that_left_drafts_is_held_until_the_person_retries() {
    let trashed = Change::Folders {
        remote_id: "remote-1".into(),
        folders: vec!["Trash".into()],
    };
    let gone = Change::Deleted {
        remote_id: "remote-1".into(),
    };
    for change in [trashed, gone] {
        let mut t = online().await;
        saved(&t).await;
        let id = send(&t, true).await;
        t.fake.page(vec![change.clone()], "sent-elsewhere", false);
        run_for(2 * HOUR).await;
        assert_eq!(sent(&t), 0, "{change:?}");
        assert_eq!(outbox(&t).await, [OutboxState::Failed(HELD.into())]);
        let told = |e: &Event| {
            matches!(
                e,
                Event::SendFailed {
                    retrying: false,
                    ..
                }
            )
        };
        assert_eq!(t.events().iter().filter(|e| told(e)).count(), 1);

        t.engine.send_now(id).await.unwrap();
        run_for(60).await;
        assert_eq!(sent(&t), 1, "{change:?}");
        assert_eq!(outbox(&t).await, []);
    }
}

/// The draft of another program is known by its id only.
#[tokio::test(start_paused = true)]
async fn a_scheduled_draft_of_another_program_that_is_gone_is_held() {
    for gone in [true, false] {
        let t = online().await;
        t.fake.page(vec![copy("web-1", raw(1))], "web", false);
        t.engine.wake(t.account);
        run_for(2).await;
        let import = t.engine.import_editor(editor(&t), draft(), "web-1".into());
        import.await.unwrap();
        send(&t, true).await;
        if gone {
            let remote_id = "web-1".into();
            t.fake
                .page(vec![Change::Deleted { remote_id }], "gone", false);
        }
        run_for(2 * HOUR).await;
        assert_eq!(sent(&t), usize::from(!gone));
        assert_eq!(outbox(&t).await.len(), usize::from(gone));
    }
}

/// The server can give the copy of Hyperbox a new id.
#[tokio::test(start_paused = true)]
async fn a_scheduled_draft_leaves_while_its_copy_is_in_drafts() {
    for renamed in [false, true] {
        let t = online().await;
        let raw = saved(&t).await;
        send(&t, true).await;
        if renamed {
            let remote_id = "remote-1".into();
            let changes = vec![Change::Deleted { remote_id }, copy("other-7", raw)];
            t.fake.page(changes, "renamed", false);
        }
        run_for(HOUR - 60).await;
        assert_eq!(sent(&t), 0, "before its time");
        run_for(300).await;
        assert_eq!(sent(&t), 1, "renamed: {renamed}");
        assert_eq!(outbox(&t).await, []);
    }
}

/// Without a sync since its time nothing says whether the draft is still there.
#[tokio::test(start_paused = true)]
async fn a_scheduled_draft_waits_for_a_sync_that_works() {
    let t = online().await;
    saved(&t).await;
    send(&t, true).await;
    let failure = || Err(Error::Offline("the connection broke".into()));
    // The connection breaks between the last sync before its time and its time.
    run_for(HOUR + 75).await;
    assert_eq!(sent(&t), 0, "before its time");
    t.fake.script().pages.extend((0..5).map(|_| failure()));
    run_for(60).await;
    assert_eq!((sent(&t), outbox(&t).await), (0, vec![OutboxState::Queued]));
    run_for(HOUR).await;
    assert_eq!((sent(&t), outbox(&t).await), (1, vec![]));
}

/// The mail syncs, but an action of the person fails each time.
#[tokio::test(start_paused = true)]
async fn a_scheduled_draft_leaves_while_an_action_fails() {
    let t = online().await;
    t.fake.page(vec![inbox(5)], "five", false);
    saved(&t).await;
    send(&t, true).await;
    run_for(HOUR - 60).await;
    let (thread, _) = t.find(5).await;
    let refuse = || Err(Error::Offline("the action failed".into()));
    let refusals = (0..10_000).map(|_| refuse());
    t.fake.script().apply_answers.extend(refusals);
    t.engine.trash(thread).await.unwrap();
    run_for(HOUR).await;
    assert_eq!((sent(&t), outbox(&t).await), (1, vec![]));
}

/// The clock went back after the upload, so no sync is newer than the copy.
#[tokio::test(start_paused = true)]
async fn a_scheduled_draft_leaves_after_the_clock_went_back() {
    let t = online().await;
    saved(&t).await;
    send(&t, true).await;
    let queue = rusqlite::Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
    let late = "UPDATE draft_mirrors SET uploaded_at = uploaded_at + 4 * 3600";
    assert_eq!(queue.execute(late, []).unwrap(), 1);
    run_for(HOUR + 75).await;
    let syncs = t.fake.calls("sync").len();
    run_for(120).await;
    assert_eq!((sent(&t), outbox(&t).await), (1, vec![]));
    assert!(t.fake.calls("sync").len() - syncs < 10);
}

/// It does not wait for the next poll.
#[tokio::test(start_paused = true)]
async fn a_scheduled_draft_leaves_on_time() {
    let (wall, start) = (SystemTime::now(), tokio::time::Instant::now());
    let t = online().await;
    saved(&t).await;
    send(&t, true).await;
    let due = t.engine.outbox().await.unwrap()[0].send_at_ms;
    while sent(&t) == 0 {
        run_for(1).await;
    }
    let now = (wall + start.elapsed()).duration_since(UNIX_EPOCH).unwrap();
    let late = now.as_millis() as i64 - due;
    assert!(late.abs() < 3_000, "{late} ms late");
}

#[tokio::test(start_paused = true)]
async fn a_send_without_a_time_waits_for_no_sync() {
    let t = online().await;
    saved(&t).await;
    let syncs = t.fake.calls("sync").len();
    send(&t, false).await;
    run_for(20).await;
    assert_eq!((sent(&t), t.fake.calls("sync").len()), (1, syncs));
}

/// From here no sync works. Sending still does.
fn no_sync(t: &Setup) {
    let failure = || Err(Error::Offline("the connection broke".into()));
    t.fake.script().pages.extend((0..10_000).map(|_| failure()));
}

/// A person who presses Send does not wait for a sync.
#[tokio::test(start_paused = true)]
async fn a_retry_of_a_refused_message_leaves_while_no_sync_works() {
    let t = online().await;
    saved(&t).await;
    let refused = Err(Error::Rejected("not now".into()));
    t.fake.script().send_answers.push_back(refused);
    let id = send(&t, false).await;
    run_for(20).await;
    assert!(matches!(outbox(&t).await[..], [OutboxState::Failed(_)]));
    no_sync(&t);
    run_for(300).await;
    let before = sent(&t);
    t.engine.send_now(id).await.unwrap();
    run_for(60).await;
    assert_eq!((sent(&t) - before, outbox(&t).await), (1, vec![]));
}

#[tokio::test(start_paused = true)]
async fn send_now_on_a_scheduled_message_leaves_while_no_sync_works() {
    let t = online().await;
    saved(&t).await;
    let id = send(&t, true).await;
    no_sync(&t);
    run_for(300).await;
    assert_eq!(sent(&t), 0, "before its time");
    t.engine.send_now(id).await.unwrap();
    run_for(60).await;
    assert_eq!((sent(&t), outbox(&t).await), (1, vec![]));
}

/// The quit question holds the undo window of a send that just started. A message for later stays.
#[tokio::test(start_paused = true)]
async fn send_now_and_quit_leaves_while_no_sync_works() {
    let t = online().await;
    saved(&t).await;
    no_sync(&t);
    let id = send(&t, false).await;
    t.engine.set_undo_held(id, true).await.unwrap();
    run_for(120).await;
    assert_eq!((sent(&t), outbox(&t).await), (0, vec![OutboxState::Queued]));
    t.engine.send_all_queued_now().await.unwrap();
    run_for(60).await;
    assert_eq!((sent(&t), outbox(&t).await), (1, vec![]));
}

/// The last sync that worked said that the draft is gone: Hyperbox asks once, also when no sync
/// works now.
#[tokio::test(start_paused = true)]
async fn send_now_is_held_once_when_the_draft_is_known_to_be_gone() {
    let t = online().await;
    saved(&t).await;
    let id = send(&t, true).await;
    let remote_id = "remote-1".into();
    t.fake
        .page(vec![Change::Deleted { remote_id }], "gone", false);
    t.engine.wake(t.account);
    run_for(2).await;
    no_sync(&t);
    t.engine.send_now(id).await.unwrap();
    run_for(60).await;
    let held = vec![OutboxState::Failed(HELD.into())];
    assert_eq!((sent(&t), outbox(&t).await), (0, held));
    t.engine.send_now(id).await.unwrap();
    run_for(60).await;
    assert_eq!((sent(&t), outbox(&t).await), (1, vec![]));
}

/// A send that gets a time while it can be undone is scheduled from then on.
#[tokio::test(start_paused = true)]
async fn a_send_that_gets_a_time_waits_for_a_sync() {
    let t = online().await;
    saved(&t).await;
    let id = send(&t, false).await;
    let at = t.engine.outbox().await.unwrap()[0].send_at + HOUR as i64;
    t.engine.reschedule(id, at).await.unwrap();
    no_sync(&t);
    run_for(3 * HOUR).await;
    assert_eq!((sent(&t), outbox(&t).await), (0, vec![OutboxState::Queued]));
}

/// An older Hyperbox saved the message, and its queue file does not say that a person chose a time.
#[tokio::test(start_paused = true)]
async fn a_message_that_an_older_version_scheduled_waits_for_a_sync() {
    let t = online().await;
    saved(&t).await;
    send(&t, true).await;
    let file = t.dir.path().join("queue.sqlite3");
    let queue = rusqlite::Connection::open(&file).unwrap();
    queue.execute_batch("DROP TABLE scheduled").unwrap();
    drop(queue);
    let store = Box::new(hyperbox_store::SqliteStore::in_memory().unwrap());
    drop(
        Engine::open(store, &file, DEFAULT_UNDO_WINDOW)
            .await
            .unwrap(),
    );
    no_sync(&t);
    run_for(3 * HOUR).await;
    assert_eq!((sent(&t), outbox(&t).await), (0, vec![OutboxState::Queued]));
}
