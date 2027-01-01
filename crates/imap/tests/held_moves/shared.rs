//! A delete on a server with shared folders. Only the person's own copies go to Trash, so the
//! email shows in the shared folder again after the next sync, without a full sync. An Undo puts
//! back the own copy only.
//!
//! A shared folder that the person cannot read any more keeps its stored mail, and the other
//! folders sync.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::{action_failed, imap_account};
use hyperbox_conformance::imap::{FakeImap, PASSWORD, Server};
use hyperbox_conformance::servers::{
    Mode, closed_port, message, password, settings, source, submission,
};
use hyperbox_conformance::tls::localhost;
use hyperbox_core::contract::model::{AccountId, FlagChanges, FolderId, MessageMeta};
use hyperbox_core::contract::session::Session;
use hyperbox_sync::{AccountState, DEFAULT_POLL, Engine, Event};
use tempfile::TempDir;
use tokio::sync::{broadcast, oneshot};

use super::{drain, open, stored};

const TEAM: &str = "Shared/Team";

/// The server has not done the delete yet when it gets this command.
const DELETE: &str = "UID MOVE";
/// The delete is done, and the sync after it runs.
const SYNC: &str = "STATUS Trash";
/// What the engine asks for the one email when no page of a sync tells where it is. A move asks
/// for the same items in another order.
const QUESTION: &str = "UID FETCH 1 (UID FLAGS BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])";
/// The folder is in the list, and the person has no right to read it.
const NO_RIGHT: &str = "NO [NOPERM] permission denied";

/// The copy that Hyperbox saw first names the Message.
#[derive(Clone, Copy, Debug)]
enum First {
    Own,
    Shared,
}

/// The server, and the files of the app.
struct World {
    imap: FakeImap,
    session: Session,
    dir: TempDir,
}

impl World {
    /// A sync `window` in days leaves the messages out, because they are older.
    async fn new(window: Option<u32>) -> Self {
        let tls = localhost();
        let imap = FakeImap::start(Mode::Tls, &tls, &["UIDPLUS", "MOVE", "NAMESPACE"]).await;
        {
            let mut s = imap.lock();
            s.namespace = r#"(("" "/")) NIL (("Shared/" "/"))"#.into();
            s.add_mailbox("INBOX", &[], 101);
            s.add_mailbox("Trash", &["\\Trash"], 104);
            s.add_mailbox(TEAM, &[], 106);
        }
        let servers = settings((imap.address, Mode::Tls), (closed_port(), Mode::Tls));
        let mut mail = source(servers.clone(), password(PASSWORD), &tls);
        if let Some(days) = window {
            mail = mail.with_window(days);
        }
        let session = Session {
            mail: Arc::new(mail),
            submit: Arc::new(submission(&servers, password(PASSWORD), &tls)),
            calendar: None,
        };
        Self {
            imap,
            session,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    /// The app after its first sync of the one email in `paths`. The first of them names it.
    async fn with_email(paths: &[&str]) -> (Self, App) {
        let world = Self::new(None).await;
        put(&mut world.imap.lock(), paths[0]);
        let app = world.start(None).await;
        app.shows(&paths[..1]).await;
        for path in &paths[1..] {
            world.imap.lock().copy(paths[0], 1, path);
        }
        app.engine.wake(app.id);
        app.shows(paths).await;
        (world, app)
    }

    /// The app after its first sync of an email in the Inbox and in the folder of the team.
    async fn with_shared_email(first: First) -> (Self, App) {
        match first {
            First::Own => Self::with_email(&["INBOX", TEAM]).await,
            First::Shared => Self::with_email(&[TEAM, "INBOX"]).await,
        }
    }

    /// Opens the app: with the account `known`, or with a new one.
    async fn start(&self, known: Option<AccountId>) -> App {
        let engine = open(&self.dir).await;
        let id = match known {
            Some(id) => id,
            None => engine.add_account(imap_account()).await.unwrap(),
        };
        let events = engine.events();
        engine
            .start(id, self.session.clone(), DEFAULT_POLL)
            .unwrap();
        App { engine, id, events }
    }

    /// How many copies are in the Inbox, in Trash and in the folder of the team.
    fn copies(&self) -> [usize; 3] {
        let mut s = self.imap.lock();
        ["INBOX", "Trash", TEAM].map(|path| s.uids(path).len())
    }

    async fn has_copies(&self, copies: [usize; 3]) {
        wait(&format!("{copies:?} copies"), || async {
            self.copies() == copies
        })
        .await;
    }

    /// Deletes the email of `app`, and returns when the server has `command`. The server waits
    /// with it until the sender goes.
    async fn delete_until(&self, app: &App, command: &str) -> oneshot::Sender<()> {
        let (release, paused) = oneshot::channel();
        self.imap.lock().pause = Some((command.into(), paused));
        app.delete().await;
        wait(command, || async { self.imap.lock().pause.is_none() }).await;
        release
    }
}

/// The running app with one email.
struct App {
    engine: Engine,
    id: AccountId,
    events: broadcast::Receiver<Event>,
}

impl App {
    async fn email(&self) -> MessageMeta {
        let [email] = stored(&self.engine, self.id).await.try_into().unwrap();
        email
    }

    /// Waits until the one email of the store is in `paths`. It does not wake the account: the
    /// engine itself syncs after a delete.
    async fn shows(&self, paths: &[&str]) {
        wait(&format!("the email shows in {paths:?}"), || async {
            let mut expected: Vec<FolderId> = Vec::new();
            for path in paths {
                expected.extend(self.folder(path).await);
            }
            expected.sort();
            let mut rows = stored(&self.engine, self.id).await;
            rows.iter_mut().for_each(|m| m.folders.sort());
            expected.len() == paths.len() && rows.len() == 1 && rows[0].folders == expected
        })
        .await;
    }

    /// Waits for the end of the sync that runs.
    async fn synced(&self) {
        wait("the end of the sync", || async {
            self.engine.sync_phase(self.id).is_none()
        })
        .await;
    }

    /// `None` before the first sync.
    async fn folder(&self, path: &str) -> Option<FolderId> {
        let known = self.engine.read({
            let id = self.id;
            move |s| s.folders(id)
        });
        let known = known.await.unwrap();
        known.iter().find(|f| f.remote_id == path).map(|f| f.id)
    }

    /// The person opens a folder: its newest page comes from the server.
    async fn open_folder(&self, path: &str) {
        self.engine.select_folder(self.id, Some(path.into()));
        let page = self.engine.folder_page(self.id, path.into(), None);
        page.await.unwrap();
    }

    /// The subjects of the emails that the store has in the folder.
    async fn subjects(&self, path: &str) -> Vec<String> {
        let folder = self.folder(path).await;
        let emails = stored(&self.engine, self.id).await.into_iter();
        let mut subjects: Vec<String> = emails
            .filter(|m| m.folders.iter().any(|f| Some(*f) == folder))
            .map(|m| m.subject)
            .collect();
        subjects.sort();
        subjects
    }

    /// Waits until the Inbox and the folder of the team have these emails, and looks again at
    /// the end of the sync.
    async fn lists(&self, inbox: &[&str], team: &[&str]) {
        let now = || async { [self.subjects("INBOX").await, self.subjects(TEAM).await] };
        let what = format!("{inbox:?} in the Inbox and {team:?} in {TEAM}");
        wait(&what, || async { now().await == [inbox, team] }).await;
        self.synced().await;
        assert_eq!(now().await, [inbox, team]);
    }

    async fn delete(&self) {
        let (id, remote_id) = (self.id, self.email().await.remote_id);
        let threads = self
            .engine
            .read(move |s| s.threads_for_remote(id, &[remote_id]));
        self.engine.trash(threads.await.unwrap()[0]).await.unwrap();
    }

    /// The Undo of the delete of `email`, as it was in the store before the delete.
    async fn undo(&self, email: MessageMeta) {
        self.engine
            .restore(vec![(email.id, email.folders)])
            .await
            .unwrap();
    }

    /// No full sync ran, the account stayed online, and no change of the person was lost.
    fn nothing_special(&mut self) {
        let events = drain(&mut self.events);
        assert!(!action_failed(&events), "{events:?}");
        let problem = |e: &Event| match e {
            Event::SyncProgress { .. } => true,
            Event::Account { state, .. } => {
                !matches!(state, AccountState::Syncing | AccountState::Idle)
            }
            _ => false,
        };
        assert!(!events.iter().any(problem), "{events:?}");
    }
}

fn put(s: &mut Server, path: &str) {
    put_new(s, path, "Plans");
}

fn put_new(s: &mut Server, path: &str, subject: &str) {
    let id = format!("{}@example.com", subject.to_lowercase());
    s.append(
        path,
        &message(&id, subject),
        "01-Nov-2026 10:00:00 +0000",
        &[],
    );
}

async fn wait<F: Future<Output = bool>>(what: &str, mut done: impl FnMut() -> F) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !done().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out: {what}"));
}

/// The email shows in the folder of the team again, also after a restart. It is still the same
/// Message of the store. The sync after the delete finds it without a question of its own.
#[tokio::test]
async fn a_deleted_email_shows_in_the_shared_folder_again() {
    for first in [First::Own, First::Shared] {
        let (world, mut app) = World::with_shared_email(first).await;
        let email = app.email().await;
        drain(&mut app.events);

        app.delete().await;
        assert_eq!(app.email().await.folders.len(), 1, "{first:?}");
        app.shows(&["Trash", TEAM]).await;
        app.synced().await;
        assert!(world.imap.lock().logged(QUESTION).is_empty(), "{first:?}");
        assert_eq!(world.copies(), [0, 1, 1], "{first:?}");
        assert_eq!(app.email().await.id, email.id, "{first:?}");
        app.nothing_special();
        app.engine.shutdown().await;

        let mut app = world.start(Some(app.id)).await;
        app.shows(&["Trash", TEAM]).await;
        assert_eq!(world.copies(), [0, 1, 1], "{first:?}");
        app.nothing_special();
        app.engine.shutdown().await;
    }
}

/// The app quits while the delete is on its way, and after it. In the first case the server does
/// the delete, but nothing in the app says so, and after the restart it is sent again.
#[tokio::test]
async fn a_delete_that_was_cut_off_leaves_the_shared_copy() {
    for first in [First::Own, First::Shared] {
        for cut in [DELETE, SYNC] {
            let (world, app) = World::with_shared_email(first).await;
            let email = app.email().await;
            let release = world.delete_until(&app, cut).await;
            app.engine.shutdown().await;
            drop(release);
            world.has_copies([0, 1, 1]).await;

            let mut app = world.start(Some(app.id)).await;
            app.shows(&["Trash", TEAM]).await;
            assert_eq!(world.copies(), [0, 1, 1], "{first:?} {cut}");
            assert_eq!(app.email().await.id, email.id, "{first:?} {cut}");
            app.nothing_special();
            app.engine.shutdown().await;
        }
    }
}

/// The sync sees the email in Trash and in the folder of the team while the delete still waits, so
/// it does not report the folder again when the delete is done.
#[tokio::test]
async fn a_sync_before_the_end_of_the_delete_does_not_hide_the_shared_copy() {
    let (world, app) = World::with_shared_email(First::Shared).await;
    app.engine.shutdown().await;

    // Offline, the person deletes the email here and with another app.
    let engine = open(&world.dir).await;
    let offline = App {
        events: engine.events(),
        engine,
        id: app.id,
    };
    offline.delete().await;
    offline.engine.shutdown().await;
    {
        let mut s = world.imap.lock();
        s.copy("INBOX", 1, "Trash");
        s.expunge("INBOX", 1);
        s.log.clear();
        s.fail_next("SELECT", "NO [UNAVAILABLE] busy");
    }

    let mut app = world.start(Some(app.id)).await;
    app.shows(&["Trash", TEAM]).await;
    assert_eq!(world.copies(), [0, 1, 1]);
    app.nothing_special();
    let log = world.imap.lock().log.clone();
    // Only the delete opens a mailbox to change it.
    let tries = |line: &&String| line.starts_with("SELECT ");
    let between = log.split(|line| tries(&line)).nth(1).unwrap();
    assert!(
        between.iter().any(|line| line.starts_with("EXAMINE Trash")),
        "the sync read Trash between the two tries: {log:#?}"
    );
    app.engine.shutdown().await;
}

/// The person deletes a Thread, and one email of it is in Trash already. The server has nothing to
/// do for that one, so no sync reports it.
#[tokio::test]
async fn a_second_delete_keeps_the_email_in_the_shared_folder() {
    for paths in [["Trash", TEAM], [TEAM, "Trash"]] {
        let (world, mut app) = World::with_email(&paths).await;
        drain(&mut app.events);
        app.delete().await;
        assert_eq!(app.email().await.folders.len(), 1, "{paths:?}");
        app.shows(&["Trash", TEAM]).await;
        assert_eq!(world.copies(), [0, 1, 1], "{paths:?}");
        app.nothing_special();
        app.engine.shutdown().await;
    }
}

/// The server is too busy to say where the copy that stayed is. The account stays online, and the
/// next sync asks again.
#[tokio::test]
async fn a_busy_server_does_not_take_the_account_offline() {
    let (world, mut app) = World::with_email(&["Trash", TEAM]).await;
    drain(&mut app.events);
    {
        let mut s = world.imap.lock();
        s.log.clear();
        s.fail_next(QUESTION, "NO [UNAVAILABLE] busy");
    }
    app.delete().await;
    wait("the question to the busy server", || async {
        !world.imap.lock().logged(QUESTION).is_empty()
    })
    .await;
    app.synced().await;
    app.engine.wake(app.id);
    app.shows(&["Trash", TEAM]).await;
    app.nothing_special();
    app.engine.shutdown().await;
}

/// The person presses Undo while the delete is on its way, while the sync after it runs, and
/// after both.
#[tokio::test]
async fn an_undo_puts_only_the_own_copy_back() {
    for first in [First::Own, First::Shared] {
        for during in [Some(DELETE), Some(SYNC), None] {
            let (world, mut app) = World::with_shared_email(first).await;
            let email = app.email().await;
            drain(&mut app.events);
            if let Some(command) = during {
                let _release = world.delete_until(&app, command).await;
                app.undo(email).await;
            } else {
                app.delete().await;
                app.shows(&["Trash", TEAM]).await;
                app.undo(email).await;
            }
            world.has_copies([1, 0, 1]).await;
            app.shows(&["INBOX", TEAM]).await;
            app.nothing_special();
            app.engine.shutdown().await;
        }
    }
}

/// An email that is only in the folder of the team goes to Trash, and the Undo puts it back there.
#[tokio::test]
async fn an_email_that_is_only_in_the_shared_folder_goes_and_comes_back() {
    let (world, mut app) = World::with_email(&[TEAM]).await;
    let email = app.email().await;
    drain(&mut app.events);
    app.delete().await;
    world.has_copies([0, 1, 0]).await;
    app.shows(&["Trash"]).await;
    app.undo(email).await;
    world.has_copies([0, 0, 1]).await;
    app.shows(&[TEAM]).await;
    app.nothing_special();
    app.engine.shutdown().await;
}

/// The email is older than the sync window: only the open folders loaded it.
#[tokio::test]
async fn an_old_email_shows_in_the_shared_folder_again() {
    for folders in [["INBOX", TEAM], [TEAM, "INBOX"]] {
        let world = World::new(Some(14)).await;
        put(&mut world.imap.lock(), "INBOX");
        world.imap.lock().copy("INBOX", 1, TEAM);
        let mut app = world.start(None).await;
        wait("the first folders", || async {
            app.folder(TEAM).await.is_some()
        })
        .await;
        app.synced().await;
        assert!(stored(&app.engine, app.id).await.is_empty());
        for path in folders {
            app.open_folder(path).await;
        }
        app.shows(&folders).await;
        let email = app.email().await;
        drain(&mut app.events);

        app.delete().await;
        app.shows(&["Trash", TEAM]).await;
        assert_eq!(world.copies(), [0, 1, 1], "{folders:?}");
        assert_eq!(app.email().await.id, email.id, "{folders:?}");
        app.nothing_special();
        app.engine.shutdown().await;
    }
}

/// A star that the person sets while the delete or the sync after it runs reaches the copy that
/// stayed.
#[tokio::test]
async fn a_star_after_the_delete_reaches_the_shared_copy() {
    for first in [First::Own, First::Shared] {
        for during in [DELETE, SYNC] {
            let (world, mut app) = World::with_shared_email(first).await;
            let email = app.email().await;
            drain(&mut app.events);
            let release = world.delete_until(&app, during).await;
            let star = FlagChanges {
                starred: Some(true),
                ..FlagChanges::default()
            };
            app.engine.set_flags(email.id, star).await.unwrap();
            drop(release);
            wait("the star reaches the shared copy", || async {
                let flags = world.imap.lock().flags_of(TEAM, 1);
                flags.contains(&"\\Flagged".to_owned())
            })
            .await;
            app.shows(&["Trash", TEAM]).await;
            assert!(app.email().await.flags.starred, "{first:?} {during}");
            app.nothing_special();
            app.engine.shutdown().await;
        }
    }
}

/// The Inbox gets its new mail while the folder of the team does not open, and the email stays in
/// both folders: after a sync, on the page of the Inbox and after a restart. When the folder opens
/// again, it gets what it missed.
#[tokio::test]
async fn a_shared_folder_that_does_not_open_keeps_its_email() {
    for first in [First::Own, First::Shared] {
        let (world, mut app) = World::with_shared_email(first).await;
        drain(&mut app.events);
        {
            let mut s = world.imap.lock();
            s.refuse(TEAM, NO_RIGHT);
            put_new(&mut s, "INBOX", "Second");
        }
        app.engine.wake(app.id);
        app.lists(&["Plans", "Second"], &["Plans"]).await;
        app.open_folder("INBOX").await;
        app.lists(&["Plans", "Second"], &["Plans"]).await;
        app.nothing_special();
        app.engine.shutdown().await;

        {
            let mut s = world.imap.lock();
            put_new(&mut s, "INBOX", "Third");
            put_new(&mut s, TEAM, "Missed");
        }
        let mut app = world.start(Some(app.id)).await;
        app.open_folder("INBOX").await;
        let inbox = ["Plans", "Second", "Third"];
        app.lists(&inbox, &["Plans"]).await;

        world.imap.lock().open_again(TEAM);
        app.engine.wake(app.id);
        app.lists(&inbox, &["Missed", "Plans"]).await;
        app.nothing_special();
        app.engine.shutdown().await;
    }
}

/// After a full sync the source knows nothing about a folder that did not open. The email stays
/// there too, also on the page of the Inbox after a restart.
#[tokio::test]
async fn a_full_sync_keeps_the_email_of_a_shared_folder_that_does_not_open() {
    let (world, mut app) = World::with_shared_email(First::Own).await;
    drain(&mut app.events);
    {
        let mut s = world.imap.lock();
        s.refuse(TEAM, NO_RIGHT);
        put_new(&mut s, "INBOX", "Second");
        // The cursor of the app is too old now.
        s.mailbox("Trash").uidvalidity = 107;
    }
    app.engine.wake(app.id);
    app.lists(&["Plans", "Second"], &["Plans"]).await;
    let full_sync = |e: &Event| matches!(e, Event::SyncProgress { .. });
    assert!(drain(&mut app.events).iter().any(full_sync));
    app.engine.shutdown().await;

    let mut app = world.start(Some(app.id)).await;
    app.open_folder("INBOX").await;
    app.lists(&["Plans", "Second"], &["Plans"]).await;

    {
        let mut s = world.imap.lock();
        s.open_again(TEAM);
        put_new(&mut s, TEAM, "Missed");
    }
    app.engine.wake(app.id);
    app.lists(&["Plans", "Second"], &["Missed", "Plans"]).await;
    app.nothing_special();
    app.engine.shutdown().await;
}

/// Another app moves or copies the email while the folder of the team does not open. It stays one
/// Message in all the folders that have it, also after a restart and when the folder opens.
#[tokio::test]
async fn an_email_that_another_app_moves_is_once_in_a_shared_folder_that_does_not_open() {
    for first in [First::Own, First::Shared] {
        for moved in [true, false] {
            let (world, mut app) = World::with_shared_email(first).await;
            drain(&mut app.events);
            {
                let mut s = world.imap.lock();
                s.refuse(TEAM, NO_RIGHT);
                s.copy("INBOX", 1, "Trash");
                if moved {
                    s.expunge("INBOX", 1);
                }
            }
            let inbox: &[&str] = if moved { &[] } else { &["Plans"] };
            app.engine.wake(app.id);
            wait("the email shows in Trash", || async {
                app.subjects("Trash").await == ["Plans"]
            })
            .await;
            app.lists(inbox, &["Plans"]).await;
            assert_eq!(stored(&app.engine, app.id).await.len(), 1, "{first:?}");
            app.nothing_special();
            app.engine.shutdown().await;

            {
                let mut s = world.imap.lock();
                s.open_again(TEAM);
                put_new(&mut s, TEAM, "Missed");
            }
            let mut app = world.start(Some(app.id)).await;
            app.lists(inbox, &["Missed", "Plans"]).await;
            assert_eq!(app.subjects("Trash").await, ["Plans"], "{first:?}");
            assert_eq!(stored(&app.engine, app.id).await.len(), 2, "{first:?}");
            app.nothing_special();
            app.engine.shutdown().await;
        }
    }
}

/// The person deletes the email while the folder of the team does not open. The next sync shows it
/// in that folder again. It is still one Message, also when the folder opens.
#[tokio::test]
async fn a_deleted_email_shows_again_in_a_shared_folder_that_does_not_open() {
    let (world, mut app) = World::with_shared_email(First::Own).await;
    let email = app.email().await;
    drain(&mut app.events);
    world.imap.lock().refuse(TEAM, NO_RIGHT);
    app.delete().await;
    app.engine.wake(app.id);
    app.shows(&["Trash", TEAM]).await;
    assert_eq!(world.copies(), [0, 1, 1]);
    assert_eq!(app.email().await.id, email.id);

    {
        let mut s = world.imap.lock();
        s.open_again(TEAM);
        put_new(&mut s, TEAM, "Missed");
    }
    app.engine.wake(app.id);
    app.lists(&[], &["Missed", "Plans"]).await;
    assert_eq!(app.subjects("Trash").await, ["Plans"]);
    assert_eq!(stored(&app.engine, app.id).await.len(), 2);
    app.nothing_special();
    app.engine.shutdown().await;
}
