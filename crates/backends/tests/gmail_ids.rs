//! A Gmail Account with an app password gets Gmail's ids: through the engine, the store and the
//! backends of the app, on Gmail's IMAP as the fake server shows it. Nothing lost, nothing
//! doubled, no mail read again, and each case that can come between.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use hyperbox_auth::{MemorySecrets, SecretKind, Secrets};
use hyperbox_backends::{Backends, Pinned, can_use_gmail_ids, record_certificate};
use hyperbox_conformance::engine::{gmail_account, google_imap_account, imap_account};
use hyperbox_conformance::gmail_imap::{
    self as gmail, ALL, DRAFTS, INBOX, SENT, SPAM, STARRED, TRASH, TRAVEL, WORK,
};
use hyperbox_conformance::imap::{FakeImap, PASSWORD, Server, USER};
use hyperbox_conformance::mail::Fake;
use hyperbox_conformance::servers::{Mode, message, password};
use hyperbox_conformance::tls::{Tls, localhost};
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{
    Account, AccountId, CredentialRef, Endpoint, FlagChanges, FolderId, MailBackend, MailSemantics,
    MessageId, ProfileId, Security, ServiceConfig, Smtp, SubmitBackend, ThreadId,
};
use hyperbox_core::contract::session::Session;
use hyperbox_imap::{CertPin, Fingerprint, ImapSettings, ImapSource};
use hyperbox_store::SqliteStore;
use hyperbox_sync::{AccountState, DEFAULT_POLL, Engine, Switched};

const WAIT: Duration = Duration::from_secs(60);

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
        name: "Gmail".into(),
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

struct App {
    engine: Engine,
    backends: Backends,
    id: AccountId,
    /// How often the server said that it is Gmail.
    found: Arc<AtomicUsize>,
    files: tempfile::TempDir,
}

async fn open(files: &Path) -> Engine {
    let store = SqliteStore::open(files.join("mail.sqlite")).unwrap();
    let queue = files.join("queue.sqlite");
    Engine::open(Box::new(store), queue, Duration::ZERO)
        .await
        .unwrap()
}

/// The app with this Account, synced.
async fn synced(account: Account) -> App {
    let app = added(account).await;
    app.start().await;
    app.quiet().await;
    app
}

/// The app with this Account. Its loop does not run.
async fn added(account: Account) -> App {
    let files = tempfile::tempdir().unwrap();
    let engine = open(files.path()).await;
    let id = engine.add_account(account).await.unwrap();
    let secrets = Arc::new(MemorySecrets::new());
    let kind = SecretKind::Password;
    secrets.store(id, kind, PASSWORD).await.unwrap();
    let backends = Backends::new(Some(secrets), None);
    let found = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&found);
    backends.on_gmail_ids(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
    });
    App {
        engine,
        backends,
        id,
        found,
        files,
    }
}

/// One stored email.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    id: i64,
    thread: i64,
    remote: String,
    subject: String,
    folders: Vec<String>,
    unread: bool,
    starred: bool,
    text: Option<String>,
}

impl App {
    async fn record(&self) -> Account {
        let id = self.id;
        let accounts = self.engine.read(|s| s.accounts()).await.unwrap();
        accounts.into_iter().find(|a| a.id == id).unwrap()
    }

    /// Starts the loop as the app does, for the Account as it is saved.
    async fn start(&self) {
        let session = self.backends.build(&self.record().await).unwrap();
        self.engine.start(self.id, session, DEFAULT_POLL).unwrap();
    }

    /// Waits until the loop has nothing more to do.
    async fn quiet(&self) {
        self.calm(|row| row).await;
    }

    /// Waits until the loop is idle, and what `seen` says of each row stays the same.
    async fn calm<T: PartialEq>(&self, seen: impl Fn(Row) -> T) {
        let end = Instant::now() + WAIT;
        let mut calm = 0;
        let mut last = Vec::new();
        while calm < 8 {
            assert!(
                Instant::now() < end,
                "no end: {:?}",
                self.engine.account_state(self.id)
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
            let idle = self.engine.account_state(self.id) == Some(AccountState::Idle);
            let rows: Vec<T> = self.rows().await.into_iter().map(&seen).collect();
            calm = if idle && rows == last { calm + 1 } else { 0 };
            last = rows;
        }
    }

    /// Asks for new mail now.
    async fn sync(&self) {
        self.engine.wake(self.id);
        self.quiet().await;
    }

    async fn list(&self) -> Result<(), Error> {
        let ids = self.backends.gmail_ids(&self.record().await).unwrap();
        self.engine.list_gmail_ids(self.id, ids.as_ref()).await
    }

    async fn switch(&self) -> Switched {
        let ids = self.backends.gmail_ids(&self.record().await).unwrap();
        self.engine.switch_to_gmail(self.id, ids).await.unwrap()
    }

    /// The whole move, and the loop with Gmail's ids after it.
    async fn to_gmail(&self) {
        while self.list().await.is_err() {}
        assert_eq!(self.switch().await, Switched::Done);
        self.start().await;
        self.quiet().await;
    }

    async fn rows(&self) -> Vec<Row> {
        let account = self.id;
        self.engine
            .read(move |s| {
                let names: BTreeMap<FolderId, String> = s
                    .folders(account)?
                    .into_iter()
                    .map(|f| (f.id, f.remote_id))
                    .collect();
                let ids = s.remote_ids(account)?;
                let mut rows = Vec::new();
                for thread in s.threads_for_remote(account, &ids)? {
                    for (m, body) in s.thread(thread)? {
                        let mut folders: Vec<_> =
                            m.folders.iter().map(|f| names[f].clone()).collect();
                        folders.sort();
                        rows.push(Row {
                            id: m.id.0,
                            thread: thread.0,
                            remote: m.remote_id,
                            subject: m.subject,
                            folders,
                            unread: !m.flags.seen,
                            starred: m.flags.starred,
                            text: body.text.filter(|_| !body.missing),
                        });
                    }
                }
                rows.sort_by_key(|r| r.id);
                Ok(rows)
            })
            .await
            .unwrap()
    }

    async fn row(&self, subject: &str) -> Row {
        let mut rows = self.rows().await;
        rows.retain(|r| r.subject == subject);
        assert_eq!(rows.len(), 1, "{subject}: {rows:?}");
        rows.remove(0)
    }
}

fn threads(rows: &[Row]) -> usize {
    let mut threads: Vec<_> = rows.iter().map(|r| r.thread).collect();
    threads.sort_unstable();
    threads.dedup();
    threads.len()
}

/// Unread emails in each Folder.
fn unread(rows: &[Row]) -> BTreeMap<&str, usize> {
    let mut unread = BTreeMap::new();
    for row in rows.iter().filter(|r| r.unread) {
        for folder in &row.folders {
            *unread.entry(folder.as_str()).or_default() += 1;
        }
    }
    unread
}

/// The commands after `from` that read a header or a body.
fn reads(s: &Server, from: usize) -> Vec<String> {
    let log = s.log[from..].iter();
    log.filter(|l| l.contains("BODY") || l.contains("HEADER") || l.contains("RFC822"))
        .cloned()
        .collect()
}

fn mail(n: u64) -> String {
    message(&format!("{n}@example.com"), &format!("Mail {n}"))
}

/// One email of each kind. The subject says which one.
fn mailbox(s: &mut Server) {
    let seen = &["\\Seen"][..];
    let mut put = |id: u64, subject: &str, flags: &[&str], labels: &[&str]| {
        let raw = message(&format!("{id}@example.com"), subject);
        gmail::add(s, id, id, &raw, flags, labels);
    };
    put(11, "three labels", &[], &[INBOX, WORK, TRAVEL]);
    put(12, "archived", seen, &[]);
    put(13, "archived with a label", &[], &[WORK]);
    put(14, "in trash", seen, &[TRASH]);
    put(15, "spam", &[], &[SPAM]);
    put(16, "starred", &["\\Flagged"], &[INBOX, STARRED]);
    put(17, "a draft", &["\\Seen", "\\Draft"], &[DRAFTS]);
    put(18, "sent", seen, &[SENT]);
}

async fn gmail_of(hidden: &[&str], fill: impl FnOnce(&mut Server)) -> (FakeImap, App) {
    let tls = localhost();
    let imap = gmail::start(&tls, hidden).await;
    fill(&mut imap.lock());
    let app = synced(account(&imap, &tls)).await;
    (imap, app)
}

#[tokio::test(flavor = "multi_thread")]
async fn each_email_keeps_its_row_and_nothing_is_read_again() {
    let (imap, app) = gmail_of(&[], mailbox).await;
    assert!(app.found.load(Ordering::Relaxed) > 0, "the server is Gmail");
    let before = app.rows().await;
    let from = imap.lock().log.len();
    app.to_gmail().await;
    let after = app.rows().await;

    assert_eq!(before.len(), 8);
    let named: Vec<Row> = (before.iter().cloned().zip(&after))
        .map(|(old, new)| Row {
            remote: new.remote.clone(),
            ..old
        })
        .collect();
    assert_eq!(after, named, "only the id of an email changes");
    assert!(
        after.iter().all(|r| r.remote.starts_with("gm:")),
        "{after:?}"
    );
    assert_eq!(app.row("three labels").await.remote, "gm:11");
    let folders = app.row("three labels").await.folders;
    assert_eq!(folders, [INBOX, TRAVEL, WORK, ALL]);
    assert_eq!(threads(&before), threads(&after));
    assert_eq!(unread(&before), unread(&after));
    assert_eq!(reads(&imap.lock(), from), Vec::<String>::new());
    let record = app.record().await;
    assert_eq!(
        record.semantics,
        MailSemantics {
            max_connections: record.semantics.max_connections,
            poll: record.semantics.poll,
            ..MailSemantics::gmail()
        }
    );

    // A second start changes nothing, and a full sync neither: the names are Gmail's own.
    app.sync().await;
    assert_eq!(app.rows().await, after);
}

/// A reply goes in the Thread of a row from before, and a change on the server reaches the row.
#[tokio::test(flavor = "multi_thread")]
async fn new_mail_and_changes_reach_the_rows_from_before() {
    let (imap, app) = gmail_of(&[], mailbox).await;
    let old = app.row("three labels").await;
    app.to_gmail().await;
    {
        let mut s = imap.lock();
        // Without References: only Gmail's conversation says where it goes.
        let raw = message("reply@example.com", "a reply");
        gmail::add(&mut s, 30, 11, &raw, &[], &[INBOX]);
        for path in [INBOX, WORK] {
            let uid = uid_of(&mut s, path, 11);
            s.expunge(path, uid);
        }
        for path in [ALL, TRAVEL] {
            let uid = uid_of(&mut s, path, 11);
            s.set_flags(path, uid, &["\\Seen"]);
            let gmail = s.message(path, uid).gmail.as_mut().unwrap();
            gmail.labels = [TRAVEL.to_owned()].into();
        }
    }
    app.sync().await;
    assert_eq!(app.row("a reply").await.thread, old.thread);
    let new = app.row("three labels").await;
    assert_eq!((new.id, new.thread), (old.id, old.thread));
    assert_eq!(
        (new.folders, new.unread),
        (vec![TRAVEL.into(), ALL.into()], false)
    );
}

fn uid_of(s: &mut Server, path: &str, id: u64) -> u32 {
    let mut mails = s.mailbox(path).messages.iter();
    let found = mails.find(|m| m.gmail.as_ref().is_some_and(|g| g.id == id));
    found.unwrap().uid
}

/// The actions of the person after the move go to the email, by Gmail's id.
#[tokio::test(flavor = "multi_thread")]
async fn actions_after_the_move_change_the_right_email() {
    let (imap, app) = gmail_of(&[], mailbox).await;
    app.to_gmail().await;
    let archived = app.row("three labels").await;
    let deleted = app.row("starred").await;
    app.engine.archive(ThreadId(archived.thread)).await.unwrap();
    let id = ThreadId(deleted.thread);
    let messages = app.engine.read(move |s| s.thread(id)).await.unwrap();
    let folders_before = messages[0].0.folders.clone();
    app.engine.trash(id).await.unwrap();
    app.quiet().await;
    gmail::settle(&mut imap.lock());
    app.sync().await;
    let row = app.row("three labels").await;
    assert_eq!(
        (row.id, row.folders),
        (archived.id, vec![TRAVEL.into(), WORK.into(), ALL.into()])
    );
    let row = app.row("starred").await;
    assert_eq!(
        (row.id, row.folders),
        (deleted.id, vec![STARRED.into(), TRASH.into()])
    );
    assert_eq!(app.rows().await.len(), 8);

    // Undo.
    app.engine
        .restore(vec![(MessageId(deleted.id), folders_before)])
        .await
        .unwrap();
    app.quiet().await;
    gmail::settle(&mut imap.lock());
    app.sync().await;
    let row = app.row("starred").await;
    assert_eq!((row.id, row.folders), (deleted.id, deleted.folders));
}

/// The store had two emails with one Message-ID as one. Each gets its own row, and the first one
/// keeps the row.
#[tokio::test(flavor = "multi_thread")]
async fn two_emails_with_one_message_id_become_two() {
    let (imap, app) = gmail_of(&[], |s| {
        let raw = |text: &str| message("same@example.com", "same").replace("same body", text);
        gmail::add(s, 21, 21, &raw("the first"), &[], &[INBOX]);
        gmail::add(s, 22, 22, &raw("the second"), &[], &[WORK]);
    })
    .await;
    let before = app.rows().await;
    assert_eq!(before.len(), 1, "{before:?}");
    let from = imap.lock().log.len();
    app.to_gmail().await;
    let after = app.rows().await;
    assert_eq!(after.len(), 2, "{after:?}");
    let kept = after.iter().find(|r| r.id == before[0].id).unwrap();
    let other = after.iter().find(|r| r.id != before[0].id).unwrap();
    assert_eq!(kept.text, before[0].text);
    assert_ne!(kept.text, other.text);
    let mut remotes = [kept.remote.as_str(), &other.remote];
    remotes.sort_unstable();
    assert_eq!(remotes, ["gm:21", "gm:22"]);
    let first = if kept.remote == "gm:21" { kept } else { other };
    let second = if kept.remote == "gm:21" { other } else { kept };
    assert_eq!(first.folders, [INBOX, ALL]);
    assert_eq!(second.folders, [WORK, ALL]);
    // Only the header and the body of the second email.
    assert!(reads(&imap.lock(), from).len() <= 2);
}

/// Copies without a Message-ID were one row each. They become one, and nothing of them is lost.
#[tokio::test(flavor = "multi_thread")]
async fn an_email_without_a_message_id_becomes_one() {
    let (imap, app) = gmail_of(&[], |s| {
        let raw = mail(1).replace("Message-ID: <1@example.com>\n", "");
        gmail::add(s, 31, 31, &raw, &[], &[INBOX, WORK]);
        gmail::add(s, 32, 32, &mail(2), &[], &[INBOX]);
    })
    .await;
    let before = app.rows().await;
    assert_eq!(before.len(), 4, "{before:?}");
    let from = imap.lock().log.len();
    app.to_gmail().await;
    let after = app.rows().await;
    assert_eq!(after.len(), 2, "{after:?}");
    let row = app.row("Mail 1").await;
    assert_eq!(row.remote, "gm:31");
    assert_eq!(row.folders, [INBOX, WORK, ALL]);
    assert!(row.text.is_some() && row.unread);
    assert!(before.iter().any(|r| r.id == row.id));
    assert_eq!(reads(&imap.lock(), from), Vec::<String>::new());
}

/// The listing is cut (the network goes, the app stops) after any request, and goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_listing_cut_anywhere_goes_on() {
    let (imap, app) = gmail_of(&[], mailbox).await;
    let before = app.rows().await;
    let mut cuts = 0;
    for skip in 0.. {
        imap.lock()
            .fail_after("UID FETCH", skip, "NO [UNAVAILABLE] try again");
        let done = app.list().await.is_ok();
        let unused = !imap.lock().failures.is_empty();
        imap.lock().failures.clear();
        assert_eq!(app.rows().await, before, "the listing changes no email");
        if done && unused {
            break;
        }
        cuts += 1;
    }
    assert!(cuts > 0);
    app.to_gmail().await;
    let after = app.rows().await;
    assert_eq!(after.len(), before.len());
    assert!(after.iter().all(|r| r.remote.starts_with("gm:")));
}

/// Mail comes and goes while the ids are listed: the switch asks for the last ids itself.
#[tokio::test(flavor = "multi_thread")]
async fn mail_that_comes_during_the_listing_gets_its_id_too() {
    let (imap, app) = gmail_of(&[], mailbox).await;
    app.list().await.unwrap();
    {
        let mut s = imap.lock();
        gmail::add(&mut s, 41, 41, &mail(41), &[], &[INBOX, WORK]);
        for path in [INBOX, ALL, WORK, TRAVEL] {
            let uid = uid_of(&mut s, path, 11);
            s.expunge(path, uid);
        }
    }
    app.sync().await;
    assert_eq!(app.switch().await, Switched::Done);
    let row = app.row("Mail 41").await;
    assert_eq!(row.remote, "gm:41");
    app.start().await;
    app.quiet().await;
    let rows = app.rows().await;
    assert_eq!(rows.len(), 8, "one came and one went: {rows:?}");
    assert_eq!(app.row("Mail 41").await, row);
}

/// A label gets a new UIDVALIDITY while the ids are listed: its UIDs name other mail now. No
/// id of the old ones is used for the new ones.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_uidvalidity_during_the_listing_mixes_no_mail() {
    let (imap, app) = gmail_of(&[ALL], |s| {
        mailbox(s);
        gmail::add(s, 19, 19, &mail(19), &[], &[WORK]);
    })
    .await;
    let before = app.rows().await;
    {
        let mut s = imap.lock();
        let work = s.mailbox(WORK);
        work.uidvalidity += 1;
        work.messages.reverse();
        for (uid, m) in (1..).zip(&mut work.messages) {
            m.uid = uid;
        }
    }
    app.to_gmail().await;
    let after = app.rows().await;
    assert_eq!(after.len(), before.len(), "{after:?}");
    for (old, new) in before.iter().zip(&after) {
        assert_eq!((&old.subject, &old.folders), (&new.subject, &new.folders));
        assert_eq!((old.id, &old.text), (new.id, &new.text));
    }
    assert_eq!(app.row("three labels").await.remote, "gm:11");
    assert_eq!(app.row("Mail 19").await.remote, "gm:19");
}

/// Work from before the move reaches the right emails, and only then the ids change.
#[tokio::test(flavor = "multi_thread")]
async fn waiting_changes_go_first() {
    let (imap, app) = gmail_of(&[], mailbox).await;
    let before = app.rows().await;
    for command in ["UID MOVE", "UID COPY", "UID STORE"] {
        // Each try of the loop until the test lets them pass.
        for _ in 0..50 {
            imap.lock().fail_next(command, "NO [UNAVAILABLE] try again");
        }
    }
    let read = app.row("three labels").await;
    let moved = app.row("starred").await;
    let deleted = app.row("archived").await;
    let seen = FlagChanges {
        seen: Some(true),
        ..FlagChanges::default()
    };
    app.engine
        .set_flags(MessageId(read.id), seen)
        .await
        .unwrap();
    app.engine.archive(ThreadId(moved.thread)).await.unwrap();
    app.engine.trash(ThreadId(deleted.thread)).await.unwrap();
    app.list().await.unwrap();
    assert!(matches!(app.switch().await, Switched::Waits(_)));
    let record = app.record().await;
    assert!(!record.semantics.no_folder, "the Account is as before");
    imap.lock().failures.clear();

    // The loop runs as before: it sends the changes, and then the switch is free.
    let end = Instant::now() + WAIT;
    while app.switch().await != Switched::Done {
        assert!(Instant::now() < end, "the changes were not sent");
        app.engine.wake(app.id);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    gmail::settle(&mut imap.lock());
    app.start().await;
    app.quiet().await;
    app.sync().await;
    assert_eq!(app.rows().await.len(), before.len());
    let row = app.row("three labels").await;
    assert_eq!(
        (row.id, row.unread, row.folders),
        (read.id, false, read.folders)
    );
    let row = app.row("starred").await;
    assert_eq!(row.id, moved.id);
    assert!(!row.folders.contains(&INBOX.to_owned()), "{row:?}");
    let row = app.row("archived").await;
    assert_eq!((row.id, row.folders), (deleted.id, vec![TRASH.into()]));
    assert!(app.engine.failed_actions(app.id).await.unwrap().is_empty());
}

/// The person hides mailboxes from IMAP: no email goes because of it, also not in the full sync
/// that follows a lost cursor.
#[tokio::test(flavor = "multi_thread")]
async fn hidden_mailboxes_lose_no_mail() {
    for hidden in [&[ALL][..], &[TRASH], &[SPAM], &[ALL, SPAM, TRASH]] {
        let (_imap, app) = gmail_of(hidden, mailbox).await;
        let before = app.rows().await;
        app.to_gmail().await;
        assert_eq!(app.rows().await.len(), before.len(), "{hidden:?}");
        for (old, new) in before.iter().zip(&app.rows().await) {
            assert_eq!((old.id, &old.folders), (new.id, &new.folders), "{hidden:?}");
            assert!(new.remote.starts_with("gm:"));
        }
    }
}

/// A label that does not open: its mail stays under its old id, and gets the Gmail id when the
/// label opens again.
#[tokio::test(flavor = "multi_thread")]
async fn mail_that_gmail_does_not_name_stays() {
    let (imap, app) = gmail_of(&[ALL], mailbox).await;
    let before = app.rows().await;
    let old = app.row("archived with a label").await;
    imap.lock().refuse(WORK, "NO [NOPERM] not now");
    app.to_gmail().await;
    let row = app.row("archived with a label").await;
    assert_eq!((row.id, &row.remote), (old.id, &old.remote));
    assert_eq!(app.rows().await.len(), before.len());
    imap.lock().open_again(WORK);
    app.sync().await;
    app.sync().await;
    let row = app.row("archived with a label").await;
    assert_eq!((row.id, row.remote.as_str()), (old.id, "gm:13"));
    assert_eq!(row.folders, old.folders);
    assert_eq!(app.rows().await.len(), before.len());
}

/// Only recent mail is here. The older mail comes later, when the person scrolls to it.
#[tokio::test(flavor = "multi_thread")]
async fn older_mail_still_comes_after_the_move() {
    let tls = localhost();
    let imap = gmail::start(&tls, &[]).await;
    {
        let mut s = imap.lock();
        for n in 1..=8 {
            gmail::add(&mut s, n, n, &mail(n), &[], &[INBOX, WORK]);
        }
        for path in [INBOX, WORK, ALL] {
            for n in 1..=5 {
                let uid = uid_of(&mut s, path, n);
                s.message(path, uid).date = "11-Nov-2020 10:00:00 +0000".into();
            }
        }
    }
    let mut record = account(&imap, &tls);
    record.settings = serde_json::json!({ "sync_days": 30 });
    let app = synced(record).await;
    assert_eq!(app.rows().await.len(), 3);
    app.to_gmail().await;
    assert_eq!(app.rows().await.len(), 3);
    app.engine.select_folder(app.id, Some(INBOX.into()));
    let mut from = None;
    loop {
        let page = app.engine.folder_page(app.id, INBOX.into(), from);
        from = page.await.unwrap();
        if from.is_none() {
            break;
        }
    }
    app.quiet().await;
    let rows = app.rows().await;
    assert_eq!(rows.len(), 8);
    assert!(rows.iter().all(|r| r.folders == [INBOX, WORK, ALL]));
}

/// The first sync did not end yet. It goes on with the new ids: its end removes no email that
/// came before the move, and no email comes twice. All Mail is hidden, so the rest of the sync
/// does not name the emails from before again.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_sync_goes_on_after_the_move() {
    let tls = localhost();
    let imap = gmail::start(&tls, &[ALL]).await;
    for n in 1..=1500 {
        let labels = if n % 2 == 0 { [INBOX] } else { [WORK] };
        gmail::add(&mut imap.lock(), n, n, &mail(n), &[], &labels);
    }
    let app = added(account(&imap, &tls)).await;
    app.start().await;
    let end = Instant::now() + WAIT;
    while app.rows().await.len() < 200 {
        assert!(Instant::now() < end);
    }
    // A stop of the network in the middle of the sync.
    for _ in 0..500 {
        imap.lock().fail_next("EXAMINE", "NO [UNAVAILABLE] later");
    }
    let before = app.rows().await;
    assert!(before.len() < 1500, "the first sync is not done");
    tokio::time::sleep(Duration::from_millis(300)).await;
    imap.lock().failures.clear();
    while app.list().await.is_err() {}
    assert_eq!(app.switch().await, Switched::Done);
    let moved = app.rows().await;
    assert!(moved.len() < 1500, "the first sync is not done");
    app.start().await;
    app.calm(|row| row.remote).await;
    let after = app.rows().await;
    assert_eq!(after.len(), 1500);
    assert!(after.iter().all(|r| r.remote.starts_with("gm:")));
    for old in &moved {
        let new = after.iter().find(|r| r.id == old.id).unwrap();
        assert_eq!((&old.remote, old.thread), (&new.remote, new.thread));
        assert_eq!(old.folders, new.folders);
    }
}

/// The app stops after the listing, and between the switch and the first sync.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_at_any_point_goes_on() {
    let (imap, mut app) = gmail_of(&[], mailbox).await;
    let before = app.rows().await;
    app.list().await.unwrap();
    app.engine.shutdown().await;
    app.engine = open(app.files.path()).await;
    let from = imap.lock().log.len();
    app.list().await.unwrap();
    assert_eq!(imap.lock().log.len(), from, "the ids are saved");
    assert_eq!(app.switch().await, Switched::Done);
    app.engine.shutdown().await;
    app.engine = open(app.files.path()).await;
    app.start().await;
    app.quiet().await;
    let after = app.rows().await;
    assert_eq!(after.len(), before.len());
    assert!(after.iter().all(|r| r.remote.starts_with("gm:")));
    assert_eq!(reads(&imap.lock(), from), Vec::<String>::new());
}

/// Another server: it stays as it is, and gets the same requests as from a source that does not
/// look for Gmail.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_is_not_gmail_gets_no_request_more() {
    let mut logs = Vec::new();
    for looks in [true, false] {
        let tls = localhost();
        let imap = FakeImap::start(Mode::Tls, &tls, &["UIDPLUS"]).await;
        {
            let mut s = imap.lock();
            s.add_mailbox("INBOX", &[], 101);
            s.add_mailbox("Archive", &["\\Archive"], 102);
            for n in 0..5 {
                s.append("INBOX", &mail(n), "11-Nov-2026 10:00:00 +0000", &[]);
            }
        }
        let app = added(account(&imap, &tls)).await;
        if looks {
            app.start().await;
        } else {
            let settings = ImapSettings::from_account(&app.record().await).unwrap();
            let pin = CertPin::new(Some(Fingerprint::of(&tls.cert)));
            let mail = Arc::new(ImapSource::new(settings, password(PASSWORD)).with_pin(pin));
            let session = Session {
                mail,
                submit: Fake::new(Vec::new()),
                calendar: None,
            };
            app.engine.start(app.id, session, DEFAULT_POLL).unwrap();
        }
        app.quiet().await;
        assert_eq!(app.found.load(Ordering::Relaxed), 0);
        let rows = app.rows().await;
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().all(|r| r.remote.starts_with("INBOX/")));
        assert!(!app.record().await.semantics.no_folder);
        logs.push(imap.lock().log.len());
        assert!(matches!(app.list().await, Err(Error::Rejected(_))));
    }
    assert_eq!(logs[0], logs[1]);
}

/// The Gmail API, a Google sign-in and an account that has the ids already stay as they are.
#[test]
fn only_a_password_account_without_the_ids_moves() {
    let moved = Account {
        semantics: MailSemantics::gmail(),
        ..imap_account()
    };
    for stays in [gmail_account(), google_imap_account(), moved] {
        assert!(!can_use_gmail_ids(&stays), "{stays:?}");
    }
    assert!(can_use_gmail_ids(&imap_account()));
}

/// 1,000 emails with 2,500 copies.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_account_moves_with_few_requests() {
    let tls = localhost();
    let imap = gmail::start(&tls, &[]).await;
    {
        let mut s = imap.lock();
        for n in 1..=1000 {
            let labels: &[&str] = match n % 4 {
                0 => &[INBOX, WORK, TRAVEL],
                1 => &[INBOX, WORK],
                2 => &[INBOX],
                _ => &[],
            };
            gmail::add(&mut s, n, n, &mail(n), &[], labels);
        }
    }
    let app = added(account(&imap, &tls)).await;
    app.start().await;
    // The bodies come in the background, one after the other.
    app.calm(|row| row.remote).await;
    let before = app.rows().await;
    let from = imap.lock().log.len();
    let start = Instant::now();
    app.list().await.unwrap();
    let listed = start.elapsed();
    let log = imap.lock().log[from..].to_vec();
    let requests = log.iter().filter(|l| l.contains("X-GM-MSGID")).count();
    let start = Instant::now();
    assert_eq!(app.switch().await, Switched::Done);
    let switched = start.elapsed();
    app.start().await;
    app.calm(|row| row.remote).await;
    let after = app.rows().await;
    println!("1000 emails: {requests} requests in {listed:?}, the switch {switched:?}");
    assert_eq!((before.len(), after.len()), (1000, 1000));
    for (old, new) in before.iter().zip(&after) {
        assert_eq!((old.id, &old.folders), (new.id, &new.folders));
    }
    assert!(requests < 20, "{requests} requests");
    let s = imap.lock();
    assert!(!reads(&s, from).iter().any(|l| l.contains("HEADER")));
}
