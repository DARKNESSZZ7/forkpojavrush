//! Archive, delete, move and their undo: what they mean on each account type, and the same for
//! many Threads in one change ([`Engine::change`]).

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::*;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{Account, AccountId, Flags, FolderId, FolderRole, ThreadId};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Action, Change as Remote, RemoteFolder};
use hyperbox_core::contract::store::Store;
use hyperbox_sync::{Change, DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event, Moved};

/// The folders of each account type. Gmail lists its archive as All Mail, which is no folder here.
fn folders(gmail: bool) -> Vec<RemoteFolder> {
    let mut folders = if gmail {
        gmail_folders()
    } else {
        imap_folders()
    };
    folders.push(folder(
        if gmail { "DRAFT" } else { "Drafts" },
        "Drafts",
        Some(FolderRole::Drafts),
    ));
    folders
}

type Kind = (&'static str, fn() -> Account);

const KINDS: [Kind; 4] = [
    ("Gmail", gmail_account),
    ("IMAP", imap_account),
    ("Outlook", outlook_account),
    ("Fastmail", fastmail_account),
];

/// The name of a folder on Gmail.
fn on_gmail(name: &str) -> &str {
    match name {
        "Sent" => "SENT",
        "Drafts" => "DRAFT",
        "Trash" => "TRASH",
        "Travel" => "Label_1",
        name => name,
    }
}

/// Message `n` of Thread `t-<thread>`, in `places` ("INBOX, Travel").
fn message(n: u32, thread: u32, places: &str, gmail: bool) -> Remote {
    let places = places.split(", ").filter(|p| !p.is_empty());
    let places: Vec<&str> = places
        .filter(|p| !(gmail && *p == "Archive"))
        .map(|p| if gmail { on_gmail(p) } else { p })
        .collect();
    let flags = Flags {
        draft: places.iter().any(|p| ["Drafts", "DRAFT"].contains(p)),
        ..Flags::default()
    };
    new(n, &places, flags, Some(&format!("t-{thread}")))
}

/// The folders of each Message in the store, by its Message-ID header, in one line.
async fn here(t: &Setup) -> Vec<String> {
    let account = t.account;
    let read = move |store: &dyn Store| {
        let names = store.folders(account)?;
        let name = |id: &FolderId| names.iter().find(|f| f.id == *id).unwrap();
        let mut found = Vec::new();
        for thread in threads_of(store)? {
            for (m, _) in store.thread(thread)? {
                let mut own: Vec<_> = m
                    .folders
                    .iter()
                    .map(|f| name(f).remote_id.clone())
                    .collect();
                own.sort();
                found.push(line(m.message_id.as_deref(), &own));
            }
        }
        found.sort();
        Ok(found)
    };
    t.engine.read(read).await.unwrap()
}

/// The same on the server.
fn there(t: &Setup) -> Vec<String> {
    let script = t.fake.script();
    let messages = script.server.values().map(|m| {
        let mut own = m.folders.clone();
        own.sort();
        let raw = String::from_utf8_lossy(&m.raw);
        let id = raw.lines().find_map(|l| l.strip_prefix("Message-ID: "));
        line(id.map(|i| i.trim_matches(['<', '>'])), &own)
    });
    let mut messages: Vec<String> = messages.collect();
    messages.sort();
    messages
}

fn line(id: Option<&str>, folders: &[String]) -> String {
    let id = id.unwrap().trim_start_matches("msg-");
    let n: u32 = id.split('@').next().unwrap().parse().unwrap();
    format!("{n:04} {}", folders.join(" "))
}

fn threads_of(store: &dyn Store) -> Result<Vec<ThreadId>, Error> {
    let mut threads = Vec::new();
    for account in store.accounts()? {
        threads.extend(store.threads_for_remote(account.id, &store.remote_ids(account.id)?)?);
    }
    threads.sort();
    threads.dedup();
    Ok(threads)
}

/// An engine that has `mail`: for each Thread the places of its Messages.
async fn synced(account: Account, mail: &[Vec<&str>]) -> Setup {
    synced_with(account, mail, Ids::Stable).await
}

async fn synced_with(account: Account, mail: &[Vec<&str>], ids: Ids) -> Setup {
    let gmail = account.semantics.no_folder;
    let fake = Fake::new(folders(gmail));
    fake.script().labels = gmail;
    fake.script().ids = ids;
    let mut n = 0;
    let mut messages = Vec::new();
    for (thread, places) in (1..).zip(mail) {
        for places in places {
            n += 1;
            messages.push(message(n, thread, places, gmail));
        }
    }
    fake.page(messages, "c1", false);
    let t = setup(account, fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn threads(engine: &Engine) -> Vec<ThreadId> {
    engine.read(threads_of).await.unwrap()
}

async fn one(engine: &Engine, change: Change) -> Result<Vec<Moved>, Error> {
    engine.change(vec![change]).await?.pop().unwrap()
}

/// The change that takes `change` back, which did `done`.
fn undo(change: &Change, done: Vec<Moved>) -> Change {
    match change {
        Change::Trash(_) => Change::Restore {
            messages: done.into_iter().map(|m| (m.message, m.left)).collect(),
        },
        Change::Archive(_) => Change::Back {
            to: None,
            messages: done,
        },
        Change::Move { to, .. } => Change::Back {
            to: Some(*to),
            messages: done,
        },
        other => panic!("{other:?}"),
    }
}

/// A Thread with mail in the Inbox, in two folders, archived, sent, a draft and deleted mail:
/// where each one is after an archive and after a delete, here and on the server, and that an undo
/// gives each one its own folders back.
#[tokio::test(start_paused = true)]
async fn archive_and_delete_mean_the_same_as_always_on_each_account_type() {
    let mail = vec![
        "INBOX",
        "INBOX, Travel",
        "Archive",
        "Sent",
        "Drafts",
        "Trash",
    ];
    let trash = |name: &str| {
        (1..=6)
            .map(|n| format!("000{n} {name}"))
            .collect::<Vec<_>>()
    };
    for (kind, account) in KINDS {
        for action in [Change::Archive as fn(ThreadId) -> Change, Change::Trash] {
            let mail = match kind {
                // One folder for each message.
                "Outlook" => mail.iter().map(|p| p.split(", ").next().unwrap()).collect(),
                _ => mail.clone(),
            };
            let t = synced(account(), &[mail]).await;
            let change = action(threads(&t.engine).await[0]);
            let before = here(&t).await;
            let expected = match (&change, kind) {
                (Change::Trash(_), "Gmail") => trash("TRASH").join(", "),
                (Change::Trash(_), _) => trash("Trash").join(", "),
                (_, "Gmail") => {
                    "0001 , 0002 Label_1, 0003 , 0004 SENT, 0005 DRAFT, 0006 TRASH".into()
                }
                (_, "Outlook") => {
                    "0001 Archive, 0002 Archive, 0003 Archive, 0004 Sent, 0005 Drafts, 0006 Trash"
                        .into()
                }
                _ => "0001 Archive, 0002 Archive Travel, 0003 Archive, 0004 Sent, 0005 Drafts, \
                      0006 Trash"
                    .to_owned(),
            };
            let done = one(&t.engine, change.clone()).await.unwrap();
            assert_eq!(here(&t).await.join(", "), expected, "{kind}: {change:?}");
            run_for(5).await;
            assert_eq!(here(&t).await.join(", "), expected, "{kind}: {change:?}");
            assert_eq!(there(&t).join(", "), expected, "{kind}: {change:?}");

            one(&t.engine, undo(&change, done)).await.unwrap();
            run_for(5).await;
            assert_eq!(here(&t).await, before, "{kind}: undo of {change:?}");
            // The server fills Sent and Drafts of Gmail itself; the fake does not.
            if kind != "Gmail" || matches!(change, Change::Archive(_)) {
                assert_eq!(there(&t), before, "{kind}: undo of {change:?}");
            }
        }
    }
}

/// Gmail over IMAP archives to All Mail, which holds each Message: the undo gives the Inbox back
/// and takes nothing out of All Mail.
#[tokio::test(start_paused = true)]
async fn the_undo_of_an_archive_leaves_all_mail_whole() {
    let all_mail = "[Gmail]/All Mail";
    let fake = Fake::new(vec![
        folder("INBOX", "Inbox", Some(FolderRole::Inbox)),
        folder(all_mail, "All Mail", Some(FolderRole::All)),
    ]);
    let mail = vec![
        message(1, 1, "INBOX", false),
        message(2, 1, "INBOX, [Gmail]/All Mail", false),
    ];
    fake.page(mail, "c1", false);
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;
    let archive = Change::Archive(threads(&t.engine).await[0]);
    let done = one(&t.engine, archive.clone()).await.unwrap();
    run_for(5).await;
    assert_eq!(
        here(&t).await,
        ["0001 [Gmail]/All Mail", "0002 [Gmail]/All Mail"]
    );
    one(&t.engine, undo(&archive, done)).await.unwrap();
    run_for(5).await;
    let both = ["0001 INBOX [Gmail]/All Mail", "0002 INBOX [Gmail]/All Mail"];
    assert_eq!(here(&t).await, both);
    assert_eq!(there(&t), both);
}

/// IMAP, Outlook and Fastmail have no archive without a folder for it.
#[tokio::test(start_paused = true)]
async fn an_account_without_an_archive_folder_refuses() {
    for (kind, account) in KINDS {
        let account = account();
        let gmail = account.semantics.no_folder;
        let mut folders = folders(gmail);
        folders.retain(|f| f.role != Some(FolderRole::Archive));
        let fake = Fake::new(folders);
        fake.page(vec![message(1, 1, "INBOX", gmail)], "c1", false);
        let t = setup(account, fake).await;
        t.start();
        run_for(1).await;
        let thread = threads(&t.engine).await[0];
        let archived = t.engine.archive(thread).await;
        run_for(5).await;
        let sent = t.fake.script().applied.clone();
        if gmail {
            archived.unwrap();
            assert!(matches!(sent[..], [Action::Move { .. }]), "{kind}");
        } else {
            assert!(matches!(archived, Err(Error::Invalid(_))), "{kind}");
            assert!(sent.is_empty(), "{kind}");
        }
    }
}

/// A random list of actions, each on some of the Threads, and undos of some: one change for all of
/// them, or one for each Thread. The store and the server are the same after each.
#[tokio::test(start_paused = true)]
async fn one_change_for_many_threads_does_the_same_as_one_for_each() {
    const PLACES: [&str; 8] = [
        "INBOX",
        "INBOX",
        "INBOX, Travel",
        "Archive",
        "Travel",
        "Sent",
        "Drafts",
        "Trash",
    ];
    for seed in 0..25 {
        let mut rng = fastrand::Rng::with_seed(seed);
        let (kind, account) = KINDS[rng.usize(..KINDS.len())];
        let outlook = kind == "Outlook";
        let mail: Vec<Vec<&str>> = (0..rng.usize(2..12))
            .map(|_| {
                let place = |_| {
                    let place = PLACES[rng.usize(..PLACES.len())];
                    if outlook {
                        place.split(", ").next().unwrap()
                    } else {
                        place
                    }
                };
                (0..1 + seed as usize % 4).map(place).collect()
            })
            .collect();
        let ids = if kind == "IMAP" && rng.bool() {
            Ids::Copyuid
        } else {
            Ids::Stable
        };
        let many = synced_with(account(), &mail, ids).await;
        let each = synced_with(account(), &mail, ids).await;
        let all = threads(&many.engine).await;
        assert_eq!(threads(&each.engine).await, all);
        let travel = many
            .folder_id(if kind == "Gmail" { "Label_1" } else { "Travel" })
            .await;

        let mut undos: Vec<Vec<Change>> = Vec::new();
        for step in 0..12 {
            let at = format!("seed {seed}, {kind}, step {step}");
            let down = rng.bool().then(|| Error::Offline(String::new()));
            for t in [&many, &each] {
                t.fake.script().down = down.clone();
            }
            let action = rng.u8(..5);
            let changes: Vec<Change> = if action == 4 && !undos.is_empty() {
                undos.swap_remove(rng.usize(..undos.len()))
            } else {
                let some = all.iter().copied().filter(|_| rng.u8(..3) > 0);
                let change = |thread| match action {
                    0 | 4 => Change::Archive(thread),
                    1 => Change::Trash(thread),
                    // On Gmail it also gives deleted mail the Inbox label, and an undo of the
                    // delete then leaves that label on the server: a fault of its own.
                    2 if kind != "Gmail" => Change::Unarchive(thread),
                    _ => Change::Move {
                        thread,
                        to: travel,
                        from: None,
                    },
                };
                some.map(change).collect()
            };
            let together = many.engine.change(changes.clone()).await.unwrap();
            let mut alone = Vec::new();
            for change in &changes {
                alone.push(one(&each.engine, change.clone()).await);
            }
            assert_eq!(together, alone, "{at}");
            assert_eq!(here(&many).await, here(&each).await, "{at}");
            if action < 4 && action != 2 {
                let mut back = Vec::new();
                for (change, done) in changes.iter().zip(together) {
                    if let Ok(done) = done
                        && !done.is_empty()
                    {
                        back.push(undo(change, done));
                    }
                }
                undos.push(back);
            }
            if rng.bool() {
                run_for(rng.u64(1..30)).await;
            }
        }
        for t in [&many, &each] {
            t.fake.script().down = None;
        }
        run_for(600).await;
        let end = here(&many).await;
        assert_eq!(end, here(&each).await, "seed {seed}, {kind}");
        assert_eq!(there(&many), there(&each), "seed {seed}, {kind}");
        // The server fills Sent and Drafts of Gmail itself; the fake does not.
        if kind != "Gmail" {
            assert_eq!(end, there(&many), "seed {seed}, {kind}");
        }
    }
}

/// Three Accounts, each with its server.
struct Three {
    engine: Engine,
    accounts: Vec<AccountId>,
    servers: Vec<Arc<Fake>>,
}

const THREE: [fn() -> Account; 3] = [gmail_account, imap_account, outlook_account];

async fn open(dir: &Path, store: Box<dyn Store>) -> Engine {
    Engine::open(store, dir.join("queue.sqlite3"), DEFAULT_UNDO_WINDOW)
        .await
        .unwrap()
}

/// `count` Threads in the Inbox of each Account.
async fn three(dir: &Path, store: Box<dyn Store>, count: u32) -> Three {
    let engine = open(dir, store).await;
    let (mut accounts, mut servers) = (Vec::new(), Vec::new());
    for account in THREE {
        let account = account();
        let server = Fake::new(folders(account.semantics.no_folder));
        server.page((1..=count).map(inbox).collect(), "c1", false);
        let id = engine.add_account(account).await.unwrap();
        let session = Session::single(server.clone());
        engine.start(id, session, DEFAULT_POLL).unwrap();
        accounts.push(id);
        servers.push(server);
    }
    run_for(1).await;
    Three {
        engine,
        accounts,
        servers,
    }
}

/// How many Messages of each Account are in its Inbox.
async fn in_inbox(engine: &Engine, accounts: &[AccountId]) -> Vec<usize> {
    let accounts = accounts.to_vec();
    let read = move |store: &dyn Store| {
        let mut counts = Vec::new();
        for account in accounts {
            let mut n = 0;
            for id in store.remote_ids(account)? {
                let (_, own) = store.message_state(account, &id)?.unwrap();
                let folders = store.folders(account)?;
                let inbox = folders.iter().find(|f| f.role == Some(FolderRole::Inbox));
                n += usize::from(own.contains(&inbox.unwrap().id));
            }
            counts.push(n);
        }
        Ok(counts)
    };
    engine.read(read).await.unwrap()
}

fn on_server(server: &Fake, folder: &str) -> usize {
    let script = server.script();
    let inside = |m: &&hyperbox_conformance::mail::Remote| m.folders.iter().any(|f| f == folder);
    script.server.values().filter(inside).count()
}

#[tokio::test(start_paused = true)]
async fn the_writes_and_the_events_do_not_grow_with_the_threads() {
    for count in [2, 250] {
        let dir = tempfile::tempdir().unwrap();
        let writes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&writes);
        let mut store = FailingStore::new();
        store.edits_write_hook = Some(Box::new(move |_, _, after| {
            counted.fetch_add(usize::from(after), Ordering::Relaxed);
        }));
        let t = three(dir.path(), Box::new(store), count).await;
        for server in &t.servers {
            server.script().down = Some(Error::Offline(String::new()));
        }
        run_for(1).await;
        let all = threads(&t.engine).await;
        let mut events = t.engine.events();
        let changes = all.into_iter().map(Change::Archive).collect();
        let done = t.engine.change(changes).await.unwrap();
        assert!(done.iter().all(|d| d.as_ref().is_ok_and(|m| m.len() == 1)));
        assert_eq!(writes.load(Ordering::Relaxed), 3, "one for each account");
        let mut changed = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let Event::ThreadsChanged { account } = event {
                changed.push(account);
            }
        }
        assert_eq!(changed, t.accounts, "one for each account");
        assert_eq!(in_inbox(&t.engine, &t.accounts).await, [0; 3]);
        t.engine.shutdown().await;
    }
}

/// The disk is full at the second Account: nothing of it changes, here or on its server.
#[tokio::test(start_paused = true)]
async fn a_full_disk_changes_all_threads_of_an_account_or_none() {
    let dir = tempfile::tempdir().unwrap();
    let store = FailingStore::new();
    let fails: Arc<Mutex<Option<AccountId>>> = Arc::clone(&store.edits_fail_for);
    let t = three(dir.path(), Box::new(store), 4).await;
    *fails.lock().unwrap() = Some(t.accounts[1]);
    let all = threads(&t.engine).await;
    let done = t
        .engine
        .change(all.into_iter().map(Change::Trash).collect());
    let done = done.await.unwrap();
    let count = |ok: bool| done.iter().filter(|d| d.is_ok() == ok).count();
    // The accounts after a refusal do not change.
    assert_eq!((count(true), count(false)), (4, 8));
    assert!(
        done.iter()
            .flat_map(|d| d.as_ref().err())
            .all(|e| matches!(e, Error::Storage(_)))
    );
    assert_eq!(in_inbox(&t.engine, &t.accounts).await, [0, 4, 4]);

    *fails.lock().unwrap() = None;
    run_for(600).await;
    assert_eq!(in_inbox(&t.engine, &t.accounts).await, [0, 4, 4]);
    let left: Vec<_> = t.servers.iter().map(|s| on_server(s, "INBOX")).collect();
    assert_eq!(left, [0, 4, 4]);
}

/// One Thread that cannot change says why, and the others change.
#[tokio::test(start_paused = true)]
async fn a_thread_that_cannot_change_does_not_stop_the_others() {
    let mail = [vec!["INBOX"], vec!["Drafts"], vec!["INBOX"]];
    let t = synced(imap_account(), &mail).await;
    let all = threads(&t.engine).await;
    let travel = t.folder_id("Travel").await;
    let change = |&thread| Change::Move {
        thread,
        to: travel,
        from: None,
    };
    let mut changes: Vec<Change> = all.iter().map(change).collect();
    changes.push(Change::Archive(ThreadId(9999)));
    let done = t.engine.change(changes).await.unwrap();
    assert!(matches!(
        done[..],
        [
            Ok(_),
            Err(Error::Invalid(_)),
            Ok(_),
            Err(Error::NotFound(_))
        ]
    ));
    run_for(5).await;
    assert_eq!(there(&t), ["0001 Travel", "0002 Drafts", "0003 Travel"]);
}

/// The process ends in the middle, in a child of this test. After the restart each Message is
/// archived and its server gets that once.
#[tokio::test(start_paused = true)]
async fn a_process_exit_in_the_middle_finishes_after_the_restart() {
    const CUT: &str = "HYPERBOX_TEST_THREADS_CUT";
    const DIR: &str = "HYPERBOX_TEST_THREADS_DIR";
    const EXIT: i32 = 73;
    const COUNT: u32 = 30;

    if let Some(dir) = std::env::var_os(DIR) {
        let dir = std::path::PathBuf::from(dir);
        let cut = std::env::var(CUT).unwrap();
        let armed = Arc::new(AtomicBool::new(false));
        let is_armed = Arc::clone(&armed);
        let mut store = FailingStore::on(dir.join("mail.sqlite3"));
        let write = AtomicUsize::new(0);
        let at = cut.clone();
        store.edits_write_hook = Some(Box::new(move |_, _, after| {
            if !is_armed.load(Ordering::SeqCst) {
                return;
            }
            let write = write.fetch_add(usize::from(!after), Ordering::SeqCst);
            let here = match at.as_str() {
                "journal" => write == 0 && !after,
                "first account" => write == 1 && after,
                "store" => write == 3 && after,
                _ => false,
            };
            if here {
                std::process::exit(EXIT);
            }
        }));
        let t = three(&dir, Box::new(store), COUNT).await;
        for server in &t.servers {
            server.script().groups = false;
            server.script().apply_delay = Some(std::time::Duration::from_secs(1));
        }
        let all = threads(&t.engine).await;
        armed.store(true, Ordering::SeqCst);
        let changes = all.into_iter().map(Change::Archive).collect();
        t.engine.change(changes).await.unwrap();
        assert_eq!(cut, "half");
        run_for(u64::from(COUNT / 2)).await;
        let sent = t
            .servers
            .iter()
            .map(|s| COUNT as usize - on_server(s, "INBOX"));
        let sent: Vec<usize> = sent.collect();
        assert!(
            sent.iter().all(|n| (1..COUNT as usize).contains(n)),
            "{sent:?}"
        );
        std::fs::write(dir.join("sent"), serde_json::to_string(&sent).unwrap()).unwrap();
        std::process::exit(EXIT);
    }

    for cut in ["journal", "first account", "store", "half"] {
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_process_exit_in_the_middle_finishes_after_the_restart",
                "--nocapture",
            ])
            .env(DIR, dir.path())
            .env(CUT, cut)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(EXIT),
            "{cut}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let sent = std::fs::read_to_string(dir.path().join("sent"));
        let sent: Vec<usize> = sent.map_or(vec![0; 3], |s| serde_json::from_str(&s).unwrap());
        let engine = open(dir.path(), file_store(&dir)).await;
        let accounts = engine.read(|s| s.accounts()).await.unwrap();
        let accounts: Vec<AccountId> = accounts.iter().map(|a| a.id).collect();
        assert_eq!(in_inbox(&engine, &accounts).await, [0; 3], "{cut}");
        for ((account, make), sent) in accounts.iter().zip(THREE).zip(sent) {
            let gmail = make().semantics.no_folder;
            let server = Fake::new(folders(gmail));
            server.seed(&(1..=COUNT).map(inbox).collect::<Vec<_>>());
            // What the server did before the end.
            let archived: Vec<Remote> = (1..=sent)
                .map(|n| Remote::Folders {
                    remote_id: format!("m{n}"),
                    folders: if gmail {
                        vec![]
                    } else {
                        vec!["Archive".into()]
                    },
                })
                .collect();
            server.seed(&archived);
            let session = Session::single(server.clone());
            engine.start(*account, session, DEFAULT_POLL).unwrap();
            run_for(120).await;
            assert_eq!(on_server(&server, "INBOX"), 0, "{cut}");
            assert_eq!(server.script().server.len(), COUNT as usize, "{cut}");
            // One that was on its way at the end can go again.
            let applied = server.script().applied.len();
            let rest = COUNT as usize - sent;
            assert!(
                (rest..=rest + 1).contains(&applied),
                "{cut}: {applied}, {rest}"
            );
        }
        assert_eq!(in_inbox(&engine, &accounts).await, [0; 3], "{cut}");
        engine.shutdown().await;
    }
}

/// Half of the archive is on the server when the undo comes, and a new Message came into each
/// Thread since: each Message is where it was, and the new one stays.
#[tokio::test(start_paused = true)]
async fn an_undo_in_the_middle_gives_each_message_its_own_folders_back() {
    const COUNT: u32 = 20;
    for (kind, account) in KINDS {
        for sent in [0, COUNT / 2, COUNT] {
            let mut places = vec!["INBOX", "Archive"];
            if kind == "Outlook" || kind == "IMAP" {
                places.push("Travel");
            } else {
                places.push("INBOX, Travel");
            }
            let mail: Vec<Vec<&str>> = (0..COUNT).map(|_| places.clone()).collect();
            let gmail = kind == "Gmail";
            let t = synced(account(), &mail).await;
            let before = here(&t).await;
            let down = Some(Error::Offline(String::new()));
            t.fake.script().groups = false;
            t.fake.script().apply_delay = Some(std::time::Duration::from_secs(1));
            if sent == 0 {
                t.fake.script().down = down;
            }
            let all = threads(&t.engine).await;
            let changes: Vec<Change> = all.into_iter().map(Change::Archive).collect();
            let done = t.engine.change(changes.clone()).await.unwrap();
            run_for(u64::from(sent) * 3).await;
            let count = t.fake.script().applied.len();
            let arrived: Vec<Remote> = (1..=COUNT)
                .map(|n| message(100 + n, n, "INBOX", gmail))
                .collect();
            t.fake.page(arrived, "c2", false);
            t.fake.script().apply_delay = None;
            let mut back = Vec::new();
            for (change, done) in changes.iter().zip(done) {
                back.push(undo(change, done.unwrap()));
            }
            for undone in t.engine.change(back).await.unwrap() {
                undone.unwrap();
            }
            t.fake.script().down = None;
            t.engine.wake(t.account);
            run_for(600).await;
            let mut expected = before;
            expected.extend((1..=COUNT).map(|n| format!("{:04} INBOX", 100 + n)));
            assert_eq!(here(&t).await, expected, "{kind}, {count} sent");
            assert_eq!(there(&t), expected, "{kind}, {count} sent");
            if sent == 0 {
                assert_eq!(t.fake.script().applied.len(), 0, "{kind}: nothing to send");
            }
        }
    }
}
