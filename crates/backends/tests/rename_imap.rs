//! The rename of an IMAP folder through the engine, the store and the backends of the app: the
//! folder, the ones inside and their mail stay the same rows, no mail downloads again, and each
//! stop and each waiting change ends right.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyperbox_auth::{MemorySecrets, SecretKind, Secrets};
use hyperbox_backends::{Backends, Pinned, record_certificate};
use hyperbox_conformance::gmail_imap as gmail;
use hyperbox_conformance::imap::{FakeImap, PASSWORD, Server, USER};
use hyperbox_conformance::servers::{Mode, message};
use hyperbox_conformance::store::FailingStore;
use hyperbox_conformance::tls::{Tls, localhost};
use hyperbox_core::archive::{Choice, choice, with_choice};
use hyperbox_core::contract::model::{
    Account, AccountId, CredentialRef, Endpoint, FlagChanges, Folder, MailBackend, MailSemantics,
    MessageId, ProfileId, Security, ServiceConfig, Smtp, SubmitBackend, ThreadId,
};
use hyperbox_core::contract::store::Store;
use hyperbox_core::contract::{Error, Result};
use hyperbox_imap::Fingerprint;
use hyperbox_store::SqliteStore;
use hyperbox_sync::{AccountState, Change, DEFAULT_POLL, Engine, FolderChange, Mark};

#[path = "rename_imap/delete_folder.rs"]
mod delete_folder;
#[path = "rename_imap/move_folder.rs"]
mod move_folder;

const WAIT: Duration = Duration::from_secs(60);
const PLAIN: &[&str] = &["UIDPLUS", "MOVE", "IDLE"];
/// "Clients" with three Folders inside, and two that only look alike.
const FOLDERS: [&str; 6] = [
    "Clients",
    "Clients/Acme",
    "Clients/Acme/2026",
    "Clients/Zen",
    "Clients2",
    "Old/Clients",
];

fn account(imap: &FakeImap, tls: &Tls) -> Account {
    let endpoint = |port| Endpoint {
        host: "127.0.0.1".into(),
        port,
        security: Security::Tls,
        user: USER.into(),
    };
    let mut account = Account {
        id: AccountId(0),
        address: USER.into(),
        name: "Mail".into(),
        tone: 1,
        profile: ProfileId::Generic,
        identities: Vec::new(),
        mail: ServiceConfig::new(
            MailBackend::Imap(endpoint(imap.address.port())),
            CredentialRef::Password,
        ),
        submit: ServiceConfig::new(
            SubmitBackend::Smtp(Smtp {
                endpoint: endpoint(9),
                saves_sent: true,
            }),
            CredentialRef::Password,
        ),
        calendar: None,
        semantics: MailSemantics::folders(),
        settings: serde_json::json!({ "sync_days": "all" }),
    };
    record_certificate(&mut account, Pinned::Mail, Fingerprint::of(&tls.cert));
    account
}

fn mail(path: &str, n: usize) -> String {
    let id = path.replace('/', ".");
    message(&format!("{id}.{n}@example.com"), &format!("{path} {n}"))
}

/// Each folder with `each` emails, and the Trash with one.
async fn server(tls: &Tls, each: usize) -> FakeImap {
    let imap = FakeImap::start(Mode::Tls, tls, PLAIN).await;
    {
        let mut s = imap.lock();
        s.add_mailbox("INBOX", &[], 89);
        s.add_mailbox("Trash", &["\\Trash"], 90);
        s.add_mailbox("Old", &[], 91);
        for (path, uidvalidity) in FOLDERS.into_iter().zip(200..) {
            s.add_mailbox(path, &[], uidvalidity);
        }
        for path in FOLDERS.into_iter().chain(["INBOX", "Trash"]) {
            for n in 1..=each {
                s.append(path, &mail(path, n), "09-Nov-2026 10:00:00 +0000", &[]);
            }
        }
    }
    imap
}

struct App {
    engine: Engine,
    backends: Backends,
    id: AccountId,
    imap: FakeImap,
    files: tempfile::TempDir,
}

/// One stored email.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Row {
    id: i64,
    thread: i64,
    remote: String,
    subject: String,
    folders: Vec<String>,
    unread: bool,
    text: Option<String>,
}

async fn open(store: Box<dyn Store>, files: &Path, backends: &Backends) -> Engine {
    let engine = Engine::open(store, files.join("queue.sqlite"), Duration::ZERO)
        .await
        .unwrap();
    engine.set_folder_paths(backends.folder_paths());
    engine
}

impl App {
    async fn synced(imap: FakeImap, account: Account) -> Self {
        let files = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecrets::new());
        let backends = Backends::new(Some(secrets.clone()), None);
        let store = SqliteStore::open(files.path().join("mail.sqlite")).unwrap();
        let engine = open(Box::new(store), files.path(), &backends).await;
        let id = engine.add_account(account).await.unwrap();
        let kind = SecretKind::Password;
        secrets.store(id, kind, PASSWORD).await.unwrap();
        let app = Self {
            engine,
            backends,
            id,
            imap,
            files,
        };
        app.start().await;
        app.quiet().await;
        app
    }

    async fn new(each: usize) -> Self {
        let tls = localhost();
        let imap = server(&tls, each).await;
        let account = account(&imap, &tls);
        Self::synced(imap, account).await
    }

    fn store(&self) -> SqliteStore {
        SqliteStore::open(self.files.path().join("mail.sqlite")).unwrap()
    }

    /// The app starts again. The loops do not run.
    async fn reopen(&mut self, store: Box<dyn Store>) {
        self.engine.shutdown().await;
        self.engine = open(store, self.files.path(), &self.backends).await;
    }

    async fn start(&self) {
        let session = self.backends.build(&self.record().await).unwrap();
        self.engine.start(self.id, session, DEFAULT_POLL).unwrap();
    }

    async fn record(&self) -> Account {
        let accounts = self.engine.read(|s| s.accounts()).await.unwrap();
        accounts.into_iter().find(|a| a.id == self.id).unwrap()
    }

    /// Waits until the loop is idle and the rows, with their bodies, stay the same.
    async fn quiet(&self) {
        let end = Instant::now() + WAIT;
        let (mut calm, mut last) = (0, Vec::new());
        while calm < 8 {
            let state = self.engine.account_state(self.id);
            assert!(Instant::now() < end, "no end: {state:?}");
            tokio::time::sleep(Duration::from_millis(25)).await;
            let rows = self.rows().await;
            let all = rows.iter().all(|r| r.text.is_some());
            let same = state == Some(AccountState::Idle) && all && rows == last;
            calm = if same { calm + 1 } else { 0 };
            last = rows;
        }
    }

    async fn sync(&self) {
        self.engine.wake(self.id);
        self.quiet().await;
    }

    async fn folders(&self) -> Vec<Folder> {
        let id = self.id;
        self.engine.read(move |s| s.folders(id)).await.unwrap()
    }

    async fn folder(&self, path: &str) -> Folder {
        let all = self.folders().await;
        let found = all.iter().find(|f| f.remote_id == path);
        found.unwrap_or_else(|| panic!("{path}: {all:?}")).clone()
    }

    async fn rename(&self, path: &str, name: &str) -> Result<Folder> {
        let folder = self.folder(path).await.id;
        self.engine.rename_folder(self.id, folder, name).await
    }

    async fn rows(&self) -> Vec<Row> {
        let account = self.id;
        let read = move |s: &dyn Store| {
            let folders = s.folders(account)?;
            let names: BTreeMap<_, _> = folders.into_iter().map(|f| (f.id, f.remote_id)).collect();
            let ids = s.remote_ids(account)?;
            let mut rows = Vec::new();
            for thread in s.threads_for_remote(account, &ids)? {
                for (m, body) in s.thread(thread)? {
                    let mut folders: Vec<_> = m.folders.iter().map(|f| names[f].clone()).collect();
                    folders.sort();
                    rows.push(Row {
                        id: m.id.0,
                        thread: thread.0,
                        remote: m.remote_id,
                        subject: m.subject,
                        folders,
                        unread: !m.flags.seen,
                        text: body.text.filter(|_| !body.missing),
                    });
                }
            }
            rows.sort();
            Ok(rows)
        };
        self.engine.read(read).await.unwrap()
    }

    async fn row(&self, subject: &str) -> Row {
        let mut rows = self.rows().await;
        rows.retain(|r| r.subject == subject);
        assert_eq!(rows.len(), 1, "{subject}: {rows:?}");
        rows.remove(0)
    }

    /// The names of the folders that have the email on the server.
    fn places(&self, subject: &str) -> Vec<String> {
        let s = self.imap.lock();
        let has = |m: &&hyperbox_conformance::imap::Mailbox| {
            let text = format!("Subject: {subject}\r\n");
            m.messages
                .iter()
                .any(|m| String::from_utf8_lossy(&m.raw).contains(&text))
        };
        s.mailboxes
            .iter()
            .filter(has)
            .map(|m| m.path.clone())
            .collect()
    }

    fn log(&self) -> usize {
        self.imap.lock().log.len()
    }

    /// The rename on the server, as a stop right after the answer leaves it: the row stands, and
    /// neither file has the new ids.
    fn renamed_and_stopped(&self, new: &str) {
        let mut s = self.imap.lock();
        for mailbox in &mut s.mailboxes {
            if let Some(rest) = mailbox.path.strip_prefix("Clients")
                && (rest.is_empty() || rest.starts_with('/'))
            {
                mailbox.path = format!("{new}{rest}");
            }
        }
        let queue = rusqlite::Connection::open(self.files.path().join("queue.sqlite")).unwrap();
        let row = "INSERT INTO folder_renames (account, remote_id, name) VALUES (?, 'Clients', ?)";
        queue.execute(row, (self.id.0, new)).unwrap();
    }

    fn waiting(&self) -> i64 {
        let queue = rusqlite::Connection::open(self.files.path().join("queue.sqlite")).unwrap();
        let sql = "SELECT count(*) FROM folder_renames";
        queue.query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

/// The commands after `from` that read a header or a body.
fn downloads(s: &Server, from: usize) -> Vec<String> {
    let reads = |l: &&String| {
        ["BODY", "HEADER", "RFC822", "ENVELOPE"]
            .iter()
            .any(|w| l.contains(w))
    };
    s.log[from..].iter().filter(reads).cloned().collect()
}

/// The path after "Clients" got the name `new`.
fn renamed(path: &str, new: &str) -> String {
    match path.strip_prefix("Clients") {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{new}{rest}"),
        _ => path.to_owned(),
    }
}

/// The same rows, with the new paths.
fn after(rows: &[Row], new: &str) -> Vec<Row> {
    let id = |id: &str| {
        let (path, rest) = id.rsplit_once('/').unwrap();
        format!("{}/{rest}", renamed(path, new))
    };
    let row = |r: &Row| Row {
        remote: id(&r.remote),
        folders: r.folders.iter().map(|path| renamed(path, new)).collect(),
        ..r.clone()
    };
    rows.iter().map(row).collect()
}

fn ids(folders: &[Folder], new: Option<&str>) -> Vec<(i64, String)> {
    let path = |f: &Folder| new.map_or(f.remote_id.clone(), |new| renamed(&f.remote_id, new));
    let mut ids: Vec<_> = folders.iter().map(|f| (f.id.0, path(f))).collect();
    ids.sort();
    ids
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rename_keeps_every_row_and_downloads_nothing() {
    let each: usize = std::env::var("HYPERBOX_RENAME_MAIL").map_or(20, |n| n.parse().unwrap());
    let app = App::new(each).await;
    let (folders, rows) = (app.folders().await, app.rows().await);
    assert_eq!(rows.len(), 8 * each);
    app.engine.select_folder(app.id, Some("Clients".into()));
    let from = app.log();

    let started = Instant::now();
    let answer = app.rename("Clients", "Customers").await.unwrap();
    let took = started.elapsed();
    let commands = app.log() - from;
    println!("{} emails: {took:?}, {commands} commands", rows.len());
    assert_eq!(
        (&*answer.remote_id, &*answer.name),
        ("Customers", "Customers")
    );
    assert_eq!(app.rows().await, after(&rows, "Customers"));
    assert_eq!(
        app.engine.selected_folder(app.id).as_deref(),
        Some("Customers")
    );

    app.sync().await;
    assert_eq!(app.rows().await, after(&rows, "Customers"));
    assert_eq!(
        ids(&app.folders().await, None),
        ids(&folders, Some("Customers"))
    );
    assert_eq!(app.waiting(), 0);
    let s = app.imap.lock();
    assert_eq!(downloads(&s, from), [] as [&str; 0]);
    assert_eq!(s.logged("RENAME").len(), 1);
    assert!(commands < 30, "{:?}", &s.log[from..]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_with_any_character_keeps_the_mail() {
    let app = App::new(2).await;
    for name in ["Entwürfe & 日本", r#"say "hi" \ 100% *"#, "clients"] {
        let (folder, rows) = {
            let all = app.folders().await;
            let found = all.iter().find(|f| f.parent.is_none() && f.role.is_none());
            let old = ["Old", "Clients2"];
            let found = all
                .iter()
                .find(|f| f.parent.is_none() && f.role.is_none() && !old.contains(&&*f.name))
                .or(found);
            (found.unwrap().clone(), app.rows().await)
        };
        let from = app.log();
        let answer = app.engine.rename_folder(app.id, folder.id, name).await;
        let answer = answer.unwrap();
        assert_eq!((answer.id, &*answer.name), (folder.id, name));
        app.sync().await;
        let now = app.rows().await;
        let same = |rows: &[Row]| -> Vec<(i64, i64, Option<String>)> {
            rows.iter()
                .map(|r| (r.id, r.thread, r.text.clone()))
                .collect()
        };
        assert_eq!(same(&now), same(&rows), "{name}");
        assert_eq!(app.folder("Clients2").await.name, "Clients2");
        assert_eq!(app.folder("Old/Clients").await.name, "Clients");
        assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
    }
}

async fn thread(app: &App, subject: &str) -> ThreadId {
    ThreadId(app.row(subject).await.thread)
}

/// Each change waits in the queue with an old id when the app starts, and the server has the new
/// paths already.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_before_the_save_keeps_the_mail_and_the_waiting_changes() {
    let mut app = App::new(3).await;
    let rows = app.rows().await;
    app.reopen(Box::new(app.store())).await;

    let read = FlagChanges {
        seen: Some(true),
        ..Default::default()
    };
    for subject in ["Clients 1", "Clients/Acme 1"] {
        let id = MessageId(app.row(subject).await.id);
        let meta = app
            .engine
            .read(move |s| Ok(s.message(id)?.1))
            .await
            .unwrap();
        app.engine.mark(vec![Mark::new(meta, read)]).await.unwrap();
    }
    let (inside, from) = (
        app.folder("Clients/Acme/2026").await,
        app.folder("Clients").await,
    );
    let other = app.folder("Clients2").await.id;
    let changes = vec![
        Change::Move {
            thread: thread(&app, "INBOX 1").await,
            to: inside.id,
            from: None,
        },
        Change::Move {
            thread: thread(&app, "Clients 2").await,
            to: other,
            from: Some(from.id),
        },
        Change::Trash(thread(&app, "Clients/Zen 2").await),
    ];
    for changed in app.engine.change(changes).await.unwrap() {
        changed.unwrap();
    }
    let gone = MessageId(app.row("Trash 1").await.id);
    app.engine.delete_forever(vec![gone]).await.unwrap();

    app.renamed_and_stopped("Customers");
    let from = app.log();
    app.start().await;
    app.quiet().await;
    app.sync().await;
    assert_eq!(app.waiting(), 0);

    let places = |subject: &str| app.places(subject);
    assert_eq!(places("INBOX 1"), ["Customers/Acme/2026"]);
    assert_eq!(places("Clients 2"), ["Clients2"]);
    assert_eq!(places("Clients/Zen 2"), ["Trash"]);
    assert_eq!(places("Trash 1"), [] as [&str; 0]);
    let now = app.rows().await;
    assert_eq!(now.len(), rows.len() - 1);
    for (path, subject) in [
        ("Customers", "Clients 1"),
        ("Customers/Acme", "Clients/Acme 1"),
    ] {
        let row = app.row(subject).await;
        assert!(!row.unread);
        assert_eq!(row.folders, [path]);
        let seen = app.imap.lock().flags_of(path, 1);
        assert_eq!(seen, ["\\Seen"], "{subject}");
    }
    for row in &now {
        let before = rows.iter().find(|r| r.subject == row.subject).unwrap();
        assert_eq!((row.id, row.thread), (before.id, before.thread));
        assert_eq!(app.places(&row.subject), row.folders, "{}", row.subject);
    }
    let s = app.imap.lock();
    let bodies = downloads(&s, from);
    let bodies: Vec<_> = bodies
        .iter()
        .filter(|l| l.contains("BODY.PEEK[]"))
        .collect();
    assert!(bodies.is_empty(), "{bodies:?}");
}

/// The app stops when the store has nothing of the new ids, or all of them, and the queue has
/// them already: the files as they are at that moment.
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
        app.rename("Clients", "Customers").await.unwrap();
        app.engine.shutdown().await;

        app.files = stopped;
        assert_eq!(app.waiting(), 1);
        let saved = app.store().folders(app.id).unwrap();
        assert_eq!(saved.iter().any(|f| f.remote_id == "Customers"), written);
        let from = app.log();
        app.engine = open(Box::new(app.store()), app.files.path(), &app.backends).await;
        // Before the loop runs: what the person sees offline is whole.
        assert_eq!(app.rows().await, after(&rows, "Customers"));
        assert_eq!(app.waiting(), 0);
        assert_eq!(app.folder("Customers").await.name, "Customers");
        app.start().await;
        app.quiet().await;
        app.sync().await;
        assert_eq!(app.rows().await, after(&rows, "Customers"));
        assert_eq!(
            ids(&app.folders().await, None),
            ids(&folders, Some("Customers"))
        );
        assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_after_the_rename_loses_nothing() {
    let app = App::new(2).await;
    let (folders, rows) = (app.folders().await, app.rows().await);
    let from = app.log();
    {
        let mut s = app.imap.lock();
        s.cut_next("RENAME", 0);
        for _ in 0..3 {
            s.fail_after("LIST", 2, "* BYE away");
        }
    }
    let folder = app.rename("Clients", "Customers").await.unwrap();
    assert_eq!(folder.name, "Customers");
    app.sync().await;
    app.sync().await;
    assert_eq!(app.waiting(), 0);
    assert_eq!(app.rows().await, after(&rows, "Customers"));
    assert_eq!(
        ids(&app.folders().await, None),
        ids(&folders, Some("Customers"))
    );
    let s = app.imap.lock();
    assert_eq!(s.logged("RENAME").len(), 1);
    assert_eq!(downloads(&s, from), [] as [&str; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_keeps_the_name_and_the_mail() {
    let app = App::new(1).await;
    let (folders, rows) = (app.folders().await, app.rows().await);
    let refused = |answer: Result<Folder>| match answer {
        Err(Error::Rejected(reason)) => reason,
        other => panic!("{other:?}"),
    };
    let exists = refused(app.rename("Clients", "CLIENTS2").await);
    assert_eq!(exists, hyperbox_core::new_folder::EXISTS);
    app.imap.lock().fail_next("RENAME", "NO [NOPERM] no right");
    refused(app.rename("Clients", "Customers").await);
    for answer in ["NO [LIMIT] too many", "NO [INUSE] busy"] {
        app.imap.lock().fail_next("RENAME", answer);
        assert!(app.rename("Clients", "Customers").await.is_err());
        assert_eq!(app.waiting(), 0);
    }
    {
        let mut s = app.imap.lock();
        s.mailboxes.retain(|m| m.path != "Clients2");
    }
    let gone = app.rename("Clients2", "Customers").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert_eq!(app.waiting(), 0);
    app.sync().await;
    let mut kept = rows;
    kept.retain(|r| r.folders != ["Clients2"]);
    assert_eq!(app.rows().await, kept);
    let mut all = ids(&folders, None);
    all.retain(|(_, path)| path != "Clients2");
    assert_eq!(ids(&app.folders().await, None), all);
}

/// The server does not end the rename, and the person still gets new mail, also in the folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_server_still_gives_new_mail() {
    let mut app = App::new(2).await;
    let rows = app.rows().await;
    app.reopen(Box::new(app.store())).await;
    // The request never reached the server.
    app.renamed_and_stopped("Clients");
    let queue = rusqlite::Connection::open(app.files.path().join("queue.sqlite")).unwrap();
    queue
        .execute("UPDATE folder_renames SET name = 'Customers'", [])
        .unwrap();
    {
        let mut s = app.imap.lock();
        for _ in 0..40 {
            s.fail_next("RENAME", "NO [UNAVAILABLE] later");
        }
        for path in ["INBOX", "Clients/Acme"] {
            let raw = mail(path, 9);
            s.append(path, &raw, "09-Nov-2026 11:00:00 +0000", &[]);
        }
    }
    app.start().await;
    app.quiet().await;
    app.sync().await;
    assert_eq!(app.waiting(), 1);
    assert_eq!(app.rows().await.len(), rows.len() + 2);
    assert_eq!(app.row("Clients/Acme 9").await.folders, ["Clients/Acme"]);
    app.imap.lock().failures.clear();
    app.sync().await;
    assert_eq!(app.waiting(), 0);
    assert_eq!(app.row("Clients/Acme 9").await.folders, ["Customers/Acme"]);
    let now = app.rows().await;
    for row in after(&rows, "Customers") {
        assert!(now.contains(&row), "{row:?}");
    }
}

/// Hyperbox cannot see which paths the server has, so no list of the folders reaches the store.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_fails_takes_no_mail_away() {
    let mut app = App::new(2).await;
    let rows = app.rows().await;
    app.reopen(Box::new(app.store())).await;
    app.renamed_and_stopped("Customers");
    let from = app.log();
    for _ in 0..6 {
        app.imap.lock().fail_next("LIST", "NO [UNAVAILABLE] later");
    }
    app.start().await;
    while app.waiting() > 0 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        app.engine.wake(app.id);
    }
    app.quiet().await;
    assert!(app.imap.lock().failures.is_empty());
    assert_eq!(app.rows().await, after(&rows, "Customers"));
    assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
}

/// One email in two folders is one row, and a mark reaches both copies.
#[tokio::test(flavor = "multi_thread")]
async fn the_copies_of_an_email_stay_one() {
    for own in ["Clients", "Clients2"] {
        let tls = localhost();
        let imap = server(&tls, 1).await;
        let to = if own == "Clients" {
            "Clients2"
        } else {
            "Clients"
        };
        let uid = imap.lock().copy(own, 1, to);
        let account = account(&imap, &tls);
        let app = App::synced(imap, account).await;
        let subject = format!("{own} 1");
        let before = app.row(&subject).await;
        assert_eq!(before.folders, ["Clients", "Clients2"]);
        app.rename("Clients", "Customers").await.unwrap();
        let id = MessageId(before.id);
        let meta = app
            .engine
            .read(move |s| Ok(s.message(id)?.1))
            .await
            .unwrap();
        let read = FlagChanges {
            seen: Some(true),
            ..Default::default()
        };
        app.engine.mark(vec![Mark::new(meta, read)]).await.unwrap();
        app.sync().await;
        let now = app.row(&subject).await;
        assert_eq!(now.id, before.id);
        assert_eq!(now.folders, ["Clients2", "Customers"]);
        let mut s = app.imap.lock();
        for (path, uid) in [(own, 1), (to, uid)] {
            let flags = s.flags_of(&renamed(path, "Customers"), uid);
            assert_eq!(flags, ["\\Seen"], "{path}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undo_of_a_whole_folder_reaches_the_renamed_one() {
    let app = App::new(3).await;
    let folder = app.folder("Clients/Acme").await.id;
    let changed = app
        .engine
        .change_folder(app.id, folder, false, FolderChange::Read);
    let changed = changed.await.unwrap();
    app.quiet().await;
    app.rename("Clients", "Customers").await.unwrap();
    let change = changed.undo.expect("it can be undone");
    assert_eq!(app.engine.undo_folder_change(change).await.unwrap(), 3);
    app.sync().await;
    for n in 1..=3 {
        assert!(app.row(&format!("Clients/Acme {n}")).await.unread);
        let flags = app.imap.lock().flags_of("Customers/Acme", n);
        assert!(flags.is_empty(), "{flags:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_uidvalidity_shows_no_email_twice() {
    let app = App::new(3).await;
    let rows = app.rows().await;
    app.imap.lock().renamed_uidvalidity = Some(999);
    app.rename("Clients", "Customers").await.unwrap();
    app.sync().await;
    app.sync().await;
    let now = app.rows().await;
    assert_eq!(now.len(), rows.len());
    for row in &rows {
        let paths: Vec<_> = row
            .folders
            .iter()
            .map(|p| renamed(p, "Customers"))
            .collect();
        assert_eq!(app.row(&row.subject).await.folders, paths);
    }
}

/// The server renames only the folders inside, one of them at the second try.
#[tokio::test(flavor = "multi_thread")]
async fn a_parent_without_mail_changes_folder_after_folder() {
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
    let answer = app.engine.rename_folder(app.id, root.id, "Customers");
    assert_eq!(answer.await.unwrap().name, "Customers");
    app.sync().await;
    app.sync().await;
    assert_eq!(app.waiting(), 0);
    assert_eq!(app.rows().await, after(&rows, "Customers"));
    let now = app.folders().await;
    let row = now.iter().find(|f| f.id == root.id).unwrap();
    assert_eq!((&*row.name, row.holds_mail), ("Customers", false));
    assert_eq!(now.iter().filter(|f| !f.holds_mail).count(), 1);
    let inside = now.iter().filter(|f| f.parent == Some(root.id)).count();
    assert_eq!(inside, 2);
    assert_eq!(downloads(&app.imap.lock(), from), [] as [&str; 0]);
}

/// The store still has a folder that another device deleted, and its name goes to this one.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_of_a_folder_that_is_gone_takes_none_of_its_mail() {
    let app = App::new(2).await;
    let rows = app.rows().await;
    let clients = app.folder("Clients").await.id;
    app.imap.lock().mailboxes.retain(|m| m.path != "Clients2");
    let answer = app.rename("Clients", "Clients2").await.unwrap();
    assert_eq!((answer.id, &*answer.remote_id), (clients, "Clients2"));
    app.sync().await;
    app.sync().await;
    let mut wanted = rows;
    wanted.retain(|r| r.folders != ["Clients2"]);
    assert_eq!(app.rows().await, after(&wanted, "Clients2"));
    assert_eq!(
        app.folders()
            .await
            .iter()
            .filter(|f| f.name == "Clients2")
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_open_folder_gets_its_new_mail() {
    let tls = localhost();
    let imap = server(&tls, 1).await;
    let mut account = account(&imap, &tls);
    // So many that the open folder has one of its own.
    account.semantics.max_connections = 15;
    let app = App::synced(imap, account).await;
    app.engine.select_folder(app.id, Some("Clients".into()));
    let page = app.engine.folder_page(app.id, "Clients".into(), None);
    page.await.unwrap();
    app.rename("Clients", "Customers").await.unwrap();
    app.quiet().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let raw = mail("Clients", 7);
    let from = app.log();
    app.imap
        .lock()
        .append("Customers", &raw, "09-Nov-2026 11:00:00 +0000", &[]);
    let end = Instant::now() + Duration::from_secs(10);
    while app.rows().await.iter().all(|r| r.subject != "Clients 7") {
        assert!(Instant::now() < end, "{:?}", &app.imap.lock().log[from..]);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_chosen_archive_folder_stays_chosen() {
    let app = App::new(1).await;
    let mut record = app.record().await;
    let chosen = Choice {
        id: "Clients/Zen".into(),
        name: "Clients/Zen".into(),
    };
    record.settings = with_choice(&record.settings, Some(&chosen));
    app.engine.update_account(record).await.unwrap();
    app.rename("Clients", "Customers").await.unwrap();
    let now = choice(&app.record().await.settings).unwrap();
    assert_eq!((&*now.id, &*now.name), ("Customers/Zen", "Customers/Zen"));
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
    assert!(rows.iter().all(|r| r.remote.starts_with("gm:")), "{rows:?}");
    let folder = app.folder(gmail::WORK).await.id;
    let answer = app
        .engine
        .rename_folder(app.id, folder, "Job")
        .await
        .unwrap();
    assert_eq!((answer.id, &*answer.remote_id), (folder, "Job"));
    app.sync().await;
    let now = app.rows().await;
    let same = |rows: &[Row]| -> Vec<(i64, String)> {
        rows.iter().map(|r| (r.id, r.remote.clone())).collect()
    };
    assert_eq!(same(&now), same(&rows));
    assert!(
        app.row("Work/2026 1")
            .await
            .folders
            .contains(&"Job/2026".into())
    );
}
