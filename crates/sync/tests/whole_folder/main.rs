//! One change of every email of a folder, also of the ones that are not on this computer.

mod deletes;
mod lists;
mod model;
mod progress;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::lanes::{Lane, Watched};
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{Account, AccountId, Flags, FolderId, FolderRole, ProfileId};
use hyperbox_core::contract::query::{Query, Term};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{
    Change as Page, Changes, RemoteMessage, RemoteSummary, SyncCursor,
};
use hyperbox_sync::{
    DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event, FolderChange, FolderChanged, LargeChange,
};
use tempfile::TempDir;

/// The Folders of an email, and if it is read and starred.
type State = (BTreeSet<String>, bool, bool);
/// By the number of the email: its id can change.
type Mail = BTreeMap<u32, State>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// A new id for each move, which the server gives.
    Imap,
    Gmail,
    /// Each Message is in one Folder and keeps its id.
    Outlook,
    /// A Message can be in many Folders.
    Fastmail,
    /// `Labels/…` are the labels of an email beside its one Folder.
    Proton,
}

const KINDS: [Kind; 3] = [Kind::Imap, Kind::Gmail, Kind::Fastmail];

impl Kind {
    fn travel(self) -> &'static str {
        match self {
            Self::Gmail => "Label_1",
            _ => "Travel",
        }
    }

    fn trash(self) -> &'static str {
        match self {
            Self::Gmail => "TRASH",
            _ => "Trash",
        }
    }
}

/// A server and the app on it, which can stop at any moment.
struct World {
    engine: Engine,
    account: AccountId,
    fake: Arc<Fake>,
    /// What the app asked, in each lane.
    asked: Arc<Watched>,
    /// The store and the queue file.
    dir: TempDir,
}

fn number(message_id: &str) -> u32 {
    let digits = message_id.trim_start_matches("msg-");
    digits.split('@').next().unwrap().parse().unwrap()
}

fn number_of(raw: &[u8]) -> u32 {
    let text = String::from_utf8_lossy(raw);
    let (_, rest) = text.split_once("Message-ID: <").expect("a Message-ID");
    number(rest)
}

/// As the person sees it: Gmail does not show the labels of an email in the trash.
fn seen_as((folders, seen, starred): State) -> State {
    match folders.contains("TRASH") {
        true => (BTreeSet::from(["TRASH".to_string()]), seen, starred),
        false => (folders, seen, starred),
    }
}

fn state(folders: &[&str], flags: Flags) -> State {
    let folders = folders.iter().map(|f| f.to_string()).collect();
    (folders, flags.seen, flags.starred)
}

const UNREAD: Flags = Flags {
    seen: false,
    starred: false,
    answered: false,
    draft: false,
};
const READ: Flags = Flags {
    seen: true,
    ..UNREAD
};

const STARRED: Flags = Flags {
    starred: true,
    ..UNREAD
};

fn mail(n: u32, folders: &[&str], flags: Flags) -> Page {
    new(n, folders, flags, None)
}

fn page_of(changes: Vec<Page>) -> Changes {
    Changes {
        changes,
        cursor: SyncCursor("page".into()),
        more: false,
        unopened: Vec::new(),
    }
}

/// `Page::New` of an email as the server has it now.
fn now_on(fake: &Fake, n: u32) -> Page {
    let script = fake.script();
    let mut all = script.server.iter();
    let (id, m) = all.find(|(_, m)| number_of(&m.raw) == n).unwrap();
    Page::New(RemoteMessage {
        remote_id: id.clone(),
        provider_thread: None,
        folders: m.folders.clone(),
        flags: m.flags,
        received: None,
        raw: m.raw.clone(),
    })
}

fn open_store(dir: &TempDir) -> impl Future<Output = hyperbox_core::contract::Result<Engine>> {
    let queue = dir.path().join("queue.sqlite3");
    Engine::open(file_store(dir), queue, DEFAULT_UNDO_WINDOW)
}

impl World {
    /// `here` came with the first sync; `others` are on the server only.
    async fn new(kind: Kind, here: Vec<Page>, others: Vec<Page>) -> Self {
        let (account, mut folders) = match kind {
            Kind::Imap => (imap_account(), imap_folders()),
            Kind::Gmail => (gmail_account(), gmail_folders()),
            Kind::Outlook => (outlook_account(), imap_folders()),
            Kind::Fastmail => (fastmail_account(), imap_folders()),
            Kind::Proton => {
                let profile = ProfileId::Proton;
                let account = Account {
                    profile,
                    ..imap_account()
                };
                (account, imap_folders())
            }
        };
        if kind == Kind::Gmail {
            folders.push(folder("STARRED", "Starred", Some(FolderRole::Starred)));
        }
        if kind == Kind::Proton {
            folders.push(folder("Labels/Blue", "Labels/Blue", None));
        }
        let fake = Fake::new(folders);
        {
            let mut s = fake.script();
            s.groups = true;
            s.labels = kind == Kind::Gmail;
            s.trash_keeps_labels = s.labels;
            if matches!(kind, Kind::Imap | Kind::Proton) {
                s.ids = Ids::Copyuid;
                s.imap = true;
            }
        }
        fake.page(here, "c1", false);
        fake.seed(&others);
        let dir = tempfile::tempdir().unwrap();
        let engine = open_store(&dir).await.unwrap();
        let account = engine.add_account(account).await.unwrap();
        let world = Self {
            engine,
            account,
            asked: Watched::new(fake.clone()),
            fake,
            dir,
        };
        world.start();
        run_for(1).await;
        world
    }

    fn start(&self) {
        let session = Session {
            mail: self.asked.clone(),
            ..Session::single(self.fake.clone())
        };
        self.engine
            .start(self.account, session, DEFAULT_POLL)
            .unwrap();
    }

    /// The process ends now: what is in the files at this moment is all that is left.
    async fn kill(&mut self) {
        let dir = tempfile::tempdir().unwrap();
        // No write is in progress in a copy. The queue first: the store then has at most the write
        // that comes after the last one of the queue, as in a real stop.
        let locks = ["queue.sqlite3", "mail.sqlite3"].map(|name| {
            let file = rusqlite::Connection::open(self.dir.path().join(name)).unwrap();
            file.busy_timeout(Duration::from_secs(10)).unwrap();
            file.execute_batch("BEGIN IMMEDIATE").unwrap();
            file
        });
        for file in std::fs::read_dir(self.dir.path()).unwrap() {
            let file = file.unwrap();
            // SQLite makes the shared memory again from the log.
            if !file.file_name().to_string_lossy().ends_with("-shm") {
                std::fs::copy(file.path(), dir.path().join(file.file_name())).unwrap();
            }
        }
        drop(locks);
        self.engine.shutdown().await;
        self.engine = open_store(&dir).await.unwrap();
        self.dir = dir;
        self.start();
    }

    async fn restart(&mut self) {
        self.engine.shutdown().await;
        self.engine = open_store(&self.dir).await.unwrap();
        self.start();
    }

    async fn folder(&self, remote_id: &str) -> FolderId {
        let (account, name) = (self.account, remote_id.to_owned());
        let folders = self.engine.read(move |s| s.folders(account)).await.unwrap();
        folders.iter().find(|f| f.remote_id == name).unwrap().id
    }

    async fn try_change(
        &self,
        folder: &str,
        change: FolderChange,
    ) -> hyperbox_core::contract::Result<FolderChanged> {
        let folder = self.folder(folder).await;
        let engine = &self.engine;
        engine
            .change_folder(self.account, folder, false, change)
            .await
    }

    async fn change(&self, folder: &str, change: FolderChange) -> FolderChanged {
        self.try_change(folder, change).await.unwrap()
    }

    async fn undo(&self, changed: FolderChanged) -> usize {
        let id = changed.undo.expect("an Undo");
        self.engine.undo_folder_change(id).await.unwrap()
    }

    fn server(&self) -> Mail {
        let mut mail = Mail::new();
        for m in self.fake.script().server.values() {
            let folders = m.folders.iter().cloned().collect();
            let state = seen_as((folders, m.flags.seen, m.flags.starred));
            let n = number_of(&m.raw);
            assert!(mail.insert(n, state).is_none(), "email {n} two times");
        }
        mail
    }

    async fn stored(&self) -> Mail {
        let account = self.account;
        let read = move |s: &dyn hyperbox_core::contract::store::Store| {
            let names: BTreeMap<FolderId, String> = (s.folders(account)?.into_iter())
                .map(|f| (f.id, f.remote_id))
                .collect();
            let mut mail = Mail::new();
            let ids = s.remote_ids(account)?;
            for thread in s.threads_for_remote(account, &ids)? {
                for (m, _) in s.thread(thread)? {
                    let n = number(&m.message_id.unwrap());
                    let folders = m.folders.iter().map(|f| names[f].clone()).collect();
                    let state = seen_as((folders, m.flags.seen, m.flags.starred));
                    assert!(mail.insert(n, state).is_none(), "email {n} two times");
                }
            }
            Ok(mail)
        };
        self.engine.read(read).await.unwrap()
    }

    fn rows(&self, table: &str) -> i64 {
        let queue = rusqlite::Connection::open(self.dir.path().join("queue.sqlite3")).unwrap();
        let count = format!("SELECT count(*) FROM {table}");
        queue.query_row(&count, [], |r| r.get(0)).unwrap()
    }

    /// The emails (`m<n>`) with a change that is not done.
    fn waiting(&self) -> BTreeSet<u32> {
        let queue = rusqlite::Connection::open(self.dir.path().join("queue.sqlite3")).unwrap();
        let mut rows = queue.prepare("SELECT remote_id FROM actions").unwrap();
        let ids = rows.query_map([], |r| r.get::<_, String>(0)).unwrap();
        ids.map(|id| id.unwrap()[1..].parse().unwrap()).collect()
    }

    /// Until every change is on the server.
    async fn settle(&self) {
        for _ in 0..600 {
            run_for(1).await;
            if self.rows("actions") == 0 {
                return;
            }
        }
        panic!("{} changes still wait", self.rows("actions"));
    }

    /// Until the server has so many emails outside the Inbox: its answer is still on the way.
    async fn until_moved(&self, wanted: std::ops::Range<usize>) {
        for _ in 0..6000 {
            let moved = |m: &&Remote| !m.folders.iter().any(|f| f == "INBOX");
            let moved = self.fake.script().server.values().filter(moved).count();
            if wanted.contains(&moved) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the server never had {wanted:?} moved emails");
    }

    /// These emails of the server come in a page.
    async fn sync(&self, wanted: fn(&Remote) -> bool) {
        self.fake.script().sync_now = Some(wanted);
        self.engine.wake(self.account);
        while self.fake.script().sync_now.is_some() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    /// Every email of the server comes in a page.
    async fn sync_all(&self) {
        self.sync(|_| true).await;
    }

    /// The server, and this computer after a full sync.
    async fn assert_all(&self, want: &Mail, what: &str) {
        assert_same(&self.server(), want, &format!("{what}: the server"));
        self.sync_all().await;
        assert_same(&self.stored().await, want, &format!("{what}: here"));
    }
}

fn assert_same(got: &Mail, want: &Mail, what: &str) {
    let numbers: BTreeSet<&u32> = got.keys().chain(want.keys()).collect();
    let wrong: Vec<_> = numbers
        .into_iter()
        .filter(|n| got.get(n) != want.get(n))
        .map(|n| format!("{n}: {:?}, not {:?}", got.get(n), want.get(n)))
        .collect();
    let few = &wrong[..wrong.len().min(8)];
    assert!(wrong.is_empty(), "{what}: {} wrong: {few:#?}", wrong.len());
}

fn all(numbers: std::ops::RangeInclusive<u32>, folders: &[&str], flags: Flags) -> Mail {
    numbers.map(|n| (n, state(folders, flags))).collect()
}

fn pages(numbers: std::ops::RangeInclusive<u32>, folders: &[&str]) -> Vec<Page> {
    numbers.map(|n| mail(n, folders, UNREAD)).collect()
}

/// 100 emails of the Inbox here, and the others on the server only.
async fn large(kind: Kind, emails: u32) -> World {
    World::new(
        kind,
        pages(1..=100, &["INBOX"]),
        pages(101..=emails, &["INBOX"]),
    )
    .await
}

#[tokio::test(start_paused = true)]
async fn one_change_reaches_every_email_of_the_folder() {
    for kind in KINDS {
        for trash in [false, true] {
            let world = large(kind, 5000).await;
            let calls = world.fake.script().calls.len();
            let (change, want) = match trash {
                false => (FolderChange::Read, all(1..=5000, &["INBOX"], READ)),
                true => (FolderChange::Trash, all(1..=5000, &[kind.trash()], UNREAD)),
            };
            let changed = world.change("INBOX", change).await;
            assert_eq!((changed.emails, changed.not_here), (5000, 4900));
            let here = want.iter().take(100).map(|(n, s)| (*n, s.clone()));
            assert_same(&world.stored().await, &here.collect(), "at once here");
            world.settle().await;
            let calls: Vec<&str> = world.fake.script().calls[calls..]
                .iter()
                .map(|(name, _)| *name)
                .filter(|name| !matches!(*name, "sync" | "folders"))
                .collect();
            println!("{kind:?} trash={trash}: {} requests", calls.len());
            assert!(calls.len() < 20, "{kind:?}: {} requests", calls.len());
            world.assert_all(&want, &format!("{kind:?}")).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn without_the_list_nothing_changes() {
    for kind in KINDS {
        let world = large(kind, 300).await;
        let before = (world.server(), world.stored().await);
        for error in [
            Error::Offline("no network".into()),
            Error::Rejected("no such folder".into()),
        ] {
            world.fake.script().list_errors.push_back(error.clone());
            let answer = world.try_change("INBOX", FolderChange::Trash).await;
            assert_eq!(answer.unwrap_err().to_string(), error.to_string());
        }
        for table in ["actions", "action_edits", "action_bases", "folder_changes"] {
            assert_eq!(world.rows(table), 0, "{table}");
        }
        run_for(300).await;
        assert_eq!((world.server(), world.stored().await), before);
    }
}

/// The disk takes half of the list, then the process ends or the disk is full.
#[tokio::test(start_paused = true)]
async fn a_list_that_is_saved_in_part_changes_nothing() {
    for kind in KINDS {
        let mut world = large(kind, 300).await;
        let file = rusqlite::Connection::open(world.dir.path().join("queue.sqlite3")).unwrap();
        file.execute_batch(
            "CREATE TRIGGER full AFTER INSERT ON action_edits
             WHEN (SELECT count(*) FROM action_edits) = 290
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
        )
        .unwrap();
        let error = world.try_change("INBOX", FolderChange::Read).await;
        assert!(matches!(error, Err(Error::Storage(_))), "{error:?}");
        for table in [
            "action_edits",
            "actions",
            "folder_changes",
            "folder_change_items",
        ] {
            assert_eq!(world.rows(table), 0, "{table}");
        }
        file.execute_batch("DROP TRIGGER full").unwrap();
        world.restart().await;
        world.settle().await;
        let want = all(1..=300, &["INBOX"], UNREAD);
        world.assert_all(&want, &format!("{kind:?}")).await;
    }
}

#[tokio::test(start_paused = true)]
async fn only_the_unread_ones_change() {
    let here = vec![mail(1, &["INBOX"], UNREAD), mail(2, &["INBOX"], READ)];
    let others = vec![mail(3, &["INBOX"], UNREAD), mail(4, &["INBOX"], READ)];
    let world = World::new(Kind::Imap, here, others).await;
    let (inbox, travel) = (world.folder("INBOX").await, world.folder("Travel").await);
    let change = FolderChange::Move(travel);
    let engine = &world.engine;
    let changed = engine.change_folder(world.account, inbox, true, change);
    assert_eq!(changed.await.unwrap().emails, 2);
    world.settle().await;
    let want = Mail::from([
        (1, state(&["Travel"], UNREAD)),
        (2, state(&["INBOX"], READ)),
        (3, state(&["Travel"], UNREAD)),
        (4, state(&["INBOX"], READ)),
    ]);
    world.assert_all(&want, "unread only").await;
}

/// The list of the server does not have what a waiting change of this computer did.
#[tokio::test(start_paused = true)]
async fn a_change_reaches_what_a_waiting_change_put_there() {
    for kind in KINDS {
        let world = large(kind, 300).await;
        world.fake.script().apply_delay = Some(Duration::from_millis(400));
        let travel = world.folder(kind.travel()).await;
        world.change("INBOX", FolderChange::Move(travel)).await;
        let read = world.change(kind.travel(), FolderChange::Read).await;
        assert_eq!((read.emails, read.not_here), (300, 200), "{kind:?}");
        let unread = world.change(kind.travel(), FolderChange::Unread).await;
        assert_eq!(unread.emails, 300, "{kind:?}");
        let read = world.change(kind.travel(), FolderChange::Read).await;
        assert_eq!(read.emails, 300, "{kind:?}");
        world.settle().await;
        let want = all(1..=300, &[kind.travel()], READ);
        world.assert_all(&want, &format!("{kind:?}")).await;
    }
}

#[derive(Clone, Copy, Debug)]
enum When {
    Saved,
    Sending,
    Undoing,
}

#[tokio::test(start_paused = true)]
async fn a_stop_at_any_moment_goes_on_with_the_same_list() {
    for kind in KINDS {
        for when in [When::Saved, When::Sending, When::Undoing] {
            for kill in [true, false] {
                let what = format!("{kind:?}, {when:?}, kill={kill}");
                let mut world = large(kind, 2500).await;
                {
                    let mut s = world.fake.script();
                    s.apply_delay = Some(Duration::from_millis(200));
                    s.answer_delay = Some(Duration::from_millis(200));
                }
                let travel = world.folder(kind.travel()).await;
                let change = FolderChange::Move(travel);
                let changed = world.change("INBOX", change).await;
                let mut want = all(1..=2500, &[kind.travel()], UNREAD);
                if !matches!(when, When::Saved) {
                    // The server did a large group, and its answer is on the way.
                    world.until_moved(1300..2500).await;
                }
                if matches!(when, When::Undoing) {
                    world.undo(changed).await;
                    world.until_moved(1..1300).await;
                    want = all(1..=2500, &["INBOX"], UNREAD);
                }
                // Not in the list.
                world.fake.seed(&[mail(9000, &["INBOX"], UNREAD)]);
                want.insert(9000, state(&["INBOX"], UNREAD));
                match kill {
                    true => world.kill().await,
                    false => world.restart().await,
                }
                let gone = world.engine.undo_folder_change(changed.undo.unwrap());
                assert!(matches!(gone.await, Err(Error::NotFound(_))), "{what}");
                assert_eq!(world.rows("folder_change_items"), 0, "{what}");
                world.settle().await;
                world.assert_all(&want, &what).await;
            }
        }
    }
}

/// The changes of the Undo test, and what each email of [`mixed`] is after it.
fn changes(kind: Kind, travel: FolderId) -> Vec<FolderChange> {
    let mut changes = vec![
        FolderChange::Read,
        FolderChange::Unread,
        FolderChange::Star,
        FolderChange::Unstar,
        FolderChange::Move(travel),
        FolderChange::Archive,
    ];
    if kind != Kind::Gmail {
        changes.push(FolderChange::Trash);
    }
    changes
}

/// Emails with each mark and, where the server can do it, in one more Folder. Half are here.
fn mixed(kind: Kind) -> (Vec<Page>, Vec<Page>) {
    let page = |n: u32| {
        let flags = Flags {
            seen: n.is_multiple_of(2),
            starred: n.is_multiple_of(3),
            ..Flags::default()
        };
        match n.is_multiple_of(5) && kind != Kind::Imap {
            true => mail(n, &["INBOX", kind.travel()], flags),
            false => mail(n, &["INBOX"], flags),
        }
    };
    ((1..=60).map(page).collect(), (61..=120).map(page).collect())
}

#[tokio::test(start_paused = true)]
async fn the_undo_gives_each_email_back_what_it_had() {
    for kind in KINDS {
        let (here, others) = mixed(kind);
        let world = World::new(kind, here, others).await;
        world.fake.script().apply_delay = Some(Duration::from_secs(2));
        let before = world.server();
        let travel = world.folder(kind.travel()).await;
        let mut all = changes(kind, travel);
        all.extend((kind == Kind::Gmail).then_some(FolderChange::Trash));
        for change in all {
            // Before the first request, during it, and after the end.
            for wait in [0, 1, 100] {
                let what = format!("{kind:?}, {change:?}, after {wait} s");
                let changed = world.change("INBOX", change).await;
                assert!(changed.emails > 0, "{what}");
                run_for(wait).await;
                assert_eq!(world.undo(changed).await, changed.emails, "{what}");
                let mut stored = before.clone();
                let ids = world.stored().await;
                stored.retain(|n, _| ids.contains_key(n));
                assert_same(&ids, &stored, &format!("{what}: at once"));
                world.settle().await;
                assert_same(&world.server(), &before, &what);
                assert_eq!(world.rows("folder_change_items"), 0, "{what}");
            }
        }
        world.assert_all(&before, &format!("{kind:?}")).await;
    }
}

/// The list of a label does not say which emails of the trash have it.
#[tokio::test(start_paused = true)]
async fn the_undo_in_gmails_trash_knows_the_labels() {
    let others = vec![
        mail(1, &["TRASH"], STARRED),
        mail(2, &["TRASH", "Label_1"], UNREAD),
        mail(3, &["TRASH"], UNREAD),
    ];
    let world = World::new(Kind::Gmail, Vec::new(), others).await;
    let labels = || -> Vec<Remote> { world.fake.script().server.values().cloned().collect() };
    let before = labels();
    let travel = world.folder("Label_1").await;
    for (change, emails) in [(FolderChange::Star, 2), (FolderChange::Move(travel), 3)] {
        let changed = world.change("TRASH", change).await;
        assert_eq!(changed.emails, emails, "{change:?}");
        world.settle().await;
        world.undo(changed).await;
        world.settle().await;
        let sorted = |mut all: Vec<Remote>| {
            all.iter_mut().for_each(|m| m.folders.sort());
            all
        };
        assert_eq!(sorted(labels()), sorted(before.clone()), "{change:?}");
    }
}

/// The mail of a label leaves the folder that it is in, and keeps the label. A label as the
/// target is one more label.
#[tokio::test(start_paused = true)]
async fn all_mail_of_a_label_moves_and_all_mail_of_a_folder_gets_one() {
    let blue = "Labels/Blue";
    let here = pages(1..=10, &["INBOX", blue]);
    let world = World::new(Kind::Proton, here, pages(11..=20, &["Travel", blue])).await;
    let mut before = all(1..=10, &["INBOX", blue], UNREAD);
    let archive = world.folder("Archive").await;
    let changed = world.change(blue, FolderChange::Move(archive)).await;
    world.settle().await;
    // Proton has one folder for an email, so the new one replaces a folder that only it knows.
    for m in world.fake.script().server.values_mut() {
        m.folders.retain(|f| f != "Travel");
    }
    let want = all(1..=20, &["Archive", blue], UNREAD);
    world.assert_all(&want, "moved").await;
    // An email never has only labels: the ones from that folder stay where they are.
    assert_eq!(world.undo(changed).await, 10);
    world.settle().await;
    before.extend(all(11..=20, &["Archive", blue], UNREAD));
    world.assert_all(&before, "back").await;

    let here = pages(1..=10, &["INBOX"]);
    let world = World::new(Kind::Proton, here, pages(11..=20, &["INBOX"])).await;
    let label = world.folder(blue).await;
    let changed = world.change("INBOX", FolderChange::Move(label)).await;
    world.settle().await;
    let want = all(1..=20, &["INBOX", blue], UNREAD);
    world.assert_all(&want, "labelled").await;
    world.undo(changed).await;
    world.settle().await;
    let before = all(1..=20, &["INBOX"], UNREAD);
    world.assert_all(&before, "without the label").await;
}

#[tokio::test(start_paused = true)]
async fn the_undo_leaves_what_another_device_changed() {
    for kind in KINDS {
        let here = pages(1..=10, &["INBOX"]);
        let world = World::new(kind, here, pages(11..=20, &["INBOX"])).await;
        let travel = world.folder(kind.travel()).await;
        let change = FolderChange::Move(travel);
        let changed = world.change("INBOX", change).await;
        world.settle().await;
        // An absent one goes to the Sent Folder, another one is gone for good.
        {
            let mut s = world.fake.script();
            let find = |n: u32, s: &Script| {
                let mut all = s.server.iter();
                all.find(|(_, m)| number_of(&m.raw) == n).unwrap().0.clone()
            };
            let (moved, gone) = (find(15, &s), find(16, &s));
            let sent = s.folders[1].remote_id.clone();
            s.server.get_mut(&moved).unwrap().folders = vec![sent];
            s.server.remove(&gone);
        }
        assert_eq!(world.undo(changed).await, 18, "{kind:?}");
        world.settle().await;
        let mut want = all(1..=20, &["INBOX"], UNREAD);
        want.remove(&16);
        let sent = world.fake.script().folders[1].remote_id.clone();
        want.insert(15, state(&[&sent], UNREAD));
        world.assert_all(&want, &format!("{kind:?}")).await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_undo_that_needs_the_server_fails_as_a_whole() {
    let world = large(Kind::Imap, 300).await;
    let travel = world.folder("Travel").await;
    let changed = world.change("INBOX", FolderChange::Move(travel)).await;
    world.settle().await;
    let moved = world.server();
    let error = Error::Offline("no network".into());
    world.fake.script().list_errors.push_back(error);
    let undo = changed.undo.unwrap();
    let answer = world.engine.undo_folder_change(undo).await;
    assert!(matches!(answer, Err(Error::Offline(_))));
    run_for(100).await;
    assert_same(&world.server(), &moved, "nothing changed");
    assert_eq!(world.undo(changed).await, 300);
    world.settle().await;
    let want = all(1..=300, &["INBOX"], UNREAD);
    world.assert_all(&want, "the next try").await;
}

#[tokio::test(start_paused = true)]
async fn nobody_can_undo_a_forgotten_change() {
    let world = large(Kind::Gmail, 300).await;
    world.fake.script().apply_delay = Some(Duration::from_millis(400));
    let changed = world.change("INBOX", FolderChange::Read).await;
    let undo = changed.undo.unwrap();
    world.engine.forget_folder_change(undo).await.unwrap();
    assert_eq!(world.rows("folder_change_items"), 0);
    let answer = world.engine.undo_folder_change(undo).await;
    assert!(matches!(answer, Err(Error::NotFound(_))));
    world.settle().await;
    let want = all(1..=300, &["INBOX"], READ);
    world.assert_all(&want, "the change goes on").await;
    assert_eq!(world.rows("folder_changes"), 0);
}

/// How an email that was not here comes.
#[derive(Clone, Copy, Debug)]
enum Way {
    Scroll,
    Sync,
    Search,
}

#[tokio::test(start_paused = true)]
async fn an_email_that_comes_later_shows_the_change() {
    for kind in KINDS {
        for way in [Way::Scroll, Way::Sync, Way::Search] {
            // While its change waits, is on the way, is done and not answered, has just ended.
            for wait in [0, 1500, 3000, 6000] {
                for trash in [false, true] {
                    let what = format!("{kind:?}, {way:?}, after {wait} ms, trash={trash}");
                    let here = pages(1..=3, &["INBOX"]);
                    let world = World::new(kind, here, pages(4..=6, &["INBOX"])).await;
                    // Read before the change: an answer that is older than the change.
                    let page = now_on(&world.fake, 5);
                    {
                        let mut s = world.fake.script();
                        s.apply_delay = Some(Duration::from_secs(2));
                        s.answer_delay = Some(Duration::from_secs(2));
                    }
                    let (change, want) = match trash {
                        true => (FolderChange::Trash, state(&[kind.trash()], UNREAD)),
                        false => (FolderChange::Read, state(&["INBOX"], READ)),
                    };
                    world.change("INBOX", change).await;
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                    let page = if wait < 2000 {
                        page
                    } else {
                        now_on(&world.fake, 5)
                    };
                    bring(&world, way, page).await;
                    let stored = world.stored().await;
                    assert_eq!(stored.get(&5), Some(&want), "{what}");
                    world.settle().await;
                    let want = (1..=6).map(|n| (n, want.clone())).collect();
                    world.assert_all(&want, &what).await;
                }
            }
        }
    }
}

async fn bring(world: &World, way: Way, page: Page) {
    match way {
        Way::Scroll => {
            let engine = &world.engine;
            engine.select_folder(world.account, Some("INBOX".into()));
            world
                .fake
                .script()
                .folder_pages
                .push_back(Ok(page_of(vec![page])));
            let shown = engine.folder_page(world.account, "INBOX".into(), None);
            shown.await.unwrap();
            assert!(world.fake.script().folder_pages.is_empty());
        }
        Way::Sync => {
            let page = page_of(vec![page]);
            world.fake.script().pages.push_back(Ok(page));
            world.engine.wake(world.account);
            while !world.fake.script().pages.is_empty() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Way::Search => {
            let Page::New(m) = page else { unreachable!() };
            world.fake.script().search_page = vec![RemoteSummary {
                arrived: false,
                remote_id: m.remote_id,
                provider_thread: None,
                folders: m.folders,
                flags: m.flags,
                received: None,
                size: m.raw.len() as u64,
                headers: m.raw,
                snippet: String::new(),
            }];
            let engine = &world.engine;
            let query = Query::default().and(Term::Text("gate".into()));
            engine
                .search_remote(world.account, &query, 50)
                .await
                .unwrap();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn delete_for_good_takes_every_email_and_has_no_undo() {
    for kind in KINDS {
        let here = pages(1..=20, &[kind.trash()]);
        let others = pages(21..=60, &[kind.trash()]);
        let mut world = World::new(kind, here, others).await;
        let refused = world.try_change("INBOX", FolderChange::DeleteForever).await;
        assert!(matches!(refused, Err(Error::Invalid(_))));
        world.fake.script().apply_delay = Some(Duration::from_secs(1));
        let change = FolderChange::DeleteForever;
        let changed = world.change(kind.trash(), change).await;
        assert_eq!((changed.emails, changed.not_here), (60, 40));
        assert_eq!(changed.undo, None);
        // One of them comes while its delete waits: nobody sees it.
        bring(&world, Way::Scroll, mail(45, &[kind.trash()], UNREAD)).await;
        assert_same(&world.stored().await, &Mail::new(), "at once here");
        run_for(1).await;
        world.kill().await;
        world.settle().await;
        world.assert_all(&Mail::new(), &format!("{kind:?}")).await;
    }
}
