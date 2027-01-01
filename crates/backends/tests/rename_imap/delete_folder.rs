//! The delete of an IMAP folder through the same parts. One server takes a folder into Trash with
//! one RENAME, and one takes none: there the emails go to Trash in groups. A label goes alone.

use hyperbox_sync::{DeletedFolder, Event};

use super::move_folder::known;
use super::*;

const THERE: &str = "Trash/Clients";

impl App {
    async fn delete(&self, path: &str) -> DeletedFolder {
        let folder = self.folder(path).await.id;
        let deleted = self.engine.delete_folder(self.id, folder).await;
        deleted.unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    async fn undo(&self, deleted: &DeletedFolder) {
        let ids = self.engine.restore_folder(self.id, deleted).await;
        assert!(ids.unwrap().is_empty());
    }

    /// The toast with Undo goes, and the delete has its end.
    async fn delete_for_good(&self, path: &str) {
        let deleted = self.delete(path).await;
        assert!(deleted.groups.is_some(), "{deleted:?}");
        let over = self.engine.end_folder_undo(self.id, &deleted).await;
        over.unwrap();
        self.settled().await;
    }

    /// The server has the folder in Trash and the app stopped before it heard so.
    fn thrown_and_stopped(&self, there: &str) {
        for mailbox in &mut self.imap.lock().mailboxes {
            mailbox.path = renamed(&mailbox.path, there);
        }
        let sql = "UPDATE folder_moves SET sent = 1";
        assert_eq!(self.queue().execute(sql, []).unwrap(), 1);
    }

    /// Every email is where the store says, and nowhere else.
    async fn same_as_the_server(&self) {
        for row in self.rows().await {
            assert_eq!(self.places(&row.subject), row.folders, "{}", row.subject);
        }
    }

    /// The server has each of these emails, and only in Trash.
    fn assert_in_trash(&self, rows: &[Row]) {
        for row in rows.iter().filter(|r| is_ours(&r.folders[0])) {
            assert_eq!(self.places(&row.subject), ["Trash"], "{}", row.subject);
        }
    }
}

fn is_ours(path: &str) -> bool {
    path == "Clients" || path.starts_with("Clients/")
}

/// The commands after `from` that change a mailbox or its mail, by their first words.
fn changes(app: &App, from: usize) -> Vec<String> {
    let all = [
        "RENAME",
        "DELETE",
        "CREATE",
        "APPEND",
        "UID STORE",
        "UID MOVE",
        "UID COPY",
        "EXPUNGE",
        "UID EXPUNGE",
    ];
    let s = app.imap.lock();
    let changes = s.log[from..].iter().filter_map(|line| {
        let found = all.iter().find(|command| line.starts_with(**command));
        found.map(|command| (*command).to_owned())
    });
    changes.collect()
}

fn refusals(events: &mut tokio::sync::broadcast::Receiver<Event>) -> Vec<String> {
    let mut names = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::FolderDeleteRefused { name, .. } = event {
            names.push(name);
        }
    }
    names
}

fn emails_each() -> usize {
    std::env::var("HYPERBOX_RENAME_MAIL").map_or(20, |n| n.parse().unwrap())
}

/// A server whose Trash takes no folder. `told`: LIST says it.
async fn closed(each: usize, told: bool) -> App {
    let tls = localhost();
    let imap = server(&tls, each).await;
    {
        let mut s = imap.lock();
        match told {
            true => s.mailbox("Trash").attributes.push("\\Noinferiors".into()),
            false => s.no_folders_in = Some("Trash".into()),
        }
    }
    let account = account(&imap, &tls);
    App::synced(imap, account).await
}

#[tokio::test(flavor = "multi_thread")]
async fn one_rename_deletes_a_folder_and_undo_brings_it_back() {
    let app = App::new(emails_each()).await;
    let (folders, rows) = (app.folders().await, app.rows().await);
    let from = app.log();
    let started = Instant::now();
    let deleted = app.delete("Clients").await;
    assert_eq!((deleted.groups, deleted.labels), (None, None));
    assert_eq!(app.around("Clients").await.as_deref(), Some("Trash"));
    while app.moves() > 0 {
        assert!(started.elapsed() < WAIT, "no end");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    app.folder(THERE).await;
    let (took, commands) = (started.elapsed(), app.log() - from);
    println!("{} emails: {took:?}, {commands} commands", rows.len());
    assert!(commands < 40, "{:?}", &app.imap.lock().log[from..]);

    app.settled().await;
    assert_eq!(app.rows().await, after(&rows, THERE));
    assert_eq!(ids(&app.folders().await, None), ids(&folders, Some(THERE)));
    assert_eq!(changes(&app, from), ["RENAME"]);

    app.undo(&deleted).await;
    app.settled().await;
    assert_eq!(app.rows().await, rows);
    assert_eq!(ids(&app.folders().await, None), ids(&folders, None));
    assert_eq!(app.around("Clients").await, None);
    assert_eq!(changes(&app, from), ["RENAME", "RENAME"]);
    assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
}

/// Trash has a folder with the name, so this one gets a number there and its own name back.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_trash_has_gets_a_number_until_the_undo() {
    let tls = localhost();
    let imap = server(&tls, 2).await;
    {
        let mut s = imap.lock();
        s.add_mailbox("Trash/Clients", &[], 300);
        let raw = message("before@example.com", "from before");
        s.append("Trash/Clients", &raw, "09-Nov-2026 10:00:00 +0000", &[]);
    }
    let account = account(&imap, &tls);
    let app = App::synced(imap, account).await;
    let rows = app.rows().await;
    let deleted = app.delete("Clients").await;
    app.settled().await;
    let there = "Trash/Clients 2";
    assert_eq!(app.rows().await, after(&rows, there));
    assert_eq!(app.folder(there).await.name, "Clients 2");
    app.undo(&deleted).await;
    app.settled().await;
    assert_eq!(app.rows().await, rows);
    assert_eq!(app.folder("Clients").await.name, "Clients");
    assert_eq!(app.places("from before"), ["Trash/Clients"]);
}

/// The server did the delete, and the app starts again without the answer. With and without an
/// Undo that the person pressed before the start.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_after_the_request_keeps_every_row() {
    for numbered in [false, true] {
        for undone in [false, true] {
            let what = format!("numbered {numbered}, undone {undone}");
            let tls = localhost();
            let imap = server(&tls, 2).await;
            if numbered {
                imap.lock().add_mailbox("Trash/Clients", &[], 300);
            }
            let there = if numbered { "Trash/Clients 2" } else { THERE };
            let account = account(&imap, &tls);
            let mut app = App::synced(imap, account).await;
            let (folders, rows) = (app.folders().await, app.rows().await);
            app.reopen(Box::new(app.store())).await;
            let deleted = app.delete("Clients").await;
            app.thrown_and_stopped(there);
            if undone {
                app.undo(&deleted).await;
            }
            let from = app.log();
            app.start().await;
            app.quiet().await;
            app.settled().await;
            let last = if undone { "Clients" } else { there };
            assert_eq!(app.rows().await, after(&rows, last), "{what}");
            let now = app.folders().await;
            assert_eq!(ids(&now, None), ids(&folders, Some(last)), "{what}");
            let downloads = downloads(&app.imap.lock(), from);
            assert_eq!(downloads, [] as [&str; 0], "{what}");
            if !undone {
                assert_eq!(changes(&app, from), [] as [&str; 0], "{what}");
            }
        }
    }
}

/// A parent without mail goes folder after folder, and the app stopped after the first one.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_after_half_of_a_delete_keeps_every_row() {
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
    let mut app = App::synced(imap, account).await;
    let rows = app.rows().await;
    let root = app.folders().await;
    let root = root.iter().find(|f| !f.holds_mail).unwrap().id;
    app.reopen(Box::new(app.store())).await;
    let deleted = app.engine.delete_folder(app.id, root).await;
    deleted.unwrap();
    let sql = "UPDATE folder_moves SET sent = 1";
    assert_eq!(app.queue().execute(sql, []).unwrap(), 1);
    for mailbox in &mut app.imap.lock().mailboxes {
        if let Some(rest) = mailbox.path.strip_prefix("Clients/Acme") {
            mailbox.path = format!("{THERE}/Acme{rest}");
        }
    }
    let from = app.log();
    app.start().await;
    app.quiet().await;
    app.settled().await;
    let now = app.rows().await;
    assert_eq!(known(&now), known(&rows));
    for row in now.iter().filter(|r| r.subject.starts_with("Clients/")) {
        assert!(row.folders[0].starts_with("Trash/"), "{row:?}");
    }
    app.same_as_the_server().await;
    assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_answer_deletes_it_once() {
    for lists in [0, 3] {
        for undone in [false, true] {
            let app = App::new(2).await;
            let (folders, rows) = (app.folders().await, app.rows().await);
            let mut events = app.engine.events();
            let from = app.log();
            {
                let mut s = app.imap.lock();
                s.cut_next("RENAME", 0);
                for _ in 0..lists {
                    s.fail_after("LIST", 2, "* BYE away");
                }
            }
            let deleted = app.delete("Clients").await;
            if undone {
                // While nobody knows yet where the folder is.
                let end = Instant::now() + WAIT;
                while app.renames() == 0 {
                    assert!(Instant::now() < end, "no request");
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                app.undo(&deleted).await;
            }
            app.settled().await;
            let last = if undone { "Clients" } else { THERE };
            assert_eq!(app.rows().await, after(&rows, last), "{lists} {undone}");
            assert_eq!(ids(&app.folders().await, None), ids(&folders, Some(last)));
            assert_eq!(app.renames(), 1 + usize::from(undone));
            assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
            assert!(refusals(&mut events).is_empty());
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_uidvalidity_in_trash_shows_no_email_twice() {
    let app = App::new(3).await;
    let rows = app.rows().await;
    app.imap.lock().renamed_uidvalidity = Some(999);
    app.delete("Clients").await;
    app.settled().await;
    assert_eq!(app.rows().await.len(), rows.len());
    for row in after(&rows, THERE) {
        assert_eq!(app.row(&row.subject).await.folders, row.folders);
    }
    app.same_as_the_server().await;
}

/// The server says only at the first delete that Trash takes no folder.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_refusal_brings_it_back_and_the_second_delete_goes_in_groups() {
    let app = closed(3, false).await;
    let (folders, rows) = (app.folders().await, app.rows().await);
    let mut events = app.engine.events();
    let from = app.log();
    let first = app.delete("Clients").await;
    assert_eq!(first.groups, None);
    app.settled().await;
    assert_eq!(refusals(&mut events), ["Clients"]);
    assert_eq!(app.rows().await, rows);
    assert_eq!(ids(&app.folders().await, None), ids(&folders, None));
    assert_eq!(app.around("Clients").await, None);
    assert_eq!(changes(&app, from), ["RENAME"]);

    app.delete_for_good("Clients").await;
    assert!(app.paths().iter().all(|path| !is_ours(path)));
    app.assert_in_trash(&rows);
    app.same_as_the_server().await;
    assert_eq!(known(&app.rows().await), known(&rows));
    assert_eq!(app.renames(), 1, "only the first time");
    assert!(refusals(&mut events).is_empty());
}

/// Two folders beside it have names that start the same, and the emails go in a few commands.
#[tokio::test(flavor = "multi_thread")]
async fn a_trash_without_folders_gets_the_emails() {
    let app = closed(emails_each(), true).await;
    let rows = app.rows().await;
    let from = app.log();
    let started = Instant::now();
    app.delete_for_good("Clients").await;
    let commands = app.log() - from;
    println!(
        "{} emails in groups: {:?}, {commands} commands",
        rows.len(),
        started.elapsed()
    );
    app.assert_in_trash(&rows);
    app.same_as_the_server().await;
    assert_eq!(known(&app.rows().await), known(&rows));
    let mut left = app.paths();
    left.sort();
    assert_eq!(left, ["Clients2", "INBOX", "Old", "Old/Clients", "Trash"]);
    let changes = changes(&app, from);
    let deletes = changes.iter().filter(|c| *c == "DELETE").count();
    let moves = changes.iter().filter(|c| *c == "UID MOVE").count();
    assert_eq!(deletes, 4, "{changes:?}");
    assert_eq!(changes.len(), deletes + moves, "{changes:?}");
    assert!(moves < 20, "{changes:?}");
    // The sync reads the new mail of Trash in pages.
    let limit = 250 + rows.len() / 5;
    assert!(commands < limit, "{:?}", &app.imap.lock().log[from..]);
}

/// The app stops after the first group, and again after the first deleted folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_between_two_groups_loses_no_email() {
    for command in ["UID MOVE", "DELETE"] {
        let mut app = closed(5, true).await;
        let rows = app.rows().await;
        let deleted = app.delete("Clients").await;
        let over = app.engine.end_folder_undo(app.id, &deleted).await;
        over.unwrap();
        let end = Instant::now() + WAIT;
        while app.imap.lock().logged(command).is_empty() {
            assert!(Instant::now() < end, "never: {command}");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        app.reopen(Box::new(app.store())).await;
        for row in &rows {
            assert_eq!(app.places(&row.subject).len(), 1, "{}", row.subject);
        }
        app.start().await;
        app.quiet().await;
        app.settled().await;
        assert!(app.paths().iter().all(|path| !is_ours(path)), "{command}");
        app.assert_in_trash(&rows);
        app.same_as_the_server().await;
    }
}

/// An email comes right before the DELETE of a folder that was empty.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_email_goes_to_trash_and_not_with_the_folder() {
    let app = closed(1, true).await;
    let rows = app.rows().await;
    // The first count of the second round sees no email any more.
    let raw = message("late@example.com", "late");
    let add = move |s: &mut Server| {
        if s.mailbox("Clients/Zen").messages.is_empty() {
            s.append("Clients/Zen", &raw, "09-Nov-2026 11:00:00 +0000", &[]);
        }
    };
    let deleted = app.delete("Clients").await;
    let over = app.engine.end_folder_undo(app.id, &deleted).await;
    over.unwrap();
    let end = Instant::now() + WAIT;
    while !app.imap.lock().mailbox("Clients/Zen").messages.is_empty() {
        assert!(Instant::now() < end, "the email stays");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    app.imap.lock().before = Some(("STATUS".into(), Box::new(add)));
    app.settled().await;
    assert!(app.paths().iter().all(|path| !is_ours(path)));
    app.assert_in_trash(&rows);
    assert_eq!(app.places("late"), ["Trash"]);
}

/// Another device renames the folder during the delete: its emails are still there.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_another_device_renamed_stays() {
    let app = closed(2, true).await;
    let rows = app.rows().await;
    let deleted = app.delete("Clients").await;
    for mailbox in &mut app.imap.lock().mailboxes {
        mailbox.path = renamed(&mailbox.path, "Customers");
    }
    let over = app.engine.end_folder_undo(app.id, &deleted).await;
    over.unwrap();
    app.settled().await;
    assert!(app.paths().contains(&"Customers/Acme/2026".to_owned()));
    assert_eq!(app.rows().await.len(), rows.len());
    for row in after(&rows, "Customers") {
        assert_eq!(app.places(&row.subject), row.folders);
    }
    app.same_as_the_server().await;
}

/// No command takes an email out of a label, and the folders of Proton go in groups.
#[tokio::test(flavor = "multi_thread")]
async fn a_proton_label_goes_alone_and_a_folder_in_groups() {
    let tls = localhost();
    let imap = FakeImap::start(Mode::Tls, &tls, PLAIN).await;
    {
        let mut s = imap.lock();
        s.add_mailbox("INBOX", &[], 89);
        s.add_mailbox("Trash", &["\\Trash"], 90);
        s.add_mailbox("Folders", &["\\Noselect"], 91);
        s.add_mailbox("Labels", &["\\Noselect"], 92);
        s.add_mailbox("Folders/Work", &[], 93);
        s.add_mailbox("Labels/Blue", &[], 94);
        for n in 1..=3 {
            let raw = mail("Folders/Work", n);
            let uid = s.append("Folders/Work", &raw, "09-Nov-2026 10:00:00 +0000", &[]);
            s.copy("Folders/Work", uid, "Labels/Blue");
        }
    }
    let mut account = account(&imap, &tls);
    account.profile = ProfileId::Proton;
    let app = App::synced(imap, account).await;
    let from = app.log();
    let label = app.delete("Labels/Blue").await;
    assert!(label.labels.is_some() && label.groups.is_none());
    app.sync().await;
    assert_eq!(changes(&app, from), [] as [&str; 0], "Undo is there");
    let over = app.engine.end_folder_undo(app.id, &label).await;
    over.unwrap();
    let end = Instant::now() + WAIT;
    while app.paths().contains(&"Labels/Blue".to_owned()) {
        assert!(Instant::now() < end, "the label stays");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    app.sync().await;
    assert_eq!(changes(&app, from), ["DELETE"]);
    for n in 1..=3 {
        let subject = format!("Folders/Work {n}");
        assert_eq!(app.places(&subject), ["Folders/Work"]);
    }
    let marks = app.imap.lock().log[from..].join("\n");
    assert!(!marks.contains("\\Deleted") && !marks.contains("EXPUNGE"));

    app.delete_for_good("Folders/Work").await;
    for n in 1..=3 {
        let subject = format!("Folders/Work {n}");
        assert_eq!(app.places(&subject), ["Trash"]);
    }
    assert!(!app.paths().contains(&"Folders/Work".to_owned()));
    assert_eq!(app.renames(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gmail_label_goes_and_every_email_stays_in_all_mail() {
    let tls = localhost();
    let imap = gmail::start(&tls, &[]).await;
    {
        let mut s = imap.lock();
        s.add_mailbox("Work/2026", &[], 300);
        for (n, label) in [(1, gmail::WORK), (2, "Work/2026"), (3, gmail::TRAVEL)] {
            gmail::add(&mut s, n, n, &mail(label, 1), &[], &[label]);
        }
    }
    let mut account = account(&imap, &tls);
    account.semantics = MailSemantics::gmail();
    let app = App::synced(imap, account).await;
    let rows = app.rows().await;
    let from = app.log();

    // The undo before the request: the server hears nothing.
    let label = app.delete(gmail::WORK).await;
    assert!(label.labels.is_some());
    app.sync().await;
    let back = app.engine.restore_folder(app.id, &label).await;
    assert_eq!(back.unwrap().len(), 2);
    app.sync().await;
    assert_eq!(changes(&app, from), [] as [&str; 0]);

    let label = app.delete(gmail::WORK).await;
    let over = app.engine.end_folder_undo(app.id, &label).await;
    over.unwrap();
    let end = Instant::now() + WAIT;
    while app.paths().iter().any(|path| path.starts_with(gmail::WORK)) {
        assert!(Instant::now() < end, "the label stays");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    app.sync().await;
    assert_eq!(changes(&app, from), ["DELETE", "DELETE"]);
    let marks = app.imap.lock().log[from..].join("\n");
    assert!(!marks.contains("\\Deleted") && !marks.contains("EXPUNGE"));
    assert_eq!(app.imap.lock().uids(gmail::ALL).len(), 3);
    assert_eq!(app.rows().await.len(), rows.len());
}

/// "Delete forever" of a folder inside Trash, and then another folder with the same path.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_in_trash_goes_for_good_and_a_new_one_has_its_path() {
    let app = App::new(2).await;
    let rows = app.rows().await;
    app.delete("Clients").await;
    app.settled().await;
    let there = app.folder(THERE).await.id;
    let contents = app.engine.folder_contents(app.id, there).await.unwrap();
    assert_eq!((contents.folders, contents.emails), (4, 8));
    let deleted = app.engine.delete_folder_forever(app.id, &contents).await;
    deleted.unwrap();
    let end = Instant::now() + WAIT;
    loop {
        let sql = "SELECT count(*) FROM folder_removals";
        let waiting: i64 = app.queue().query_row(sql, [], |r| r.get(0)).unwrap();
        if waiting == 0 {
            break;
        }
        assert!(Instant::now() < end, "no end");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    app.settled().await;
    let (gone, left): (Vec<Row>, Vec<Row>) = rows.into_iter().partition(|r| is_ours(&r.folders[0]));
    for row in &gone {
        assert_eq!(app.places(&row.subject), [] as [&str; 0]);
    }
    assert_eq!(app.rows().await, left);

    {
        let mut s = app.imap.lock();
        s.add_mailbox("Clients", &[], 400);
        let raw = message("again@example.com", "again");
        s.append("Clients", &raw, "09-Nov-2026 10:00:00 +0000", &[]);
    }
    app.settled().await;
    app.delete("Clients").await;
    app.settled().await;
    assert_eq!(app.row("again").await.folders, [THERE]);
}
