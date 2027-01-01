//! Permanent deletes ("Delete forever"). Nothing brings these Messages back, so each test ends
//! with what the server still has: after a Message left the trash before its delete went out,
//! after a stop, a lost answer, new ids and a refusal.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::{FailingStore, file_store};
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{
    Account, CredentialRef, FlagChanges, Flags, FolderRole, MailBackend, MessageId, ServiceConfig,
    SubmitBackend,
};
use hyperbox_core::contract::query::{Query, parse_search};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Action, Change, Changes, SyncCursor};
use hyperbox_core::contract::store::Page;
use hyperbox_sync::{AccountState, DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event, MAX_ATTEMPTS};
use tempfile::TempDir;

use Server::{Gmail, Imap, Jmap};

const OFFLINE: Error = Error::Offline(String::new());

fn busy() -> Error {
    Error::Server {
        message: "try again later".into(),
        retry_after: None,
    }
}

fn refusal() -> Error {
    Error::Rejected("no permission".into())
}

/// What a move does to the id of a Message, and what a permanent delete takes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Server {
    /// Each Folder has its own copy, and a move gives the Message a new id.
    Imap,
    /// One id for good. A delete takes the whole Message.
    Gmail,
    /// One id for good. A delete leaves the Message in its other Folders.
    Jmap,
}

impl Server {
    const ALL: [Server; 3] = [Imap, Gmail, Jmap];

    fn account(self) -> Account {
        match self {
            Imap => imap_account(),
            Gmail => gmail_account(),
            Jmap => Account {
                mail: ServiceConfig::new(
                    MailBackend::Jmap {
                        session: "https://jmap.example.org/session".into(),
                    },
                    CredentialRef::Password,
                ),
                submit: ServiceConfig::new(SubmitBackend::Jmap, CredentialRef::Password),
                ..imap_account()
            },
        }
    }

    /// A server whose first sync gives `mail`.
    fn with(self, mail: Vec<Change>) -> Arc<Fake> {
        let fake = Fake::new(vec![
            folder("INBOX", "Inbox", Some(FolderRole::Inbox)),
            folder("Trash", "Trash", Some(FolderRole::Trash)),
            folder("Spam", "Spam", Some(FolderRole::Spam)),
            folder("Shared", "Shared", None),
        ]);
        fake.page(mail, "c1", false);
        let mut script = fake.script();
        script.ids = match self {
            Imap => Ids::Copyuid,
            Gmail | Jmap => Ids::Stable,
        };
        script.labels = self == Gmail;
        drop(script);
        fake
    }

    async fn synced(self, mail: Vec<Change>) -> Setup {
        let t = setup(self.account(), self.with(mail)).await;
        t.start();
        run_for(1).await;
        t
    }

    /// Another app moves message `n` (`m<n>`) to `folder`. Gives its id there and what the next
    /// sync says.
    fn moved(self, n: u32, folder: &str) -> (String, Vec<Change>) {
        let id = format!("m{n}");
        match self {
            Imap => {
                let new = format!("x{n}");
                let changes = vec![gone(&id), copy(&new, n, &[folder])];
                (new, changes)
            }
            Gmail | Jmap => (id.clone(), vec![now_in(&id, &[folder])]),
        }
    }
}

/// Message `n` as new, with the id `m<n>`.
fn on(n: u32, folders: &[&str]) -> Change {
    new(n, folders, Flags::default(), None)
}

/// Message `n` as new, with another id.
fn copy(remote_id: &str, n: u32, folders: &[&str]) -> Change {
    let Change::New(mut m) = on(n, folders) else {
        unreachable!()
    };
    m.remote_id = remote_id.into();
    Change::New(m)
}

fn gone(remote_id: &str) -> Change {
    Change::Deleted {
        remote_id: remote_id.into(),
    }
}

fn now_in(remote_id: &str, folders: &[&str]) -> Change {
    Change::Folders {
        remote_id: remote_id.into(),
        folders: folders.iter().map(|f| f.to_string()).collect(),
    }
}

fn star() -> FlagChanges {
    FlagChanges {
        starred: Some(true),
        ..FlagChanges::default()
    }
}

fn page(changes: Vec<Change>) -> Changes {
    Changes {
        changes,
        cursor: SyncCursor("page".into()),
        more: false,
        unopened: Vec::new(),
    }
}

fn deletion(remote_id: &str) -> Action {
    Action::Delete {
        remote_id: remote_id.into(),
    }
}

fn trash(remote_id: &str) -> Action {
    Action::Trash {
        remote_id: remote_id.into(),
    }
}

fn sorted<const N: usize>(rows: [&str; N]) -> Vec<String> {
    let mut rows: Vec<String> = rows.map(str::to_string).to_vec();
    rows.sort();
    rows
}

async fn ids(t: &Setup, remote_ids: &[&str]) -> Vec<MessageId> {
    let mut found = Vec::new();
    for id in remote_ids {
        found.push(t.find_remote(id).await.1.id);
    }
    found
}

/// The person deletes these Messages for good: all of them have to be in the trash or Spam.
async fn delete(t: &Setup, remote_ids: &[&str]) {
    let chosen = ids(t, remote_ids).await;
    let deleted = t.engine.delete_forever(chosen).await.unwrap();
    assert_eq!(deleted, remote_ids.len());
}

async fn shown(t: &Setup) -> Vec<String> {
    stored(&t.engine, t.account).await
}

/// The connection is back, and there is time for every try and sync.
async fn online(t: &Setup) {
    t.fake.script().down = None;
    run_for(600).await;
}

/// How many rows this table of the queue has.
fn rows(dir: &TempDir, table: &str) -> i64 {
    let queue = rusqlite::Connection::open(dir.path().join("queue.sqlite3")).unwrap();
    let count = format!("SELECT count(*) FROM {table}");
    queue.query_row(&count, [], |r| r.get(0)).unwrap()
}

/// How often the person hears that an action did not happen.
fn messages(events: &[Event]) -> usize {
    let failed = |e: &&Event| matches!(e, Event::ActionFailed { .. } | Event::DeleteRefused { .. });
    events.iter().filter(failed).count()
}

/// How often Hyperbox read all mail from the start.
fn full_syncs(fake: &Fake) -> usize {
    let script = fake.script();
    script.sync_cursors.iter().filter(|c| c.is_none()).count()
}

/// Every id that a permanent delete asked the server for.
fn deleted_on(fake: &Fake) -> Vec<String> {
    let done = fake.script().applied.clone();
    done.into_iter()
        .filter_map(|action| match action {
            Action::Delete { remote_id } => Some(remote_id),
            _ => None,
        })
        .collect()
}

/// The worst case: another app takes a Message out of the trash while its delete waits here. It
/// stays, also when Hyperbox hears of the move before the delete goes out.
#[tokio::test(start_paused = true)]
async fn a_message_that_left_the_trash_before_its_delete_stays() {
    for server in Server::ALL {
        for bin in ["Trash", "Spam"] {
            for sync_first in [false, true] {
                let case = format!("{server:?}, {bin}, the sync first: {sync_first}");
                let mut t = server.synced(vec![on(1, &[bin]), on(2, &[bin])]).await;
                t.fake.script().down = Some(OFFLINE);
                delete(&t, &["m1"]).await;
                let other = format!("m2: {bin}");
                assert_eq!(shown(&t).await, [other.as_str()], "{case}: at once");

                let (id, changes) = server.moved(1, "INBOX");
                t.fake.page(changes, "c2", false);
                if sync_first {
                    t.fake.script().apply_answers.push_back(Err(busy()));
                }
                online(&t).await;
                let both = sorted([&format!("{id}: INBOX"), &other]);
                assert_eq!(t.fake.listing(), both, "{case}: on the server");
                assert_eq!(shown(&t).await, both, "{case}: in Hyperbox");
                assert_eq!(messages(&t.events()), 0, "{case}");
            }
        }
    }
}

/// The server knows only that the Message is outside the trash. Until a sync tells where, it is
/// in no list, and never in the trash again.
#[tokio::test(start_paused = true)]
async fn a_message_that_stays_does_not_show_in_the_trash_for_a_moment() {
    for server in [Gmail, Jmap] {
        let t = server.synced(vec![on(1, &["Trash"])]).await;
        let (_, changes) = server.moved(1, "INBOX");
        t.fake.seed(&changes);
        {
            let mut script = t.fake.script();
            script.rechecked_changes = changes;
            script.sync_delay = Some(Duration::from_secs(20));
        }
        delete(&t, &["m1"]).await;
        run_for(10).await;
        assert_eq!(shown(&t).await, ["m1: "], "{server:?}: after the answer");
        run_for(60).await;
        assert_eq!(shown(&t).await, ["m1: INBOX"], "{server:?}: after the sync");
    }
}

/// Another app takes a Message of the list out of the trash while Hyperbox deletes the one before
/// it.
#[tokio::test(start_paused = true)]
async fn a_message_that_leaves_the_trash_between_two_deletes_of_a_list_stays() {
    for server in Server::ALL {
        let mut t = server
            .synced((1..=4).map(|n| on(n, &["Trash"])).collect())
            .await;
        t.fake.script().apply_delay = Some(Duration::from_secs(10));
        delete(&t, &["m1", "m2", "m3"]).await;
        run_for(5).await;
        let (id, changes) = server.moved(2, "INBOX");
        t.fake.page(changes, "c2", false);
        online(&t).await;
        let left = sorted([&format!("{id}: INBOX"), "m4: Trash"]);
        assert_eq!(t.fake.listing(), left, "{server:?}: on the server");
        assert_eq!(shown(&t).await, left, "{server:?}: in Hyperbox");
        assert_eq!(messages(&t.events()), 0, "{server:?}");
    }
}

/// Hyperbox stops while a list is on its way. The next start goes on with the same list: the ones
/// that it did not choose stay, and so does a chosen one that left the trash in the meantime.
#[tokio::test(start_paused = true)]
async fn a_stop_in_the_middle_goes_on_with_the_chosen_messages_only() {
    for server in Server::ALL {
        for answer_lost in [false, true] {
            let case = format!("{server:?}, the answer lost: {answer_lost}");
            let fake = server.with((1..=5).map(|n| on(n, &["Trash"])).collect());
            let mail = tempfile::tempdir().unwrap();
            let t = setup_on(server.account(), fake.clone(), file_store(&mail)).await;
            t.start();
            run_for(1).await;
            fake.script().apply_delay = Some(Duration::from_secs(10));
            delete(&t, &["m1", "m2", "m3"]).await;
            run_for(15).await;
            assert_eq!(deleted_on(&fake), ["m1"], "{case}");
            if answer_lost {
                fake.script().lose_next_answer = true;
                run_for(10).await;
                assert_eq!(deleted_on(&fake), ["m1", "m2"], "{case}");
            }
            let Setup {
                engine,
                account,
                dir,
                ..
            } = t;
            engine.shutdown().await;
            drop(engine);

            let (id, mut changes) = server.moved(3, "INBOX");
            changes.push(on(6, &["Trash"]));
            fake.page(changes, "c2", false);
            fake.script().apply_delay = None;
            let engine = open(&mail, &dir).await;
            let mut events = engine.events();
            assert_eq!(
                stored(&engine, account).await,
                ["m4: Trash", "m5: Trash"],
                "{case}: before the first sync"
            );
            engine
                .start(account, Session::single(fake.clone()), DEFAULT_POLL)
                .unwrap();
            run_for(600).await;
            let left = sorted([
                &format!("{id}: INBOX"),
                "m4: Trash",
                "m5: Trash",
                "m6: Trash",
            ]);
            assert_eq!(fake.listing(), left, "{case}: on the server");
            assert_eq!(stored(&engine, account).await, left, "{case}: in Hyperbox");
            while let Ok(event) = events.try_recv() {
                assert!(!action_failed(&[event]), "{case}");
            }
        }
    }
}

async fn open(mail: &TempDir, queue: &TempDir) -> Engine {
    let queue = queue.path().join("queue.sqlite3");
    Engine::open(file_store(mail), queue, DEFAULT_UNDO_WINDOW)
        .await
        .unwrap()
}

/// Delete, then at once "Delete forever" in the trash while the first move still waits. The
/// permanent delete goes after the move, with the new id, and the Undo of the first delete comes
/// too late.
#[tokio::test(start_paused = true)]
async fn a_delete_waits_for_the_move_to_the_trash_and_follows_it() {
    for (server, ids, id) in [
        (Gmail, Ids::Stable, "m1"),
        (Jmap, Ids::Stable, "m1"),
        (Imap, Ids::Copyuid, "u1"),
        (Imap, Ids::Unknown, "u1"),
    ] {
        let case = format!("{server:?}, {ids:?}");
        let mut t = server
            .synced(vec![on(1, &["INBOX"]), on(2, &["INBOX"])])
            .await;
        {
            let mut script = t.fake.script();
            script.ids = ids;
            script.down = Some(OFFLINE);
        }
        let (thread, m) = t.find(1).await;
        t.engine.trash(thread).await.unwrap();
        delete(&t, &["m1"]).await;
        let undo = t.engine.restore(vec![(m.id, m.folders)]).await;
        assert!(matches!(undo, Err(Error::NotFound(_))), "{case}: {undo:?}");
        assert_eq!(shown(&t).await, ["m2: INBOX"], "{case}");

        online(&t).await;
        assert_eq!(t.fake.listing(), ["m2: INBOX"], "{case}: on the server");
        assert_eq!(shown(&t).await, ["m2: INBOX"], "{case}: in Hyperbox");
        let applied = t.fake.script().applied.clone();
        assert_eq!(applied, [trash("m1"), deletion(id)], "{case}");
        assert_eq!(messages(&t.events()), 0, "{case}");
        assert_eq!(rows(&t.dir, "deletes"), 0, "{case}: no copy stays");
    }
}

/// The server moves the Message to the trash, where it has a new id, and then refuses the delete.
/// The Message comes back with its new id at once.
#[tokio::test(start_paused = true)]
async fn a_delete_refused_after_the_move_shows_the_message_with_its_new_id() {
    let mut t = Imap.synced(vec![on(1, &["INBOX"])]).await;
    t.fake.script().down = Some(OFFLINE);
    let (thread, _) = t.find(1).await;
    t.engine.trash(thread).await.unwrap();
    delete(&t, &["m1"]).await;
    t.fake.script().apply_answers = [Ok(()), Err(refusal())].into();
    online(&t).await;
    assert_eq!(t.fake.listing(), ["u1: Trash"]);
    assert_eq!(shown(&t).await, ["u1: Trash"]);
    assert_eq!(full_syncs(&t.fake), 1, "the first one");
    assert_eq!(messages(&t.events()), 1);
}

/// The server does not tell where the Message is after its move to the trash. The delete behind
/// the move goes on only with the one Message of the next sync that can be it.
#[tokio::test(start_paused = true)]
async fn a_delete_behind_a_move_without_an_answer_needs_one_match() {
    let trashed = |id| copy(id, 1, &["Trash"]);
    for (found, left, said) in [
        (vec![trashed("u1")], &[][..], 0),
        (vec![], &[], 0),
        (vec![copy("x1", 1, &["INBOX"])], &["x1: INBOX"], 0),
        (
            vec![trashed("u1"), trashed("y1")],
            &["u1: Trash", "y1: Trash"],
            1,
        ),
    ] {
        let mut t = Imap.synced(vec![on(1, &["INBOX"])]).await;
        {
            let mut script = t.fake.script();
            script.ids = Ids::Unknown;
            script.sync_delay = Some(Duration::from_secs(20));
        }
        let (thread, _) = t.find(1).await;
        t.engine.trash(thread).await.unwrap();
        delete(&t, &["m1"]).await;
        run_for(10).await;
        assert_eq!(t.fake.listing(), ["u1: Trash"], "{left:?}: the move");
        assert!(shown(&t).await.is_empty(), "{left:?}: until the sync");

        let mut changes = vec![gone("m1"), gone("u1")];
        changes.extend(found);
        t.fake.page(changes, "c2", false);
        online(&t).await;
        assert_eq!(t.fake.listing(), left, "on the server");
        assert_eq!(shown(&t).await, left, "in Hyperbox");
        assert_eq!(messages(&t.events()), said, "{left:?}");
    }
}

/// The old Undo while the move to the trash is on its way, and after the permanent delete.
#[tokio::test(start_paused = true)]
async fn the_undo_of_the_first_delete_never_stops_the_permanent_one() {
    for server in Server::ALL {
        let t = server.synced(vec![on(1, &["INBOX"])]).await;
        t.fake.script().apply_delay = Some(Duration::from_secs(10));
        let (thread, m) = t.find(1).await;
        t.engine.trash(thread).await.unwrap();
        run_for(5).await;
        delete(&t, &["m1"]).await;
        for wait in [0, 10, 60] {
            run_for(wait).await;
            let undo = t.engine.restore(vec![(m.id, m.folders.clone())]).await;
            assert!(matches!(undo, Err(Error::NotFound(_))), "{server:?}");
        }
        online(&t).await;
        assert!(t.fake.listing().is_empty(), "{server:?}");
        assert!(shown(&t).await.is_empty(), "{server:?}");
    }
}

/// Another app moved the Message out of the trash and back, so it has a new id there.
#[tokio::test(start_paused = true)]
async fn a_delete_goes_on_with_the_new_id_of_its_message() {
    for sync_first in [false, true] {
        let mut t = Imap
            .synced(vec![on(1, &["Trash"]), on(2, &["Trash"])])
            .await;
        t.fake.script().down = Some(OFFLINE);
        delete(&t, &["m1"]).await;
        let changes = vec![gone("m1"), copy("x1", 1, &["Trash"])];
        t.fake.page(changes, "c2", false);
        if sync_first {
            t.fake.script().apply_answers.push_back(Err(busy()));
        }
        online(&t).await;
        assert_eq!(t.fake.listing(), ["m2: Trash"], "{sync_first}");
        assert_eq!(shown(&t).await, ["m2: Trash"], "{sync_first}");
        assert_eq!(deleted_on(&t.fake), ["m1", "x1"], "{sync_first}");
        assert_eq!(messages(&t.events()), 0, "{sync_first}");
    }
}

/// Two Messages of the next sync can be the deleted one: Hyperbox deletes none, shows both and
/// says that it did not.
#[tokio::test(start_paused = true)]
async fn two_matches_delete_nothing() {
    for sync_first in [false, true] {
        let mut t = Imap.synced(vec![on(1, &["Trash"])]).await;
        t.fake.script().down = Some(OFFLINE);
        delete(&t, &["m1"]).await;
        let changes = vec![
            gone("m1"),
            copy("x1", 1, &["Trash"]),
            copy("y1", 1, &["Trash"]),
        ];
        t.fake.page(changes, "c2", false);
        if sync_first {
            t.fake.script().apply_answers.push_back(Err(busy()));
        }
        online(&t).await;
        let both = ["x1: Trash", "y1: Trash"];
        assert_eq!(t.fake.listing(), both, "{sync_first}");
        assert_eq!(shown(&t).await, both, "{sync_first}");
        assert_eq!(messages(&t.events()), 1, "{sync_first}");
    }
}

/// Two Messages with one Message-ID: the person moves both to the trash and deletes one of them
/// for good, and the server does not know the id of that one any more. What a sync finds in the
/// trash is then the other one, also when Hyperbox did not hear yet that its move is done.
#[tokio::test(start_paused = true)]
async fn a_message_that_only_goes_to_the_trash_is_never_the_deleted_one() {
    for (lost, said) in [(false, 0), (true, 1)] {
        let mail = vec![on(1, &["INBOX"]), copy("k1", 1, &["Trash"])];
        let mut t = Imap.synced(mail).await;
        t.fake.script().down = Some(OFFLINE);
        let (thread, _) = t.find_remote("m1").await;
        t.engine.trash(thread).await.unwrap();
        delete(&t, &["k1"]).await;
        t.fake.seed(&[gone("k1")]);
        {
            let mut script = t.fake.script();
            script.ids = Ids::Unknown;
            script.lose_next_answer = lost;
            if lost {
                script.apply_answers = [Ok(()), Err(busy())].into();
            }
        }
        online(&t).await;
        assert_eq!(t.fake.listing(), ["u1: Trash"], "{lost}: on the server");
        assert_eq!(shown(&t).await, ["u1: Trash"], "{lost}: in Hyperbox");
        assert!(deleted_on(&t.fake).is_empty(), "{lost}");
        assert_eq!(messages(&t.events()), said, "{lost}");
    }
}

/// A Message with the same Message-ID that Hyperbox knew before is not the deleted one, also when
/// it is in the trash too.
#[tokio::test(start_paused = true)]
async fn a_known_message_with_the_same_message_id_stays() {
    for (known, full) in [
        ("INBOX", false),
        ("Trash", false),
        ("INBOX", true),
        ("Trash", true),
    ] {
        let mail = vec![on(1, &["Trash"]), copy("k1", 1, &[known])];
        let mut t = Imap.synced(mail).await;
        t.fake.script().down = Some(OFFLINE);
        delete(&t, &["m1"]).await;
        if full {
            t.fake.seed(&[gone("m1")]);
            let expired = Err(Error::CursorExpired("too old".into()));
            t.fake.script().pages.push_back(expired);
            t.fake.full_page("c2");
        } else {
            t.fake.page(vec![gone("m1")], "c2", false);
        }
        online(&t).await;
        let left = [format!("k1: {known}")];
        assert_eq!(t.fake.listing(), left, "{full}");
        assert_eq!(shown(&t).await, left, "{full}");
        assert_eq!(messages(&t.events()), 0, "{known}, {full}");
    }
}

/// A new UIDVALIDITY changes every id. The chosen Message goes after the full sync, and nothing
/// else goes.
#[tokio::test(start_paused = true)]
async fn new_ids_for_every_message_delete_only_the_chosen_one() {
    for sync_first in [false, true] {
        let mut t = Imap
            .synced(vec![
                on(1, &["Trash"]),
                on(2, &["Trash"]),
                on(3, &["INBOX"]),
            ])
            .await;
        t.fake.script().down = Some(OFFLINE);
        delete(&t, &["m1"]).await;
        t.fake.renumber();
        {
            let mut script = t.fake.script();
            script
                .pages
                .push_back(Err(Error::CursorExpired("new UIDVALIDITY".into())));
            if sync_first {
                script.apply_answers.push_back(Err(busy()));
            }
        }
        t.fake.full_page("c2");
        online(&t).await;
        let left = ["m2-v2: Trash", "m3-v2: INBOX"];
        assert_eq!(t.fake.listing(), left, "{sync_first}");
        assert_eq!(shown(&t).await, left, "{sync_first}");
        assert_eq!(messages(&t.events()), 0, "{sync_first}");
    }
}

/// A delete that waits: a sync, the pages of a folder and of older mail, a search on the server
/// and a full sync can all give the Message again. It stays away, and the delete goes on.
#[tokio::test(start_paused = true)]
async fn nothing_brings_a_message_back_while_its_delete_waits() {
    for server in Server::ALL {
        let mut t = server
            .synced(vec![on(1, &["Trash"]), on(2, &["Trash"])])
            .await;
        t.fake.script().apply_errors.insert("m1".into(), busy());
        delete(&t, &["m1"]).await;
        run_for(1).await;
        let only_the_other = ["m2: Trash"];
        assert_eq!(shown(&t).await, only_the_other, "{server:?}: the delete");

        let again = || vec![on(1, &["Trash"])];
        let read = Flags {
            seen: true,
            ..Flags::default()
        };
        let mut changes = again();
        changes.extend([
            Change::Flags {
                remote_id: "m1".into(),
                flags: read,
            },
            now_in("m1", &["Spam"]),
            now_in("m1", &["Trash"]),
        ]);
        t.fake.page(changes, "c2", false);
        t.engine.wake(t.account);
        run_for(1).await;
        assert_eq!(shown(&t).await, only_the_other, "{server:?}: a sync");

        t.fake.script().older_pages.push_back(Ok(page(again())));
        t.engine.load_older(t.account);
        run_for(1).await;
        assert_eq!(t.fake.calls("older").len(), 1);
        assert_eq!(shown(&t).await, only_the_other, "{server:?}: older mail");

        t.fake.script().folder_pages.push_back(Ok(page(again())));
        t.engine.select_folder(t.account, Some("Trash".into()));
        let opened = t.engine.folder_page(t.account, "Trash".into(), None);
        opened.await.unwrap();
        assert_eq!(shown(&t).await, only_the_other, "{server:?}: the folder");

        let Change::Summary(mut hit) = t.fake.summary(1, 1_794_215_460) else {
            unreachable!()
        };
        hit.folders = vec!["Trash".into()];
        t.fake.script().search_page = vec![hit];
        let query = parse_search("gate").unwrap();
        let found = t.engine.search_remote(t.account, &query, 25);
        found.await.unwrap();
        assert_eq!(shown(&t).await, only_the_other, "{server:?}: a search");

        t.fake
            .script()
            .pages
            .push_back(Err(Error::CursorExpired("too old".into())));
        t.fake.full_page("c3");
        t.engine.wake(t.account);
        run_for(1).await;
        assert_eq!(shown(&t).await, only_the_other, "{server:?}: a full sync");

        t.fake.script().apply_errors.clear();
        online(&t).await;
        assert_eq!(t.fake.listing(), only_the_other, "{server:?}");
        assert_eq!(shown(&t).await, only_the_other, "{server:?}");
        assert_eq!(messages(&t.events()), 0, "{server:?}");
    }
}

/// A server that refuses gives the Messages back as they were, with one message for the whole
/// list, also when the list goes out in more than one slice. The other account goes on.
#[tokio::test(start_paused = true)]
async fn a_refused_list_comes_back_with_one_message() {
    for server in Server::ALL {
        let mail = || (1..=50).map(|n| on(n, &["Trash"])).collect::<Vec<_>>();
        let mut t = server.synced(mail()).await;
        let before = shown(&t).await;
        let other = server.with(mail());
        let account = Account {
            address: "lina@example.org".into(),
            ..server.account()
        };
        let account = t.engine.add_account(account).await.unwrap();
        let session = Session::single(other.clone());
        t.engine.start(account, session, DEFAULT_POLL).unwrap();
        run_for(1).await;

        let mut chosen = Vec::new();
        for id in [t.account, account] {
            let mine = t.engine.read(move |s| {
                let ids = s.remote_ids(id)?;
                let mut messages = Vec::new();
                for row in s.threads(&Query::default(), all())? {
                    for (m, _) in s.thread(row.id)? {
                        if m.account == id {
                            messages.push(m.id);
                        }
                    }
                }
                assert_eq!(messages.len(), ids.len());
                Ok(messages)
            });
            chosen.extend(mine.await.unwrap());
        }
        for n in 1..=50 {
            let error = refusal();
            t.fake.script().apply_errors.insert(format!("m{n}"), error);
        }
        t.events();
        assert_eq!(t.engine.delete_forever(chosen).await.unwrap(), 100);
        assert!(shown(&t).await.is_empty(), "{server:?}: at once");
        run_for(600).await;
        assert_eq!(shown(&t).await, before, "{server:?}: all of them are back");
        assert_eq!(t.fake.listing().len(), 50, "{server:?}");
        assert!(other.listing().is_empty(), "{server:?}: the other account");
        assert!(stored(&t.engine, account).await.is_empty(), "{server:?}");
        let events = t.events();
        assert_eq!(messages(&events), 1, "{server:?}");
        assert!(events.contains(&Event::DeleteRefused {
            account: t.account,
            error: refusal(),
        }));
    }
}

fn all() -> Page {
    Page {
        before: None,
        limit: 500,
    }
}

/// A refusal does not stop the account: new mail comes, and the next delete of the same Message
/// can work (the person signed in again with the missing right).
#[tokio::test(start_paused = true)]
async fn a_refused_message_can_be_deleted_later() {
    for server in Server::ALL {
        let mut t = server.synced(vec![on(1, &["Trash"])]).await;
        t.fake.script().apply_answers.push_back(Err(refusal()));
        delete(&t, &["m1"]).await;
        run_for(1).await;
        assert_eq!(shown(&t).await, ["m1: Trash"], "{server:?}: it is back");
        t.fake.page(vec![on(2, &["INBOX"])], "c2", false);
        run_for(120).await;
        assert_eq!(shown(&t).await, ["m1: Trash", "m2: INBOX"], "{server:?}");
        assert_eq!(t.engine.account_state(t.account), Some(AccountState::Idle));

        delete(&t, &["m1"]).await;
        run_for(120).await;
        assert_eq!(t.fake.listing(), ["m2: INBOX"], "{server:?}");
        assert_eq!(shown(&t).await, ["m2: INBOX"], "{server:?}");
        assert_eq!(messages(&t.events()), 1, "{server:?}: only the refusal");
    }
}

/// A change that the person made before the delete goes to the server first, and it is there when
/// a refused delete gives the Message back.
#[tokio::test(start_paused = true)]
async fn an_earlier_change_goes_before_the_delete() {
    for server in Server::ALL {
        for refused in [false, true] {
            let t = server.synced(vec![on(1, &["Trash"])]).await;
            t.fake.script().down = Some(OFFLINE);
            let id = t.message_id(1).await;
            t.engine.set_flags(id, star()).await.unwrap();
            delete(&t, &["m1"]).await;
            if refused {
                t.fake
                    .script()
                    .apply_answers
                    .extend([Ok(()), Err(refusal())]);
            }
            online(&t).await;
            let sent = |action: &Action| matches!(action, Action::SetFlags { .. });
            assert!(sent(&t.fake.script().applied[0]), "{server:?}");
            if refused {
                let (_, m) = t.find_remote("m1").await;
                assert!(m.flags.starred, "{server:?}");
            } else {
                assert!(t.fake.listing().is_empty(), "{server:?}");
                assert!(shown(&t).await.is_empty(), "{server:?}");
            }
        }
    }
}

/// The server fails the same delete each time. In the end the Message comes back, and nothing
/// stays in the queue that could delete it later.
#[tokio::test(start_paused = true)]
async fn a_delete_that_always_fails_gives_the_message_back() {
    for server in Server::ALL {
        let mut t = server.synced(vec![on(1, &["Trash"])]).await;
        t.fake.script().apply_errors.insert("m1".into(), busy());
        delete(&t, &["m1"]).await;
        run_for(2 * 60 * 60).await;
        assert_eq!(t.fake.calls("apply").len(), MAX_ATTEMPTS as usize);
        assert_eq!(shown(&t).await, ["m1: Trash"], "{server:?}");
        assert_eq!(messages(&t.events()), 1, "{server:?}");
        let failed = t.engine.failed_actions(t.account).await.unwrap();
        assert!(failed.is_empty(), "{server:?}: {failed:?}");

        t.fake.script().apply_errors.clear();
        run_for(2 * 60 * 60).await;
        assert_eq!(t.fake.listing(), ["m1: Trash"], "{server:?}");
    }
}

/// The move to the trash in front of the permanent delete does not happen: refused, or failed for
/// good. The Message is still in the Inbox, so it stays.
#[tokio::test(start_paused = true)]
async fn a_message_that_did_not_reach_the_trash_stays() {
    for server in Server::ALL {
        for error in [refusal(), busy()] {
            let case = format!("{server:?}, {error}");
            let mut t = server.synced(vec![on(1, &["INBOX"])]).await;
            t.fake.script().down = Some(OFFLINE);
            let (thread, _) = t.find(1).await;
            t.engine.trash(thread).await.unwrap();
            delete(&t, &["m1"]).await;
            let refused = error == refusal();
            let times = if refused { 1 } else { MAX_ATTEMPTS as usize };
            let answers = std::iter::repeat_n(Err(error), times);
            t.fake.script().apply_answers.extend(answers);
            t.fake.script().down = None;
            run_for(2 * 60 * 60).await;
            assert_eq!(t.fake.listing(), ["m1: INBOX"], "{case}: on the server");
            // As before, a move that failed for good keeps the Message in the trash here.
            let place = if refused { "INBOX" } else { "Trash" };
            assert_eq!(shown(&t).await, [format!("m1: {place}")], "{case}: here");
            assert_eq!(messages(&t.events()), 1, "{case}");
            if refused {
                continue;
            }
            // The next delete is the person's retry of both.
            delete(&t, &["m1"]).await;
            run_for(2 * 60 * 60).await;
            assert!(t.fake.listing().is_empty(), "{case}: on the server");
            assert!(shown(&t).await.is_empty(), "{case}: in Hyperbox");
            assert_eq!(messages(&t.events()), 0, "{case}: again");
        }
    }
}

/// A Message in the trash and in another Folder: only its place in the trash goes, and it stays
/// in the list of the other Folder all the time. Gmail deletes the whole Message.
#[tokio::test(start_paused = true)]
async fn the_copy_in_another_folder_stays() {
    for server in Server::ALL {
        let mut t = server
            .synced(vec![on(1, &["Trash", "Shared"]), on(2, &["Shared"])])
            .await;
        t.fake.script().down = Some(OFFLINE);
        let id = t.message_id(1).await;
        delete(&t, &["m1"]).await;
        let left: &[&str] = match server {
            Gmail => &["m2: Shared"],
            Imap | Jmap => &["m1: Shared", "m2: Shared"],
        };
        assert_eq!(shown(&t).await, left, "{server:?}: at once");
        online(&t).await;
        assert_eq!(t.fake.listing(), left, "{server:?}: on the server");
        assert_eq!(shown(&t).await, left, "{server:?}: in Hyperbox");
        if server != Gmail {
            assert_eq!(t.message_id(1).await, id, "{server:?}: the same Message");
        }
        assert_eq!(messages(&t.events()), 0, "{server:?}");
    }
}

/// IMAP: the id names the copy in the trash, so it goes with that copy. The sync gives the
/// Message the id of the copy in the other Folder, and what the person did meanwhile goes there.
#[tokio::test(start_paused = true)]
async fn the_other_copy_takes_over_when_the_id_goes_with_the_trash() {
    let mut t = Imap.synced(vec![on(1, &["Trash", "Shared"])]).await;
    t.fake
        .seed(&[now_in("m1", &["Trash"]), copy("x1", 1, &["Shared"])]);
    t.fake.script().down = Some(OFFLINE);
    let id = t.message_id(1).await;
    delete(&t, &["m1"]).await;
    t.engine.set_flags(id, star()).await.unwrap();
    t.fake
        .page(vec![gone("m1"), copy("x1", 1, &["Shared"])], "c2", false);
    t.fake.seed(&[copy("m1", 1, &["Trash"])]);
    online(&t).await;
    assert_eq!(deleted_on(&t.fake), ["m1"]);
    assert_eq!(t.fake.listing(), ["x1: Shared"]);
    assert_eq!(shown(&t).await, ["x1: Shared"]);
    let (_, m) = t.find_remote("x1").await;
    assert_eq!(m.id, id, "the same Message");
    assert!(m.flags.starred);
    assert!(t.fake.remote("x1").unwrap().flags.starred, "on the server");
    assert_eq!(messages(&t.events()), 0);
}

/// What is not in the trash or Spam when the person confirms is not deleted, and neither is a
/// new email of the same thread.
#[tokio::test(start_paused = true)]
async fn only_the_chosen_messages_in_the_trash_go() {
    for server in Server::ALL {
        let in_thread = |n, on| new(n, on, Flags::default(), Some("thread"));
        let mut t = server
            .synced(vec![
                in_thread(1, &["Spam"]),
                in_thread(2, &["Spam"]),
                in_thread(3, &["INBOX"]),
            ])
            .await;
        // The question is open for the first two. Then one leaves Spam and a new one comes.
        let chosen = ids(&t, &["m1", "m2"]).await;
        t.fake.page(
            vec![now_in("m2", &["INBOX"]), in_thread(4, &["Spam"])],
            "c2",
            false,
        );
        t.engine.wake(t.account);
        run_for(1).await;
        assert_eq!(t.engine.delete_forever(chosen).await.unwrap(), 1);
        run_for(600).await;
        let left = ["m2: INBOX", "m3: INBOX", "m4: Spam"];
        assert_eq!(t.fake.listing(), left, "{server:?}: on the server");
        assert_eq!(shown(&t).await, left, "{server:?}: in Hyperbox");
        assert_eq!(deleted_on(&t.fake), ["m1"], "{server:?}");
        assert_eq!(messages(&t.events()), 0, "{server:?}");
    }
}

/// The server first says that the Message is gone, then that it is in another Folder. The delete
/// finds it outside the trash, so it shows there.
#[tokio::test(start_paused = true)]
async fn a_message_that_comes_back_elsewhere_while_its_delete_waits_shows_there() {
    for server in [Gmail, Jmap] {
        let mut t = server.synced(vec![on(1, &["Trash"])]).await;
        t.fake.script().apply_errors.insert("m1".into(), busy());
        delete(&t, &["m1"]).await;
        run_for(1).await;
        t.fake.page(vec![gone("m1")], "c2", false);
        t.engine.wake(t.account);
        run_for(1).await;
        t.fake.page(vec![on(1, &["INBOX"])], "c3", false);
        t.engine.wake(t.account);
        run_for(1).await;
        assert!(deleted_on(&t.fake).is_empty(), "{server:?}: still waits");

        t.fake.script().apply_errors.clear();
        t.fake.script().rechecked_changes = vec![now_in("m1", &["INBOX"])];
        online(&t).await;
        assert_eq!(deleted_on(&t.fake), ["m1"], "{server:?}");
        assert_eq!(t.fake.listing(), ["m1: INBOX"], "{server:?}");
        assert_eq!(shown(&t).await, ["m1: INBOX"], "{server:?}");
        assert_eq!(full_syncs(&t.fake), 1, "{server:?}: the first one");
        assert_eq!(messages(&t.events()), 0, "{server:?}");
    }
}

/// The copy that waits cannot be read. The app goes on, and when the server refuses the delete, a
/// full sync brings the Message back.
#[tokio::test(start_paused = true)]
async fn an_unreadable_copy_comes_back_with_a_full_sync() {
    for server in Server::ALL {
        let t = server
            .synced(vec![on(1, &["Trash"]), on(2, &["INBOX"])])
            .await;
        t.fake.script().down = Some(OFFLINE);
        delete(&t, &["m1"]).await;
        let queue = rusqlite::Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
        let changed = queue.execute("UPDATE deletes SET message = 'of a later version'", []);
        assert_eq!(changed.unwrap(), 1);
        t.fake.script().apply_answers.push_back(Err(refusal()));
        t.fake.full_page("c2");
        online(&t).await;
        let both = ["m1: Trash", "m2: INBOX"];
        assert_eq!(t.fake.listing(), both, "{server:?}");
        assert_eq!(shown(&t).await, both, "{server:?}");
        assert_eq!(full_syncs(&t.fake), 2, "{server:?}");
    }
}

/// The disk is full while the list leaves the store: the Messages before are deleted, and the
/// others stay, on the server too.
#[tokio::test(start_paused = true)]
async fn a_full_disk_stops_the_list_and_keeps_the_others() {
    for server in Server::ALL {
        let store = FailingStore::new();
        let full_disk = store.message_write_fails_for.clone();
        let mail = (1..=4).map(|n| on(n, &["Trash"])).collect();
        let t = setup_on(server.account(), server.with(mail), Box::new(store)).await;
        t.start();
        run_for(1).await;
        let chosen = ids(&t, &["m1", "m2", "m3"]).await;
        *full_disk.lock().unwrap() = Some("m2".into());
        let stopped = t.engine.delete_forever(chosen).await;
        assert!(matches!(stopped, Err(Error::Storage(_))), "{stopped:?}");
        *full_disk.lock().unwrap() = None;
        run_for(600).await;
        let left = ["m2: Trash", "m3: Trash", "m4: Trash"];
        assert_eq!(t.fake.listing(), left, "{server:?}: on the server");
        assert_eq!(shown(&t).await, left, "{server:?}: in Hyperbox");
        assert_eq!(deleted_on(&t.fake), ["m1"], "{server:?}");
    }
}

/// The disk is full when the server refuses the delete. The Message comes back when there is room
/// again.
#[tokio::test(start_paused = true)]
async fn a_refused_message_waits_for_room_on_the_disk() {
    for server in Server::ALL {
        let store = FailingStore::new();
        let full_disk = store.message_write_fails_for.clone();
        let fake = server.with(vec![on(1, &["Trash"])]);
        let t = setup_on(server.account(), fake, Box::new(store)).await;
        t.start();
        run_for(1).await;
        t.fake.script().apply_delay = Some(Duration::from_secs(5));
        t.fake.script().apply_answers.push_back(Err(refusal()));
        delete(&t, &["m1"]).await;
        *full_disk.lock().unwrap() = Some("m1".into());
        run_for(60).await;
        assert_eq!(t.fake.calls("apply").len(), 1, "{server:?}");
        *full_disk.lock().unwrap() = None;
        run_for(600).await;
        assert_eq!(t.fake.listing(), ["m1: Trash"], "{server:?}");
        assert_eq!(shown(&t).await, ["m1: Trash"], "{server:?}");
    }
}

/// The process ends between the two databases, at each place where a permanent delete writes to
/// the mail store: at the confirm, after the answer of the server, and when a refused Message
/// comes back. The next start finishes what the first one saved.
#[tokio::test(start_paused = true)]
async fn a_process_exit_between_the_two_databases_keeps_the_list() {
    const CUT: &str = "HYPERBOX_TEST_DELETE_CUT";
    const DIR: &str = "HYPERBOX_TEST_DELETE_DIR";
    const EXIT_AT_WRITE: i32 = 73;

    if let Some(dir) = std::env::var_os(DIR) {
        let dir = std::path::PathBuf::from(dir);
        let cut = std::env::var(CUT).unwrap();
        let server = *Server::ALL
            .iter()
            .find(|server| cut.starts_with(&format!("{server:?}")))
            .unwrap();
        let at_end = cut.ends_with("after");
        let armed = Arc::new(AtomicBool::new(false));
        let mut store = FailingStore::on(dir.join("mail.sqlite3"));
        let hook_armed = armed.clone();
        store.message_write_hook = Some(Box::new(move |id, after| {
            if hook_armed.load(Ordering::SeqCst) && id == "m2" && after == at_end {
                std::process::exit(EXIT_AT_WRITE);
            }
        }));
        let queue = dir.join("queue.sqlite3");
        let engine = Engine::open(Box::new(store), queue, DEFAULT_UNDO_WINDOW)
            .await
            .unwrap();
        let account = engine.add_account(server.account()).await.unwrap();
        let elsewhere = cut.contains("answer");
        let second: &[&str] = if elsewhere {
            &["Trash", "Shared"]
        } else {
            &["Trash"]
        };
        let fake = server.with(vec![on(1, &["Trash"]), on(2, second), on(3, &["Trash"])]);
        engine
            .start(account, Session::single(fake.clone()), DEFAULT_POLL)
            .unwrap();
        run_for(1).await;
        let chosen = engine
            .read(|s| {
                let rows = s.threads(&Query::default(), all())?;
                let mut chosen = Vec::new();
                for row in rows {
                    chosen.extend(s.thread(row.id)?.into_iter().map(|(m, _)| m));
                }
                chosen.retain(|m| m.remote_id != "m3");
                chosen.sort_by(|a, b| a.remote_id.cmp(&b.remote_id));
                Ok(chosen.into_iter().map(|m| m.id).collect())
            })
            .await
            .unwrap();
        fake.script().apply_delay = Some(Duration::from_secs(5));
        fake.seed(&[now_in("m2", &["Trash"])]);
        if cut.contains("refused") {
            fake.script().apply_errors.insert("m2".into(), refusal());
        }
        armed.store(cut.contains("confirm"), Ordering::SeqCst);
        engine.delete_forever(chosen).await.unwrap();
        armed.store(true, Ordering::SeqCst);
        run_for(60).await;
        panic!("did not reach {cut}");
    }

    for server in Server::ALL {
        for step in ["confirm", "answer", "refused"] {
            for moment in ["before", "after"] {
                // After the answer there is something to write only for a Message that was also
                // in another Folder at the confirm. Gmail took it out at once, and IMAP leaves
                // it to the next sync.
                if step == "answer" && server != Jmap {
                    continue;
                }
                let cut = format!("{server:?}-{step}-{moment}");
                let dir = tempfile::tempdir().unwrap();
                let test = "a_process_exit_between_the_two_databases_keeps_the_list";
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", test, "--nocapture"])
                    .env(DIR, dir.path())
                    .env(CUT, &cut)
                    .output()
                    .unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(EXIT_AT_WRITE),
                    "{cut}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );

                let engine = open(&dir, &dir).await;
                let account = engine.read(|s| Ok(s.accounts()?[0].id)).await.unwrap();
                let left: &[&str] = match step {
                    "refused" => &["m2: Trash", "m3: Trash"],
                    _ => &["m3: Trash"],
                };
                let at_start: &[&str] = match (step, moment) {
                    ("answer", "before") => &["m2: Shared", "m3: Trash"],
                    _ => left,
                };
                assert_eq!(stored(&engine, account).await, at_start, "{cut}: offline");
                let fake = server.with(vec![]);
                fake.seed(&match step {
                    "confirm" => (1..=3).map(|n| on(n, &["Trash"])).collect::<Vec<_>>(),
                    "answer" => vec![on(3, &["Trash"])],
                    _ => vec![on(2, &["Trash"]), on(3, &["Trash"])],
                });
                engine
                    .start(account, Session::single(fake.clone()), DEFAULT_POLL)
                    .unwrap();
                run_for(600).await;
                assert_eq!(fake.listing(), left, "{cut}: on the server");
                assert_eq!(stored(&engine, account).await, left, "{cut}: in Hyperbox");
                assert_eq!(rows(&dir, "actions"), 0, "{cut}: jobs");
                assert_eq!(rows(&dir, "deletes"), 0, "{cut}: copies");
            }
        }
    }
}

/// An account that is removed takes its waiting deletes and their copies with it.
#[tokio::test(start_paused = true)]
async fn a_removed_account_leaves_no_copy() {
    let t = Gmail.synced(vec![on(1, &["Trash"])]).await;
    t.fake.script().down = Some(OFFLINE);
    delete(&t, &["m1"]).await;
    t.engine.remove_account(t.account).await.unwrap();
    assert_eq!(rows(&t.dir, "deletes"), 0);
}
