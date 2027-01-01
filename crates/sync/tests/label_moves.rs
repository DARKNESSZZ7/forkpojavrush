//! Move a label with the labels inside it, from the engine to the labels at Gmail and back. Gmail
//! gets one request for each label, so a stop leaves half of them in the old place. In real time,
//! because the requests have a real server.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyperbox_conformance::engine::*;
use hyperbox_conformance::gmail::label_tree::*;
use hyperbox_conformance::gmail::{FakeMailbox, Trouble};
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::{AccountId, FolderId};
use hyperbox_core::contract::session::Session;
use hyperbox_core::folder_path::Paths;
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, DeletedFolder, Engine, Event};
use tempfile::TempDir;
use tokio::sync::broadcast;
use tokio::time::{sleep, timeout};

const OFFLINE: Trouble = Trouble::Status(503, None, "backendError");
const REFUSED: Trouble = Trouble::Status(400, None, "invalidArgument");

struct App {
    engine: Engine,
    account: AccountId,
    events: broadcast::Receiver<Event>,
    gmail: FakeMailbox,
    files: TempDir,
}

async fn open(files: &TempDir) -> Engine {
    let queue = files.path().join("queue.sqlite3");
    let engine = Engine::open(file_store(files), queue, DEFAULT_UNDO_WINDOW);
    engine.await.unwrap()
}

async fn until(ready: impl AsyncFn() -> bool) {
    let wait = async {
        while !ready().await {
            sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(Duration::from_secs(40), wait)
        .await
        .expect("in time");
}

/// "Work" with `inside` labels in it and the others, with one email, after the first sync.
async fn synced(inside: usize) -> App {
    let gmail = fake(inside);
    gmail.mailbox().add("m1", &["INBOX", "Work"]);
    let files = tempfile::tempdir().unwrap();
    let engine = open(&files).await;
    let account = engine.add_account(gmail_account()).await.unwrap();
    let app = App {
        events: engine.events(),
        engine,
        account,
        gmail,
        files,
    };
    app.start();
    until(async || app.has("m1").await).await;
    check_names(app.shown().await, "Work");
    // The list and the text: the first sync reads the email two times.
    until(async || app.gmail.mailbox().count("GET messages/m1") == 2).await;
    app.gmail.mailbox().count_from_now();
    app
}

impl App {
    fn start(&self) {
        let session = Session::single(Arc::new(self.gmail.source()));
        self.engine
            .start(self.account, session, DEFAULT_POLL)
            .unwrap();
    }

    /// Ends the engine where it is, and opens it again without a start.
    async fn restart(&mut self) {
        self.engine.shutdown().await;
        self.engine = open(&self.files).await;
        self.events = self.engine.events();
    }

    /// The labels of the person in the app: the path of each, by its id at Gmail.
    async fn shown(&self) -> BTreeMap<String, String> {
        let account = self.account;
        let folders = self.engine.read(move |s| s.folders(account)).await.unwrap();
        let paths = Paths::new(&folders);
        let own = folders.iter().filter(|f| f.role.is_none());
        let own = own.filter(|f| f.remote_id.starts_with(['W', 'C']) && f.remote_id != "CHAT");
        own.map(|f| (f.remote_id.clone(), paths.of(f)))
            .filter(|(id, _)| !id.starts_with("CATEGORY"))
            .collect()
    }

    async fn ids(&self) -> BTreeMap<String, FolderId> {
        let account = self.account;
        let folders = self.engine.read(move |s| s.folders(account)).await.unwrap();
        folders.into_iter().map(|f| (f.remote_id, f.id)).collect()
    }

    async fn has(&self, mail: &str) -> bool {
        let rows = stored(&self.engine, self.account).await;
        rows.iter().any(|row| row.contains(mail))
    }

    async fn put(&self, id: &str, parent: Option<&str>) {
        let ids = self.ids().await;
        let parent = parent.map(|id| ids[id]);
        let moved = self.engine.move_folder(self.account, ids[id], parent).await;
        moved.unwrap();
    }

    async fn rename(&self, id: &str, name: &str) -> Result<()> {
        let id = self.ids().await[id];
        let renamed = self.engine.rename_folder(self.account, id, name).await;
        renamed.map(drop)
    }

    async fn delete(&self, id: &str) -> DeletedFolder {
        let id = self.ids().await[id];
        let deleted = self.engine.delete_folder(self.account, id).await.unwrap();
        assert!(deleted.labels.is_some(), "a label");
        let over = self.engine.end_folder_undo(self.account, &deleted);
        over.await.unwrap();
        deleted
    }

    /// One more email arrives, and a sync brings it.
    async fn new_mail(&self, id: &str) {
        self.gmail.mailbox().add(id, &["INBOX"]);
        self.engine.wake(self.account);
        until(async || self.has(id).await).await;
    }

    /// Gmail fails from the change `from` on.
    fn fail_from(&self, from: usize) {
        let trouble = (from..from + 1000).map(|n| (n, OFFLINE));
        self.gmail.mailbox().trouble = trouble.collect();
    }

    fn works(&self) {
        self.gmail.mailbox().trouble.clear();
    }

    /// Moves "Work" into "Clients", and Gmail fails after five labels.
    async fn half(&self) {
        self.fail_from(5);
        self.put("Work", Some("Clients")).await;
        until(async || patches(&self.gmail) >= 6).await;
        assert_eq!(moved(&self.gmail, "Clients/Work"), 5);
    }

    fn waiting(&self) -> i64 {
        let queue = rusqlite::Connection::open(self.files.path().join("queue.sqlite3")).unwrap();
        let sql = "SELECT (SELECT count(*) FROM folder_moves)
            + (SELECT count(*) FROM label_deletes) + (SELECT count(*) FROM folder_renames)";
        queue.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// All changes went out, and the app has what Gmail has, also after one more sync.
    async fn settled(&self, root: &str) {
        until(async || self.waiting() == 0).await;
        check(&self.gmail, root);
        check_names(self.shown().await, root);
        self.new_mail("last").await;
        check_names(self.shown().await, root);
    }

    fn refusals(&mut self) -> usize {
        let events = std::iter::from_fn(|| self.events.try_recv().ok());
        events
            .filter(|e| matches!(e, Event::FolderMoveRefused { .. }))
            .count()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_labels_go_along_and_no_email_loads_again() {
    let mut app = synced(12).await;
    let ids = app.ids().await;
    app.put("Work", Some("Clients")).await;
    check_names(app.shown().await, "Clients/Work");
    app.settled("Clients/Work").await;
    assert_eq!(app.ids().await, ids);
    assert_eq!(patches(&app.gmail), 13);
    assert_eq!(app.gmail.mailbox().count("GET messages/m1"), 0);
    app.put("Work", None).await;
    app.settled("Work").await;
    assert_eq!(app.refusals(), 0);
}

/// The app ends between two requests. The next one starts without a record of the first labels,
/// and a list of the server with half of them in the new place does not show.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_after_five_labels_goes_on_after_a_restart() {
    for undo in [false, true] {
        let mut app = synced(12).await;
        let ids = app.ids().await;
        app.half().await;
        check_names(app.shown().await, "Clients/Work");
        app.restart().await;
        let root = if undo { "Work" } else { "Clients/Work" };
        if undo {
            app.put("Work", None).await;
        }
        check_names(app.shown().await, root);

        app.start();
        app.new_mail("m2").await;
        assert!(moved(&app.gmail, "Clients/Work") < 12);
        check_names(app.shown().await, root);
        app.works();
        app.settled(root).await;
        assert_eq!(app.ids().await, ids);
        assert_eq!(app.refusals(), 0);
    }
}

/// The engine ends while Gmail works, as in a kill of the app.
#[tokio::test(flavor = "multi_thread")]
async fn a_kill_between_two_labels() {
    let mut app = synced(12).await;
    app.gmail.mailbox().delay = Duration::from_millis(40);
    app.put("Work", Some("Clients")).await;
    until(async || moved(&app.gmail, "Clients/Work") >= 5).await;
    app.restart().await;
    assert!(moved(&app.gmail, "Clients/Work") < 12);
    check_names(app.shown().await, "Clients/Work");
    app.start();
    app.settled("Clients/Work").await;
    assert!(patches(&app.gmail) <= 14);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_in_the_middle_puts_all_labels_back() {
    let mut app = synced(12).await;
    app.gmail.mailbox().trouble.insert(5, REFUSED);
    app.put("Work", Some("Clients")).await;
    app.settled("Work").await;
    assert_eq!(app.refusals(), 1);
}

/// After a restart nobody knows which labels had the old place, so a refusal leaves them where they
/// are. The app then has what Gmail has, and not a mix.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_after_a_restart_shows_what_gmail_has() {
    let mut app = synced(12).await;
    app.half().await;
    app.restart().await;
    let refused = (6..30).map(|n| (n, REFUSED)).collect();
    app.gmail.mailbox().trouble = refused;
    app.start();
    until(async || app.waiting() == 0).await;
    app.new_mail("last").await;
    assert_eq!(app.refusals(), 1);
    assert_eq!(moved(&app.gmail, "Clients/Work"), 5);
    assert_eq!(app.shown().await, names(&app.gmail));
}

/// A server that fails for a long time never ends a move that began.
#[tokio::test(flavor = "multi_thread")]
async fn a_half_is_never_given_up() {
    let mut app = synced(12).await;
    app.half().await;
    app.engine.shutdown().await;
    let queue = rusqlite::Connection::open(app.files.path().join("queue.sqlite3")).unwrap();
    let sql = "UPDATE folder_moves SET attempts = 50, next_at = 0";
    queue.execute(sql, []).unwrap();
    app.restart().await;
    app.start();
    until(async || patches(&app.gmail) >= 7).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(app.waiting(), 1);
    check_names(app.shown().await, "Clients/Work");
    assert_eq!(app.refusals(), 0);
}

/// The last place that the person wants wins, also when the first move has no end yet.
#[tokio::test(flavor = "multi_thread")]
async fn another_place_in_the_middle() {
    for (place, root) in [(None, "Work"), (Some("Workshop"), "Workshop/Work")] {
        let mut app = synced(12).await;
        app.half().await;
        app.put("Work", place).await;
        check_names(app.shown().await, root);
        app.new_mail("m2").await;
        check_names(app.shown().await, root);
        app.works();
        app.settled(root).await;
        assert_eq!(app.refusals(), 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rename_waits_for_the_end_of_the_move() {
    let app = synced(12).await;
    app.half().await;
    app.rename("Work", "Projects").await.unwrap_err();
    app.rename("Clients", "Customers").await.unwrap_err();
    check_names(app.shown().await, "Clients/Work");
    app.works();
    app.rename("Work", "Projects").await.unwrap();
    app.settled("Clients/Projects").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_waits_for_the_end_of_a_rename() {
    for works in [false, true] {
        let app = synced(12).await;
        app.fail_from(5);
        app.rename("Work", "Projects").await.unwrap();
        // The next sync tries it once more, and then the rename waits.
        until(async || patches(&app.gmail) >= 7).await;
        assert_eq!(moved(&app.gmail, "Projects"), 5);
        if works {
            app.works();
        }
        app.put("Work", Some("Clients")).await;
        check_names(app.shown().await, "Clients/Projects");
        app.new_mail("m2").await;
        check_names(app.shown().await, "Clients/Projects");
        app.works();
        app.engine.wake(app.account);
        app.settled("Clients/Projects").await;
    }
}

/// The labels that Gmail has in the end, without the ones of the system.
fn left(gmail: &FakeMailbox) -> Vec<String> {
    names(gmail).into_values().collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_after_a_move() {
    // The label that moved, and the one that it went into.
    for deleted in ["Work", "Clients"] {
        let app = synced(12).await;
        app.half().await;
        app.delete(deleted).await;
        app.new_mail("m2").await;
        assert_eq!(app.gmail.mailbox().count("DELETE labels/*"), 0);
        app.works();
        until(async || app.waiting() == 0).await;
        let mut want = vec!["Workshop", "Workshop/1"];
        if deleted == "Work" {
            want.insert(0, "Clients");
        }
        assert_eq!(left(&app.gmail), want);
        app.new_mail("m3").await;
        let shown: Vec<String> = app.shown().await.into_values().collect();
        assert_eq!(shown, want);
    }
}

/// The delete of the old place must not take the labels that the person took out of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_delete_of_the_place_that_the_label_left() {
    let app = synced(12).await;
    app.put("Work", Some("Clients")).await;
    until(async || app.waiting() == 0).await;
    app.gmail.mailbox().count_from_now();
    app.fail_from(5);
    app.put("Work", None).await;
    until(async || patches(&app.gmail) >= 6).await;
    app.delete("Clients").await;
    app.new_mail("m2").await;
    assert!(names(&app.gmail).contains_key("Clients"));
    app.works();
    until(async || app.waiting() == 0).await;
    assert!(!names(&app.gmail).contains_key("Clients"));
    check(&app.gmail, "Work");
    app.new_mail("m3").await;
    check_names(app.shown().await, "Work");
    assert_eq!(app.shown().await.len(), 15);
}

/// Gmail refuses to take the label out of the one that the person deleted then: that one stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_move_keeps_the_deleted_label_around_it() {
    let mut app = synced(12).await;
    app.put("Work", Some("Clients")).await;
    until(async || app.waiting() == 0).await;
    app.gmail.mailbox().count_from_now();
    app.fail_from(5);
    app.put("Work", None).await;
    until(async || patches(&app.gmail) >= 6).await;
    app.delete("Clients").await;
    // Only the next change: the labels that moved can go back.
    let next = patches(&app.gmail);
    app.gmail.mailbox().trouble = [(next, REFUSED)].into();
    app.settled("Clients/Work").await;
    assert_eq!(app.gmail.mailbox().count("DELETE labels/*"), 0);
    assert_eq!(app.refusals(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_label_stays_hidden_through_the_move() {
    let app = synced(12).await;
    app.half().await;
    let id = app.ids().await["Work"];
    let hidden = app.engine.set_hidden(app.account, vec![id], true).await;
    assert!(hidden.unwrap().contains(&id));
    app.works();
    app.settled("Clients/Work").await;
    let account = app.account;
    let folders = app.engine.read(move |s| s.folders(account)).await.unwrap();
    let work = folders.into_iter().find(|f| f.id == id).unwrap();
    assert!(work.hidden);
}

/// New mail has its own lane: it does not wait for the 301 requests.
#[tokio::test(flavor = "multi_thread")]
async fn new_mail_arrives_while_many_labels_move() {
    let app = synced(300).await;
    app.gmail.mailbox().delay = Duration::from_millis(10);
    let began = Instant::now();
    app.put("Work", Some("Clients")).await;
    until(async || moved(&app.gmail, "Clients/Work") > 5).await;
    let asked = Instant::now();
    app.new_mail("m2").await;
    let mail = asked.elapsed();
    let done = moved(&app.gmail, "Clients/Work");
    assert!(done < 300, "{done}");
    check_names(app.shown().await, "Clients/Work");
    until(async || app.waiting() == 0).await;
    check(&app.gmail, "Clients/Work");
    assert_eq!(patches(&app.gmail), 301);
    let moved = began.elapsed();
    let units = app.gmail.mailbox().units;
    eprintln!("new mail: {mail:?} at {done} of 300, the move: {moved:?}, {units} units");
}
