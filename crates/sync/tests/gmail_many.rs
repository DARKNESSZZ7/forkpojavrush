//! Large changes of a Gmail Account, from the person's change to the labels at Gmail and back. In
//! real time, because the requests have a real server.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::gmail::{BatchTrash, FakeMailbox, Trouble, UnknownIds};
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::model::{FlagChanges, FolderId, MessageId, ThreadId};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::Action;
use hyperbox_core::contract::store::Page;
use hyperbox_sync::{Change, DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Mark};
use rusqlite::Connection;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};

const BATCH: &str = "POST messages/batchModify";
const STARRED: FlagChanges = FlagChanges {
    seen: None,
    starred: Some(true),
    answered: None,
};

type State = BTreeMap<String, Vec<String>>;

/// A Gmail Account with Messages 1 to `n` in the Inbox, unread, at Gmail and in the store.
async fn synced(n: u32) -> (Synced, FakeMailbox) {
    let gmail = FakeMailbox::start();
    let history = {
        let mut mailbox = gmail.mailbox();
        mailbox.labels.insert("Label_1".into());
        for n in 1..=n {
            mailbox.add(&format!("m{n}"), &["INBOX", "UNREAD"]);
        }
        mailbox.history_id()
    };
    // A first sync from Gmail waits for its quota: 20 units for each Message.
    let fake = Fake::new(gmail_folders());
    let cursor = format!("history:{history}");
    fake.page((1..=n).map(inbox).collect(), &cursor, false);
    let files = tempfile::tempdir().unwrap();
    let mut t = setup_on(gmail_account(), fake, file_store(&files)).await;
    t.start();
    until(async || state(&t).await.len() == n as usize).await;
    t.engine.shutdown().await;
    let queue = t.dir.path().join("queue.sqlite3");
    t.engine = Engine::open(file_store(&files), queue, DEFAULT_UNDO_WINDOW)
        .await
        .unwrap();
    let synced = Synced {
        setup: t,
        _files: files,
    };
    (synced, gmail)
}

struct Synced {
    setup: Setup,
    _files: TempDir,
}

impl std::ops::Deref for Synced {
    type Target = Setup;

    fn deref(&self) -> &Setup {
        &self.setup
    }
}

fn connect(t: &Setup, gmail: &FakeMailbox) {
    let session = Session::single(Arc::new(gmail.source()));
    t.engine.start(t.account, session, DEFAULT_POLL).unwrap();
}

async fn until(ready: impl AsyncFn() -> bool) {
    let wait = async {
        while !ready().await {
            sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(Duration::from_secs(40), wait)
        .await
        .expect("in time");
}

/// The labels that the store knows, of each Message.
async fn state(t: &Setup) -> State {
    let account = t.account;
    t.engine
        .read(move |store| {
            let folders = store.folders(account)?;
            let mut state = State::new();
            for id in store.remote_ids(account)? {
                let (flags, places) = store.message_state(account, &id)?.unwrap();
                let mut labels: Vec<String> = (folders.iter())
                    .filter(|f| places.contains(&f.id) && f.remote_id != "STARRED")
                    .map(|f| f.remote_id.clone())
                    .collect();
                if flags.starred {
                    labels.push("STARRED".into());
                }
                if !flags.seen {
                    labels.push("UNREAD".into());
                }
                labels.sort();
                state.insert(id, labels);
            }
            Ok(state)
        })
        .await
        .unwrap()
}

fn server(gmail: &FakeMailbox) -> State {
    let mailbox = gmail.mailbox();
    let labels = mailbox.messages.iter();
    labels
        .map(|(id, labels)| (id.clone(), labels.iter().cloned().collect()))
        .collect()
}

fn waiting(t: &Setup) -> i64 {
    Connection::open(t.dir.path().join("queue.sqlite3"))
        .unwrap()
        .query_row("SELECT count(*) FROM actions", [], |r| r.get(0))
        .unwrap()
}

/// Every change went out and a sync came after it: the store shows what Gmail has.
async fn settled(t: &Setup, gmail: &FakeMailbox) {
    until(async || waiting(t) == 0).await;
    t.engine.wake(t.account);
    until(async || state(t).await == server(gmail)).await;
}

async fn mail(t: &Setup) -> Vec<(ThreadId, MessageId, Vec<FolderId>)> {
    let rows = t.threads(Default::default()).await;
    let threads: Vec<ThreadId> = rows.iter().map(|row| row.id).collect();
    t.engine
        .read(move |store| {
            let mut mail = Vec::new();
            for thread in threads {
                for (meta, _) in store.thread(thread)? {
                    mail.push((thread, meta.id, meta.folders));
                }
            }
            Ok(mail)
        })
        .await
        .unwrap()
}

async fn star_all(t: &Setup) {
    let threads = t.threads(Default::default()).await;
    let metas = t
        .engine
        .read(move |store| {
            let mut metas = Vec::new();
            for row in threads {
                metas.extend(store.thread(row.id)?.into_iter().map(|(meta, _)| meta));
            }
            Ok(metas)
        })
        .await
        .unwrap();
    let marks = metas.into_iter().map(|meta| Mark::new(meta, STARRED));
    t.engine.mark(marks.collect()).await.unwrap();
}

async fn trash_all(t: &Setup) {
    for (thread, ..) in mail(t).await {
        t.engine.trash(thread).await.unwrap();
    }
}

/// Another program deleted some of the Messages, or Gmail does not do what this app thinks.
#[tokio::test(flavor = "multi_thread")]
async fn each_answer_of_gmail_ends_in_what_gmail_has() {
    for (unknown_ids, batch_trash) in [
        (UnknownIds::Refuse, BatchTrash::Works),
        (UnknownIds::Skip, BatchTrash::Works),
        (UnknownIds::Skip, BatchTrash::Ignored),
        (UnknownIds::Refuse, BatchTrash::Refused),
    ] {
        let (t, gmail) = synced(60).await;
        star_all(&t).await;
        trash_all(&t).await;
        {
            let mut mailbox = gmail.mailbox();
            mailbox.unknown_ids = unknown_ids;
            mailbox.batch_trash = batch_trash;
            for id in ["m7", "m40", "m41"] {
                mailbox.delete(id);
            }
            // Another program changes another label at the same time.
            mailbox.change("m20", &["Label_1"], &[]);
            mailbox.change("m21", &[], &["UNREAD"]);
        }
        connect(&t, &gmail);
        settled(&t, &gmail).await;
        let end = state(&t).await;
        assert_eq!(end.len(), 57, "{unknown_ids:?}, {batch_trash:?}");
        assert!(end.values().all(|labels| labels.contains(&"TRASH".into())));
        assert!(
            end.values()
                .all(|labels| labels.contains(&"STARRED".into()))
        );
        assert_eq!(end["m20"], ["Label_1", "STARRED", "TRASH", "UNREAD"]);
        assert_eq!(end["m21"], ["STARRED", "TRASH"]);
        assert!(gmail.mailbox().count(BATCH) > 0);
        t.engine.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_queue_sends_the_rest_again_after_an_error() {
    for trouble in [
        Trouble::Status(429, Some(2), "rateLimitExceeded"),
        Trouble::Status(403, Some(2), "userRateLimitExceeded"),
        Trouble::Status(500, None, "backendError"),
        Trouble::Status(400, None, "invalidArgument"),
        Trouble::Cut,
    ] {
        let (t, gmail) = synced(60).await;
        star_all(&t).await;
        gmail.mailbox().trouble.extend([(1, trouble), (6, trouble)]);
        connect(&t, &gmail);
        let sent = async || waiting(&t) == 0;
        while !sent().await {
            // An Account that waits after a lost connection goes on when the network is back.
            t.engine.network_available();
            sleep(Duration::from_millis(500)).await;
        }
        settled(&t, &gmail).await;
        let starred = |labels: &&Vec<String>| labels.contains(&"STARRED".into());
        let count = state(&t).await.values().filter(starred).count();
        // A Message that Gmail refuses alone is not starred, here and at Gmail.
        let refused = matches!(trouble, Trouble::Status(400, ..));
        assert!(
            count == 60 || refused && count >= 58,
            "{trouble:?}: {count}"
        );
        t.engine.shutdown().await;
    }
}

/// The person takes a large change back while a part of it is at Gmail.
#[tokio::test(flavor = "multi_thread")]
async fn undo_while_the_change_goes_out() {
    let (t, gmail) = synced(200).await;
    let before = state(&t).await;
    let mail = mail(&t).await;
    gmail.mailbox().delay = Duration::from_millis(100);
    connect(&t, &gmail);
    trash_all(&t).await;
    until(async || {
        let trashed = server(&gmail)
            .values()
            .filter(|l| l.contains(&"TRASH".into()))
            .count();
        trashed > 0
    })
    .await;
    let back = mail.into_iter().map(|(_, id, folders)| (id, folders));
    t.engine.restore(back.collect()).await.unwrap();
    settled(&t, &gmail).await;
    assert_eq!(state(&t).await, before);
    t.engine.shutdown().await;
}

/// Puts a change of Messages 1 to `n` into the queue in one step, and the Messages at Gmail.
fn wait_in_queue(t: &Setup, gmail: &FakeMailbox, n: u32, change: fn(String) -> Action) {
    let mut queue = Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
    let tx = queue.transaction().unwrap();
    for n in 1..=n {
        let id = format!("m{n}");
        let labels = ["INBOX", "UNREAD"].map(str::to_owned);
        gmail.mailbox().messages.insert(id.clone(), labels.into());
        let job = serde_json::json!({ "Apply": change(id.clone()) }).to_string();
        tx.execute(
            "INSERT INTO actions (account, remote_id, job) VALUES (?, ?, ?)",
            rusqlite::params![t.account.0, id, job],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

/// The wait for the quota, 50 units at 80 a second, does not keep the groups small. The reads that
/// run at the same time use the quota too, which makes that wait uneven: the groups take some more
/// requests to grow.
#[tokio::test(flavor = "multi_thread")]
async fn thousands_of_changes_are_a_few_requests() {
    let star = |remote_id| Action::SetFlags {
        remote_id,
        changes: STARRED,
    };
    let trash = |remote_id| Action::Trash { remote_id };
    for change in [star as fn(String) -> Action, trash] {
        let (t, gmail) = synced(1).await;
        wait_in_queue(&t, &gmail, 5000, change);
        gmail.mailbox().delay = Duration::from_millis(150);
        connect(&t, &gmail);
        until(async || waiting(&t) == 0).await;
        let sizes = gmail.mailbox().batches.clone();
        // The part of the quota that stays for the person can stop the growth at 768.
        let large = sizes.iter().any(|size| *size >= 500);
        assert!(sizes.len() <= 30 && large, "{sizes:?}");
        let state = server(&gmail);
        let done = |l: &Vec<String>| l.iter().any(|l| l == "STARRED" || l == "TRASH");
        assert!(state.len() == 5000 && state.values().all(done));
        t.engine.shutdown().await;
    }
}

/// A large selection gets one more label while the computer is offline, and Hyperbox starts again
/// before the connection is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_for_many_threads_waits_for_the_connection() {
    let (mut t, gmail) = synced(1000).await;
    let label = t.folder_id("Label_1").await;
    let page = Page {
        before: None,
        limit: 1000,
    };
    let all = (t.engine).read(move |store| store.threads(&Default::default(), page));
    let changes: Vec<Change> = (all.await.unwrap().iter())
        .map(|row| Change::Folders {
            thread: row.id,
            add: vec![label],
            remove: Vec::new(),
        })
        .collect();
    assert_eq!(changes.len(), 1000);
    let results = t.engine.change(changes).await.unwrap();
    assert!(
        results
            .iter()
            .all(|r| matches!(r, Ok(moved) if moved.len() == 1))
    );
    t.setup.engine.shutdown().await;

    let queue = t.dir.path().join("queue.sqlite3");
    t.setup.engine = Engine::open(file_store(&t._files), queue, DEFAULT_UNDO_WINDOW)
        .await
        .unwrap();
    assert!(
        !server(&gmail)
            .values()
            .any(|l| l.contains(&"Label_1".into()))
    );
    connect(&t, &gmail);
    settled(&t, &gmail).await;
    assert!(
        server(&gmail)
            .values()
            .all(|l| l.contains(&"Label_1".into()))
    );
    let sizes = gmail.mailbox().batches.clone();
    assert!(sizes.len() <= 40, "{sizes:?}");
    t.engine.shutdown().await;
}

/// One request for each label, however many emails have it, also the ones that are not here. The
/// sync after it reads no email again.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_label_with_many_emails_is_one_request_for_each_label() {
    const HERE: u32 = 400;
    const AT_GMAIL: u32 = 2_000;
    let tree = ["Label_w", "Label_w1", "Label_w2", "Label_w3"];
    let (t, gmail) = synced(HERE).await;
    {
        let mut mailbox = gmail.mailbox();
        for (id, name) in tree.iter().zip(["Work", "Work/1", "Work/2", "Work/3"]) {
            mailbox.labels.insert((*id).into());
            let name = [("name".to_owned(), name.into())];
            (mailbox.label_settings).insert((*id).into(), name.into_iter().collect());
        }
        for n in 1..=AT_GMAIL {
            let label = tree[n as usize % 4];
            if n <= HERE {
                mailbox.change(&format!("m{n}"), &[label], &[]);
            } else {
                // From before the sync, so Hyperbox does not hear of it.
                let labels = ["STARRED", label].map(String::from);
                mailbox.messages.insert(format!("m{n}"), labels.into());
            }
        }
    }
    let mut without: State = server(&gmail);
    for labels in without.values_mut() {
        labels.retain(|label| !tree.contains(&label.as_str()));
    }
    let here = |all: &State| -> State {
        let here = |id: &str| id[1..].parse::<u32>().unwrap() <= HERE;
        let all = all.iter().filter(|(id, _)| here(id));
        all.map(|(id, labels)| (id.clone(), labels.clone()))
            .collect()
    };
    connect(&t, &gmail);
    until(async || state(&t).await == here(&server(&gmail))).await;
    gmail.mailbox().count_from_now();

    let work = t.folder_id("Label_w").await;
    let deleted = t.engine.delete_folder(t.account, work).await.unwrap();
    assert!(state(&t).await == here(&without), "at once");
    sleep(Duration::from_millis(500)).await;
    assert_eq!(gmail.mailbox().count("DELETE labels/*"), 0);
    let over = t.engine.end_folder_undo(t.account, &deleted);
    over.await.unwrap();
    until(async || server(&gmail) == without).await;
    t.engine.wake(t.account);
    sleep(Duration::from_secs(1)).await;
    let requests = gmail.mailbox().requests.clone();
    let count = |start: &str| requests.iter().filter(|r| r.starts_with(start)).count();
    assert_eq!(count("DELETE labels/"), 4);
    assert_eq!(count("GET messages"), 0, "{requests:?}");
    assert!(requests.len() < 40, "{requests:?}");
    assert!(state(&t).await == here(&without));
    t.engine.shutdown().await;
}
