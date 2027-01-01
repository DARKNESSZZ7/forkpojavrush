//! The move of an IMAP folder through the same parts: the store has the new place at once and the
//! new ids when the server has them.

use hyperbox_core::contract::model::FolderId;
use hyperbox_sync::Event;

use super::*;

/// Where "Clients" goes in most tests: the folder whose name starts the same.
const THERE: &str = "Clients2/Clients";

impl App {
    async fn put(&self, path: &str, parent: Option<&str>) -> Option<FolderId> {
        let folder = self.folder(path).await.id;
        let parent = match parent {
            Some(parent) => Some(self.folder(parent).await.id),
            None => None,
        };
        let moved = self.engine.move_folder(self.id, folder, parent).await;
        moved.unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    pub(super) fn queue(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.files.path().join("queue.sqlite")).unwrap()
    }

    pub(super) fn moves(&self) -> i64 {
        let sql = "SELECT count(*) FROM folder_moves";
        self.queue().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Nothing waits, and the store says the same as the server.
    pub(super) async fn settled(&self) {
        let end = Instant::now() + WAIT;
        loop {
            self.sync().await;
            if (self.moves(), self.waiting()) == (0, 0) {
                break;
            }
            assert!(Instant::now() < end, "a move still waits");
        }
        self.sync().await;
        let mut stored: Vec<_> = self.folders().await;
        stored.retain(|f| f.holds_mail);
        let mut stored: Vec<_> = stored.into_iter().map(|f| f.remote_id).collect();
        let mut server = self.paths();
        stored.sort();
        server.sort();
        assert_eq!(stored, server);
    }

    pub(super) fn paths(&self) -> Vec<String> {
        let s = self.imap.lock();
        let opens = |m: &&hyperbox_conformance::imap::Mailbox| {
            !m.attributes.iter().any(|a| a == "\\Noselect")
        };
        let paths = s.mailboxes.iter().filter(opens);
        paths.map(|m| m.path.clone()).collect()
    }

    /// The name of the folder around `path`.
    pub(super) async fn around(&self, path: &str) -> Option<String> {
        let parent = self.folder(path).await.parent?;
        let all = self.folders().await;
        all.into_iter()
            .find(|f| f.id == parent)
            .map(|f| f.remote_id)
    }

    pub(super) fn renames(&self) -> usize {
        self.imap.lock().logged("RENAME").len()
    }

    /// The move of "Clients" is on the server and the app stopped before it heard so: the row is
    /// sent, and neither file has the new ids.
    fn moved_and_stopped(&self) {
        {
            let mut s = self.imap.lock();
            for mailbox in &mut s.mailboxes {
                mailbox.path = renamed(&mailbox.path, THERE);
            }
        }
        let sql = "UPDATE folder_moves SET sent = 1";
        assert_eq!(self.queue().execute(sql, []).unwrap(), 1);
    }
}

fn refusals(events: &mut tokio::sync::broadcast::Receiver<Event>) -> Vec<String> {
    let mut names = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::FolderMoveRefused { name, .. } = event {
            names.push(name);
        }
    }
    names
}

/// What a person knows an email by.
pub(super) fn known(rows: &[Row]) -> Vec<(i64, i64, String, Option<String>)> {
    let row = |r: &Row| (r.id, r.thread, r.subject.clone(), r.text.clone());
    rows.iter().map(row).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_keeps_every_row_and_downloads_nothing() {
    let each: usize = std::env::var("HYPERBOX_RENAME_MAIL").map_or(20, |n| n.parse().unwrap());
    let app = App::new(each).await;
    let (folders, rows) = (app.folders().await, app.rows().await);
    app.engine.select_folder(app.id, Some("Clients".into()));
    let from = app.log();

    let started = Instant::now();
    assert_eq!(app.put("Clients", Some("Clients2")).await, None);
    let shown = started.elapsed();
    while app.moves() > 0 {
        assert!(started.elapsed() < WAIT, "no end");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // The next call waits for the save in the store.
    app.folder(THERE).await;
    let (took, commands) = (started.elapsed(), app.log() - from);
    println!(
        "{} emails: {shown:?} to show, {took:?} to the end, {commands} commands",
        rows.len()
    );
    assert_eq!(app.rows().await, after(&rows, THERE));
    assert_eq!(app.engine.selected_folder(app.id).as_deref(), Some(THERE));

    app.settled().await;
    assert_eq!(app.rows().await, after(&rows, THERE));
    assert_eq!(ids(&app.folders().await, None), ids(&folders, Some(THERE)));
    assert_eq!(app.around(THERE).await.as_deref(), Some("Clients2"));
    {
        let s = app.imap.lock();
        assert_eq!(downloads(&s, from), [] as [&str; 0]);
        assert_eq!(s.logged("RENAME").len(), 1);
        assert!(commands < 40, "{:?}", &s.log[from..]);
    }

    // The undo after the end.
    app.put(THERE, None).await;
    app.settled().await;
    assert_eq!(app.rows().await, rows);
    assert_eq!(ids(&app.folders().await, None), ids(&folders, None));
    assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
}

/// Offline the store has the new place with the old ids, and the mail changes name these.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_from_before_the_start_goes_out_with_the_changes_that_wait() {
    for stopped_after in [false, true] {
        let mut app = App::new(3).await;
        let rows = app.rows().await;
        app.reopen(Box::new(app.store())).await;
        app.put("Clients", Some("Clients2")).await;
        assert_eq!(app.around("Clients").await.as_deref(), Some("Clients2"));
        assert_eq!(app.rows().await, rows);
        let inside = app.folder("Clients/Acme").await.id;
        let changes = vec![
            Change::Move {
                thread: thread(&app, "INBOX 1").await,
                to: inside,
                from: None,
            },
            Change::Trash(thread(&app, "Clients/Zen 2").await),
        ];
        for changed in app.engine.change(changes).await.unwrap() {
            changed.unwrap();
        }
        if stopped_after {
            app.moved_and_stopped();
        }
        let from = app.log();
        app.start().await;
        app.quiet().await;
        app.settled().await;
        assert_eq!(app.renames(), usize::from(!stopped_after));
        assert_eq!(app.around(THERE).await.as_deref(), Some("Clients2"));
        assert_eq!(app.places("INBOX 1"), [format!("{THERE}/Acme")]);
        assert_eq!(app.places("Clients/Zen 2"), ["Trash"]);
        let now = app.rows().await;
        assert_eq!(known(&now), known(&rows));
        for row in &now {
            assert_eq!(app.places(&row.subject), row.folders, "{}", row.subject);
        }
        let bodies = downloads(&app.imap.lock(), from);
        let bodies: Vec<_> = bodies
            .iter()
            .filter(|l| l.contains("BODY.PEEK[]"))
            .collect();
        assert!(bodies.is_empty(), "{bodies:?}");
    }
}

/// The server has the folder in its new place, nobody knows it, and the person wants another one.
#[tokio::test(flavor = "multi_thread")]
async fn another_place_after_a_stop_keeps_the_mail() {
    for (wanted, last) in [
        (None, "Clients"),
        (Some("Old/Clients"), "Old/Clients/Clients"),
    ] {
        let mut app = App::new(2).await;
        let rows = app.rows().await;
        app.reopen(Box::new(app.store())).await;
        app.put("Clients", Some("Clients2")).await;
        app.moved_and_stopped();
        app.put("Clients", wanted).await;
        let from = app.log();
        app.start().await;
        app.quiet().await;
        app.settled().await;
        assert_eq!(app.rows().await, after(&rows, last));
        assert_eq!(app.around(last).await.as_deref(), wanted);
        assert_eq!(app.renames(), 1);
        assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
    }
}

/// The app stops when the store has nothing of the new ids, or all of them, and the queue has
/// them already.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_between_the_two_files_ends_at_the_next_start() {
    for written in [false, true] {
        let mut app = App::new(2).await;
        let (folders, rows) = (app.folders().await, app.rows().await);
        let stopped = tempfile::tempdir().unwrap();
        let (from, to) = (app.files.path().to_owned(), stopped.path().to_owned());
        let mut store = FailingStore::on(from.join("mail.sqlite"));
        store.rename_write_hook = Some(Box::new(move |after| {
            if after == written {
                for file in std::fs::read_dir(&from).unwrap() {
                    let file = file.unwrap();
                    std::fs::copy(file.path(), to.join(file.file_name())).unwrap();
                }
            }
        }));
        app.reopen(Box::new(store)).await;
        app.start().await;
        app.put("Clients", Some("Clients2")).await;
        app.settled().await;
        app.engine.shutdown().await;

        app.files = stopped;
        // The move is done for the queue, and the store still has its part to do.
        assert_eq!((app.moves(), app.waiting()), (0, 1));
        let from = app.log();
        app.engine = open(Box::new(app.store()), app.files.path(), &app.backends).await;
        assert_eq!(app.rows().await, after(&rows, THERE));
        assert_eq!(app.waiting(), 0);
        assert_eq!(app.around(THERE).await.as_deref(), Some("Clients2"));
        app.start().await;
        app.quiet().await;
        app.settled().await;
        assert_eq!(app.rows().await, after(&rows, THERE));
        assert_eq!(ids(&app.folders().await, None), ids(&folders, Some(THERE)));
        assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
        assert_eq!(app.renames(), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_after_the_request_loses_nothing() {
    for lists in [0, 3] {
        let app = App::new(2).await;
        let (folders, rows) = (app.folders().await, app.rows().await);
        let from = app.log();
        {
            let mut s = app.imap.lock();
            s.cut_next("RENAME", 0);
            for _ in 0..lists {
                s.fail_after("LIST", 3, "* BYE away");
            }
        }
        app.put("Clients", Some("Clients2")).await;
        app.settled().await;
        assert_eq!(app.rows().await, after(&rows, THERE));
        assert_eq!(ids(&app.folders().await, None), ids(&folders, Some(THERE)));
        assert_eq!(app.renames(), 1);
        assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_puts_the_folder_back_with_its_mail() {
    let app = App::new(1).await;
    let (folders, rows) = (app.folders().await, app.rows().await);
    let mut events = app.engine.events();
    app.imap
        .lock()
        .fail_next("RENAME", "NO [CANNOT] no folder there");
    app.put("Clients", Some("Clients2")).await;
    app.settled().await;
    assert_eq!(refusals(&mut events), ["Clients"]);
    assert_eq!(app.around("Clients").await, None);
    assert_eq!(app.rows().await, rows);
    assert_eq!(ids(&app.folders().await, None), ids(&folders, None));
    // "Try again".
    app.put("Clients", Some("Clients2")).await;
    app.settled().await;
    assert_eq!(app.rows().await, after(&rows, THERE));
    assert!(refusals(&mut events).is_empty());
}

/// The server does not do the move now, and the person still gets new mail, also in the folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_busy_server_still_gives_new_mail() {
    for answer in ["NO [UNAVAILABLE] later", "NO [INUSE] it is open"] {
        let app = App::new(2).await;
        let rows = app.rows().await;
        let mut events = app.engine.events();
        {
            let mut s = app.imap.lock();
            for _ in 0..40 {
                s.fail_next("RENAME", answer);
            }
        }
        app.put("Clients", Some("Clients2")).await;
        app.quiet().await;
        {
            let mut s = app.imap.lock();
            for path in ["INBOX", "Clients/Acme"] {
                let raw = mail(path, 9);
                s.append(path, &raw, "09-Nov-2026 11:00:00 +0000", &[]);
            }
        }
        app.sync().await;
        assert_eq!(app.moves(), 1);
        assert_eq!(app.rows().await.len(), rows.len() + 2);
        assert_eq!(app.row("Clients/Acme 9").await.folders, ["Clients/Acme"]);
        assert_eq!(app.around("Clients").await.as_deref(), Some("Clients2"));
        app.imap.lock().failures.clear();
        // So that the test does not wait for the next try.
        let sql = "UPDATE folder_moves SET next_at = 0";
        app.queue().execute(sql, []).unwrap();
        app.settled().await;
        let acme = app.row("Clients/Acme 9").await.folders;
        assert_eq!(acme, [format!("{THERE}/Acme")]);
        let now = app.rows().await;
        for row in after(&rows, THERE) {
            assert!(now.contains(&row), "{row:?}");
        }
        assert!(refusals(&mut events).is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_uidvalidity_shows_no_email_twice() {
    let app = App::new(3).await;
    let rows = app.rows().await;
    app.imap.lock().renamed_uidvalidity = Some(999);
    app.put("Clients", Some("Clients2")).await;
    app.settled().await;
    let now = app.rows().await;
    assert_eq!(now.len(), rows.len());
    for row in after(&rows, THERE) {
        assert_eq!(app.row(&row.subject).await.folders, row.folders);
    }
}

/// Moves and a rename of a folder, of the one around it and of the one inside it: the server and
/// the store end with the last places, and no mail is lost.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_state_of_a_tree_wins() {
    for starts_offline in [false, true] {
        let mut app = App::new(2).await;
        let rows = app.rows().await;
        let id = async |path: &str| app.folder(path).await.id;
        let [clients, acme, year, zen, other, old] = [
            id("Clients").await,
            id("Clients/Acme").await,
            id("Clients/Acme/2026").await,
            id("Clients/Zen").await,
            id("Clients2").await,
            id("Old").await,
        ];
        if starts_offline {
            app.reopen(Box::new(app.store())).await;
        }
        // The last one is the undo of the one before it.
        for (folder, parent) in [
            (acme, None),
            (clients, Some(acme)),
            (acme, Some(old)),
            (year, Some(zen)),
            (zen, Some(other)),
            (zen, Some(clients)),
        ] {
            let moved = app.engine.move_folder(app.id, folder, parent).await;
            moved.unwrap();
        }
        let hidden = app.engine.set_hidden(app.id, vec![year], true).await;
        assert_eq!(hidden.unwrap(), [year]);
        if starts_offline {
            app.start().await;
            app.quiet().await;
        }
        let named = app.engine.rename_folder(app.id, acme, "Acme Inc").await;
        assert_eq!(named.unwrap().id, acme);
        let moved = app.engine.move_folder(app.id, acme, None).await;
        moved.unwrap();
        app.settled().await;
        let all = app.folders().await;
        let path = |id| &*all.iter().find(|f| f.id == id).unwrap().remote_id;
        assert_eq!(
            [acme, clients, zen, year].map(path),
            [
                "Acme Inc",
                "Acme Inc/Clients",
                "Acme Inc/Clients/Zen",
                "Acme Inc/Clients/Zen/2026"
            ]
        );
        assert!(all.iter().find(|f| f.id == year).unwrap().hidden);
        let now = app.rows().await;
        assert_eq!(known(&now), known(&rows));
        for row in &now {
            assert_eq!(app.places(&row.subject), row.folders, "{}", row.subject);
        }
    }
}

/// A folder made in a folder whose move waits, and one with a name that a move frees.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_folder_goes_into_one_that_moves() {
    let app = App::new(1).await;
    let clients = app.folder("Clients").await.id;
    app.put("Clients", Some("Clients2")).await;
    let made = app.engine.create_folder(app.id, Some(clients), "New").await;
    let made = made.unwrap().id;
    app.settled().await;
    assert_eq!(app.folder(&format!("{THERE}/New")).await.id, made);
}

/// The server moves only the folders inside, one of them at the second try.
#[tokio::test(flavor = "multi_thread")]
async fn a_parent_without_mail_moves_folder_after_folder() {
    let tls = localhost();
    let imap = server(&tls, 2).await;
    {
        let mut s = imap.lock();
        s.fixed_parents = true;
        let parent = s.mailbox("Clients");
        parent.attributes = vec!["\\Noselect".into()];
        parent.messages.clear();
    }
    let account = account(&imap, &tls);
    let app = App::synced(imap, account).await;
    let rows = app.rows().await;
    let root = app.folders().await;
    let root = root.iter().find(|f| !f.holds_mail).unwrap().clone();
    let from = app.log();
    app.imap
        .lock()
        .fail_after("RENAME", 2, "NO [UNAVAILABLE] later");
    let other = app.folder("Clients2").await.id;
    let moved = app.engine.move_folder(app.id, root.id, Some(other)).await;
    moved.unwrap();
    app.quiet().await;
    // Half of it is done: the store shows all of it in the new place.
    app.sync().await;
    let now = app.folders().await;
    let inside = now.iter().filter(|f| f.parent == Some(root.id)).count();
    assert_eq!(inside, 2, "{now:?}");
    let sql = "UPDATE folder_moves SET next_at = 0";
    app.queue().execute(sql, []).unwrap();
    app.settled().await;
    assert_eq!(app.rows().await, after(&rows, THERE));
    let now = app.folders().await;
    let row = now.iter().find(|f| f.id == root.id).unwrap();
    assert_eq!((row.parent, row.holds_mail), (Some(other), false));
    assert_eq!(now.iter().filter(|f| !f.holds_mail).count(), 1);
    assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
}

/// The server moved the folder and the line went away at its subscriptions.
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_at_the_subscriptions_leaves_no_old_path() {
    let app = App::new(1).await;
    {
        let mut s = app.imap.lock();
        s.subscribed = s.mailboxes.iter().map(|m| m.path.clone()).collect();
        s.fail_next("SUBSCRIBE", "* BYE away");
    }
    app.put("Clients", Some("Clients2")).await;
    app.settled().await;
    let mut subscribed = app.imap.lock().subscribed.clone();
    let mut server = app.paths();
    subscribed.sort();
    server.sort();
    assert_eq!(subscribed, server);
    assert_eq!(app.renames(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gmail_label_takes_its_labels_along_and_the_ids_stay() {
    let tls = localhost();
    let imap = gmail::start(&tls, &[]).await;
    {
        let mut s = imap.lock();
        s.add_mailbox("Work/2026", &[], 300);
        for (n, label) in [(1, gmail::WORK), (2, "Work/2026"), (3, gmail::TRAVEL)] {
            gmail::add(&mut s, n, n, &mail(label, 1), &[], &[gmail::INBOX, label]);
        }
    }
    let mut account = account(&imap, &tls);
    account.semantics = MailSemantics::gmail();
    let app = App::synced(imap, account).await;
    let rows = app.rows().await;
    let from = app.log();
    app.put(gmail::WORK, Some(gmail::TRAVEL)).await;
    app.settled().await;
    let now = app.rows().await;
    let same = |rows: &[Row]| -> Vec<(i64, String)> {
        rows.iter().map(|r| (r.id, r.remote.clone())).collect()
    };
    assert_eq!(same(&now), same(&rows));
    let inside = format!("{}/Work/2026", gmail::TRAVEL);
    assert!(app.row("Work/2026 1").await.folders.contains(&inside));
    let bodies = downloads(&app.imap.lock(), from);
    assert!(
        bodies.iter().all(|l| !l.contains("BODY.PEEK[]")),
        "{bodies:?}"
    );
}
