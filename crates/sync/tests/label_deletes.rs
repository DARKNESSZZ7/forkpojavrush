//! Delete a folder in an account where the folders are labels (Gmail): the request waits for the
//! end of Undo, and Undo brings the labels back to their emails.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::model::{AccountId, FolderId};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Change, FolderRights, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_sync::{
    AccountState, DEFAULT_POLL, DEFAULT_UNDO_WINDOW, DeletedFolder, Engine, Event,
};

fn label(id: &str, name: &str, parent: Option<&str>) -> RemoteFolder {
    RemoteFolder {
        parent: parent.map(str::to_owned),
        ..folder(id, name, None)
    }
}

/// "Work" with "2026" inside, and "Travel" (`Label_1`).
fn labels() -> Vec<RemoteFolder> {
    let mut list = gmail_folders();
    list.push(label("L_work", "Work", None));
    list.push(label("L_2026", "2026", Some("L_work")));
    list
}

fn mail(n: u32, labels: &[&str]) -> Change {
    new(n, labels, Default::default(), None)
}

/// Email 1 has the two labels and the Inbox, 2 only "2026", 3 only "Travel".
async fn synced() -> Setup {
    let fake = Fake::new(labels());
    fake.script().labels = true;
    let emails = vec![
        mail(1, &["INBOX", "L_work", "L_2026"]),
        mail(2, &["L_2026"]),
        mail(3, &["Label_1"]),
    ];
    fake.page(emails, "c1", false);
    let t = setup(gmail_account(), fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn sync_now(t: &Setup) {
    t.engine.wake(t.account);
    run_for(1).await;
}

async fn delete(t: &Setup, id: &str) -> DeletedFolder {
    let id = t.folder_id(id).await;
    t.engine.delete_folder(t.account, id).await.unwrap()
}

/// The person can no longer press Undo.
async fn over(t: &Setup, deleted: &DeletedFolder) {
    assert!(deleted.labels.is_some(), "a label");
    let over = t.engine.end_folder_undo(t.account, deleted);
    over.await.unwrap();
    run_for(1).await;
}

async fn undo(t: &Setup, deleted: &DeletedFolder) -> Result<Vec<(FolderId, FolderId)>> {
    t.engine.restore_folder(t.account, deleted).await
}

/// The labels of email `n`, by their ids on the server.
async fn labels_of(t: &Setup, n: u32) -> Vec<String> {
    let folders = t.find(n).await.1.folders;
    let all = names_in(&t.engine, t.account).await;
    let name = |id: &FolderId| all.iter().find(|(of, _)| of == id).unwrap().1.clone();
    let mut names: Vec<String> = folders.iter().map(name).collect();
    names.sort();
    names
}

async fn names_in(engine: &Engine, account: AccountId) -> Vec<(FolderId, String)> {
    let folders = engine.read(move |s| s.folders(account)).await.unwrap();
    folders.into_iter().map(|f| (f.id, f.remote_id)).collect()
}

async fn has(t: &Setup, label: &str) -> bool {
    let all = names_in(&t.engine, t.account).await;
    all.iter().any(|(_, name)| name == label)
}

fn on_server(fake: &Fake, id: &str) -> bool {
    fake.script().folders.iter().any(|f| f.remote_id == id)
}

fn asked(fake: &Fake) -> Vec<String> {
    fake.script().trashed.clone()
}

/// The deletes that wait, and the emails that the queue file keeps for them.
fn waiting(dir: &tempfile::TempDir) -> (i64, i64) {
    let queue = rusqlite::Connection::open(dir.path().join("queue.sqlite3")).unwrap();
    let count = |table: &str| {
        let sql = format!("SELECT count(*) FROM {table}");
        queue.query_row(&sql, [], |r| r.get(0)).unwrap()
    };
    (count("label_deletes"), count("label_delete_emails"))
}

fn refusals(events: &[Event]) -> Vec<String> {
    let refusal = |e: &Event| match e {
        Event::FolderDeleteRefused { name, .. } => Some(name.clone()),
        _ => None,
    };
    events.iter().filter_map(refusal).collect()
}

fn no() -> Result<()> {
    Err(Error::Rejected("no".into()))
}

fn broken() -> Result<()> {
    Err(Error::Server {
        message: "503".into(),
        retry_after: None,
    })
}

#[tokio::test(start_paused = true)]
async fn the_labels_go_at_once_and_the_emails_stay() {
    let mut t = synced().await;
    let deleted = delete(&t, "L_work").await;
    assert!(!has(&t, "L_work").await && !has(&t, "L_2026").await);
    assert_eq!(labels_of(&t, 1).await, ["INBOX"]);
    assert!(labels_of(&t, 2).await.is_empty());
    assert_eq!(labels_of(&t, 3).await, ["Label_1"]);

    // While Undo is there, no request goes out and a list does not bring them back.
    for _ in 0..3 {
        run_for(60).await;
        sync_now(&t).await;
        assert!(!has(&t, "L_work").await && !has(&t, "L_2026").await);
    }
    assert!(asked(&t.fake).is_empty());
    assert_eq!(waiting(&t.dir), (1, 3));

    over(&t, &deleted).await;
    assert_eq!(asked(&t.fake), ["L_work"]);
    assert_eq!(waiting(&t.dir), (0, 0));
    assert!(!on_server(&t.fake, "L_2026"));
    let late = undo(&t, &deleted).await;
    assert!(matches!(late, Err(Error::Rejected(_))), "{late:?}");

    // A page and a list from before the delete.
    t.fake.script().folders = labels();
    let old = vec![
        mail(1, &["INBOX", "L_work", "L_2026"]),
        mail(4, &["L_2026"]),
    ];
    t.fake.page(old, "c2", false);
    sync_now(&t).await;
    assert!(!has(&t, "L_work").await && !has(&t, "L_2026").await);
    assert_eq!(labels_of(&t, 1).await, ["INBOX"]);
    assert!(labels_of(&t, 4).await.is_empty());
    assert_eq!(t.fake.calls("trash_folder").len(), 1);
    assert!(refusals(&t.events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn undo_brings_the_labels_back() {
    let t = synced().await;
    let deleted = delete(&t, "L_work").await;
    // New mail and a change of another device, while the person looks at the toast.
    let page = vec![mail(2, &["INBOX"]), mail(4, &["INBOX", "L_2026"])];
    t.fake.page(page, "c2", false);
    sync_now(&t).await;
    assert_eq!(labels_of(&t, 4).await, ["INBOX"]);

    let ids = undo(&t, &deleted).await.unwrap();
    assert_eq!(ids.len(), 2);
    let root = ids.iter().find(|(old, _)| *old == deleted.folder).unwrap();
    assert_eq!(t.folder_id("L_work").await, root.1);
    assert_eq!(labels_of(&t, 1).await, ["INBOX", "L_2026", "L_work"]);
    assert_eq!(labels_of(&t, 2).await, ["INBOX"]);
    assert_eq!(labels_of(&t, 4).await, ["INBOX", "L_2026"]);
    assert_eq!(waiting(&t.dir), (0, 0));
    run_for(600).await;
    sync_now(&t).await;
    assert!(asked(&t.fake).is_empty());
    assert!(has(&t, "L_work").await && has(&t, "L_2026").await);

    // The next ids are right in a page too, and a second delete takes them away again.
    t.fake.page(vec![mail(5, &["L_2026"])], "c3", false);
    sync_now(&t).await;
    assert_eq!(labels_of(&t, 5).await, ["L_2026"]);
    let again = delete(&t, "L_work").await;
    over(&t, &again).await;
    assert_eq!(asked(&t.fake), ["L_work"]);
    assert!(labels_of(&t, 5).await.is_empty());
}

/// The list or the page that the server made before the undo comes after it.
#[tokio::test(start_paused = true)]
async fn a_sync_that_runs_over_the_undo() {
    for slow_list in [true, false] {
        let t = synced().await;
        let deleted = delete(&t, "L_work").await;
        t.fake.page(vec![mail(6, &["L_2026"])], "c2", false);
        {
            let mut script = t.fake.script();
            let delay = Some(Duration::from_secs(5));
            match slow_list {
                true => script.folders_delay = delay,
                false => script.sync_delay = delay,
            }
        }
        t.engine.wake(t.account);
        run_for(1).await;
        undo(&t, &deleted).await.unwrap();
        run_for(20).await;
        assert_eq!(labels_of(&t, 6).await, ["L_2026"], "{slow_list}");
        assert_eq!(labels_of(&t, 1).await, ["INBOX", "L_2026", "L_work"]);
    }
}

#[tokio::test(start_paused = true)]
async fn two_deletes_and_their_undos() {
    let t = synced().await;
    let child = delete(&t, "L_2026").await;
    assert_eq!(labels_of(&t, 1).await, ["INBOX", "L_work"]);
    let parent = delete(&t, "L_work").await;
    let refused = undo(&t, &child).await;
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    undo(&t, &parent).await.unwrap();
    assert!(has(&t, "L_work").await && !has(&t, "L_2026").await);
    undo(&t, &child).await.unwrap();
    assert_eq!(labels_of(&t, 1).await, ["INBOX", "L_2026", "L_work"]);

    // The child, then the parent, and one undo of the last.
    let child = delete(&t, "L_2026").await;
    let travel = delete(&t, "Label_1").await;
    over(&t, &child).await;
    undo(&t, &travel).await.unwrap();
    run_for(600).await;
    assert_eq!(asked(&t.fake), ["L_2026"]);
    assert_eq!(labels_of(&t, 3).await, ["Label_1"]);
    assert_eq!(labels_of(&t, 1).await, ["INBOX", "L_work"]);
}

/// The app never says that Undo is over.
#[tokio::test(start_paused = true)]
async fn the_wait_has_an_end() {
    let t = synced().await;
    delete(&t, "L_work").await;
    run_for(4 * 60).await;
    assert!(asked(&t.fake).is_empty());
    run_for(2 * 60).await;
    assert_eq!(asked(&t.fake), ["L_work"]);
}

#[tokio::test(start_paused = true)]
async fn a_refusal_brings_back_what_the_server_has() {
    let mut t = synced().await;
    t.fake.script().trash_answers = [no()].into();
    let deleted = delete(&t, "L_work").await;
    over(&t, &deleted).await;
    assert_eq!(labels_of(&t, 1).await, ["INBOX", "L_2026", "L_work"]);
    assert_eq!(labels_of(&t, 2).await, ["L_2026"]);
    assert_eq!(refusals(&t.events()), ["Work"]);
    assert_eq!(waiting(&t.dir), (0, 0));

    // In the middle: the label inside is gone.
    {
        let mut script = t.fake.script();
        script.trash_answers = [no()].into();
        script.cut_trash = vec!["L_2026".into()];
    }
    let deleted = delete(&t, "L_work").await;
    over(&t, &deleted).await;
    assert!(has(&t, "L_work").await && !has(&t, "L_2026").await);
    assert_eq!(labels_of(&t, 1).await, ["INBOX", "L_work"]);
    assert!(labels_of(&t, 2).await.is_empty());
    assert_eq!(refusals(&t.events()), ["Work"]);
    run_for(600).await;
    assert_eq!(asked(&t.fake).len(), 2);
    assert_eq!(waiting(&t.dir), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_lost_answer_and_a_label_that_is_gone() {
    let mut t = synced().await;
    t.fake.script().lose_next_answer = true;
    let deleted = delete(&t, "L_work").await;
    over(&t, &deleted).await;
    let late = undo(&t, &deleted).await;
    assert!(matches!(late, Err(Error::Rejected(_))), "{late:?}");
    run_for(60).await;
    assert_eq!(waiting(&t.dir), (0, 0));
    assert!(!has(&t, "L_work").await);

    let deleted = delete(&t, "Label_1").await;
    (t.fake.script().folders).retain(|f| f.remote_id != "Label_1");
    over(&t, &deleted).await;
    assert_eq!(waiting(&t.dir), (0, 0));
    assert!(refusals(&t.events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_lasting_server_error_does_not_stop_the_mail() {
    let mut t = synced().await;
    t.fake.script().trash_answers = (0..40).map(|_| broken()).collect();
    let deleted = delete(&t, "L_work").await;
    over(&t, &deleted).await;
    for n in 10..14 {
        t.fake
            .page(vec![mail(n, &["INBOX", "L_work"])], &format!("c{n}"), false);
        run_for(DEFAULT_POLL.as_secs() + 5).await;
        assert_eq!(labels_of(&t, n).await, ["INBOX"]);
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
    let mut refused = refusals(&events);
    for _ in 0..60 {
        run_for(5 * 60).await;
        refused.extend(refusals(&t.events()));
    }
    assert_eq!(refused, ["Work"]);
    assert_eq!(labels_of(&t, 10).await, ["INBOX", "L_work"]);
}

/// An email that waits to get the label, and one that the person archives while Undo is there.
#[tokio::test(start_paused = true)]
async fn changes_of_the_emails_go_out_first() {
    let t = synced().await;
    let offline = |on: bool| {
        t.fake.script().down = on.then(|| Error::Offline("no network".into()));
    };
    offline(true);
    let (thread, _) = t.find(3).await;
    let (work, travel) = (t.folder_id("L_work").await, t.folder_id("Label_1").await);
    (t.engine.move_thread(thread, work, Some(travel)).await).unwrap();
    let deleted = delete(&t, "L_work").await;
    assert!(labels_of(&t, 3).await.is_empty());
    let (thread, _) = t.find(1).await;
    t.engine.archive(thread).await.unwrap();
    over(&t, &deleted).await;
    assert_eq!(waiting(&t.dir).0, 1);
    offline(false);
    t.fake.script().apply_delay = Some(Duration::from_secs(5));
    sync_now(&t).await;
    assert!(t.fake.calls("trash_folder").is_empty());
    run_for(30).await;
    assert_eq!(asked(&t.fake), ["L_work"]);
    let sent = t.fake.script().applied.len();
    assert_eq!(sent, 2);
    assert!(labels_of(&t, 1).await.is_empty());
    assert!(labels_of(&t, 3).await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn undo_keeps_the_changes_of_the_emails() {
    let t = synced().await;
    t.fake.script().down = Some(Error::Offline("no network".into()));
    let (thread, _) = t.find(3).await;
    let (work, travel) = (t.folder_id("L_work").await, t.folder_id("Label_1").await);
    (t.engine.move_thread(thread, work, Some(travel)).await).unwrap();
    let deleted = delete(&t, "L_work").await;
    let (thread, _) = t.find(1).await;
    t.engine.archive(thread).await.unwrap();
    undo(&t, &deleted).await.unwrap();
    for _ in 0..2 {
        assert_eq!(labels_of(&t, 1).await, ["L_2026", "L_work"]);
        assert_eq!(labels_of(&t, 3).await, ["L_work"]);
        t.fake.script().down = None;
        sync_now(&t).await;
        run_for(5).await;
    }
    assert!(asked(&t.fake).is_empty());
}

/// The server still shows the label of an email that the person moved out of it.
#[tokio::test(start_paused = true)]
async fn undo_does_not_undo_a_move_that_waits() {
    let t = synced().await;
    t.fake.script().apply_delay = Some(Duration::from_secs(20));
    let (thread, _) = t.find(2).await;
    let (inner, travel) = (t.folder_id("L_2026").await, t.folder_id("Label_1").await);
    (t.engine.move_thread(thread, travel, Some(inner)).await).unwrap();
    let deleted = delete(&t, "L_work").await;
    t.fake.page(vec![mail(2, &["L_2026"])], "c2", false);
    sync_now(&t).await;
    assert_eq!(labels_of(&t, 2).await, ["Label_1"]);
    undo(&t, &deleted).await.unwrap();
    assert_eq!(labels_of(&t, 2).await, ["Label_1"]);
    run_for(30).await;
    assert_eq!(labels_of(&t, 2).await, ["Label_1"]);
}

/// The server refuses a change from the time of the toast: the email gets back what it had there.
#[tokio::test(start_paused = true)]
async fn a_change_that_the_server_refuses_after_the_undo() {
    let t = synced().await;
    let deleted = delete(&t, "L_work").await;
    t.fake.script().down = Some(Error::Offline("no network".into()));
    let (thread, _) = t.find(1).await;
    t.engine.archive(thread).await.unwrap();
    undo(&t, &deleted).await.unwrap();
    assert_eq!(labels_of(&t, 1).await, ["L_2026", "L_work"]);
    {
        let mut script = t.fake.script();
        (script.down, script.apply_answers) = (None, [no()].into());
    }
    sync_now(&t).await;
    run_for(5).await;
    assert_eq!(labels_of(&t, 1).await, ["INBOX", "L_2026", "L_work"]);
}

/// Another device puts a label into the deleted one: it goes along, and comes back with it.
#[tokio::test(start_paused = true)]
async fn a_label_that_another_device_makes_inside() {
    let t = synced().await;
    let deleted = delete(&t, "L_work").await;
    (t.fake.script().folders).push(label("L_new", "New", Some("L_2026")));
    t.fake.page(vec![mail(7, &["INBOX", "L_new"])], "c2", false);
    sync_now(&t).await;
    assert!(!has(&t, "L_new").await);
    assert_eq!(labels_of(&t, 7).await, ["INBOX"]);
    assert_eq!(undo(&t, &deleted).await.unwrap().len(), 2);
    assert!(has(&t, "L_new").await);
    assert_eq!(labels_of(&t, 7).await, ["INBOX", "L_new"]);
}

#[tokio::test(start_paused = true)]
async fn a_new_label_gets_the_name_at_once() {
    let t = synced().await;
    let travel = delete(&t, "Label_1").await;
    delete(&t, "L_work").await;
    let made = t.engine.create_folder(t.account, None, "work").await;
    let made = made.unwrap();
    assert_eq!(asked(&t.fake), ["Label_1", "L_work"]);
    assert_eq!(t.fake.script().creates.len(), 1);
    let all = names_in(&t.engine, t.account).await;
    assert!(all.iter().any(|(id, _)| *id == made.id));
    // The undo of an older one is over, and it says so.
    assert!(undo(&t, &travel).await.is_err());
    sync_now(&t).await;
    let all = names_in(&t.engine, t.account).await;
    assert!(all.iter().any(|(id, _)| *id == made.id));
}

#[tokio::test(start_paused = true)]
async fn a_label_that_has_to_stay_stays() {
    let t = synced().await;
    {
        let mut script = t.fake.script();
        let closed = FolderRights {
            delete: false,
            ..FolderRights::all()
        };
        let row = script.folders.iter_mut().find(|f| f.remote_id == "Label_1");
        row.unwrap().rights = closed;
    }
    sync_now(&t).await;
    for id in ["INBOX", "TRASH", "Label_1"] {
        let folder = t.folder_id(id).await;
        let answer = t.engine.delete_folder(t.account, folder).await;
        assert!(
            matches!(answer, Err(Error::Rejected(_))),
            "{id}: {answer:?}"
        );
    }
    assert_eq!(waiting(&t.dir), (0, 0));
}

/// A restart ends Undo. The app stops after the request and before the answer is saved.
#[tokio::test(start_paused = true)]
async fn a_delete_goes_out_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let queue = dir.path().join("queue.sqlite3");
    let open = || Engine::open(file_store(&dir), &queue, DEFAULT_UNDO_WINDOW);
    let start = |engine: &Engine, account, fake: &Arc<Fake>| {
        let session = Session::single(fake.clone());
        engine.start(account, session, DEFAULT_POLL).unwrap();
    };
    let fake = Fake::new(labels());
    fake.script().labels = true;
    fake.page(
        vec![mail(1, &["INBOX", "L_work"]), mail(2, &["L_2026"])],
        "c1",
        false,
    );
    let engine = open().await.unwrap();
    let account = engine.add_account(gmail_account()).await.unwrap();
    start(&engine, account, &fake);
    run_for(1).await;
    fake.script().down = Some(Error::Offline("no network".into()));
    let all = names_in(&engine, account).await;
    let work = all.iter().find(|(_, name)| name == "L_work").unwrap().0;
    engine.delete_folder(account, work).await.unwrap();
    engine.shutdown().await;
    drop(engine);
    assert_eq!((asked(&fake).len(), waiting(&dir)), (0, (1, 2)));

    fake.script().down = None;
    fake.script().answer_delay = Some(Duration::from_secs(60));
    let engine = open().await.unwrap();
    let there = |all: Vec<(FolderId, String)>| all.iter().any(|(_, name)| name.starts_with("L_"));
    assert!(!there(names_in(&engine, account).await));
    start(&engine, account, &fake);
    run_for(2).await;
    assert!(!on_server(&fake, "L_work"));
    engine.shutdown().await;
    drop(engine);
    assert_eq!((asked(&fake).len(), waiting(&dir)), (1, (1, 2)));

    fake.script().answer_delay = None;
    let engine = open().await.unwrap();
    start(&engine, account, &fake);
    run_for(5).await;
    assert_eq!(waiting(&dir), (0, 0));
    assert!(!there(names_in(&engine, account).await));
    assert_eq!(stored(&engine, account).await.len(), 2);
    engine.shutdown().await;
}

/// The list and the delete run at the same time, and the list and its page have the labels.
#[tokio::test(start_paused = true)]
async fn a_slow_list_and_a_delete_at_the_same_time() {
    let fake = Fake::new(labels());
    {
        let mut script = fake.script();
        (script.labels, script.ids) = (true, Ids::Stable);
    }
    fake.page(vec![mail(2, &["L_2026"])], "c1", false);
    let t = setup(gmail_account(), fake).await;
    t.start();
    run_for(1).await;
    t.fake
        .page(vec![mail(3, &["INBOX", "L_2026"])], "c2", false);
    t.fake.script().folders_delay = Some(Duration::from_secs(150));
    t.engine.wake(t.account);
    run_for(1).await;
    let deleted = delete(&t, "L_work").await;
    over(&t, &deleted).await;
    assert!(!on_server(&t.fake, "L_work"));
    run_for(160).await;
    assert!(!has(&t, "L_work").await && !has(&t, "L_2026").await);
    assert_eq!(labels_of(&t, 3).await, ["INBOX"]);
    assert!(labels_of(&t, 2).await.is_empty());
}
