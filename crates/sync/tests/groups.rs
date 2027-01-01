//! Equal changes of many Messages go to the source in one call: how large the groups are, and what
//! each answer does to each Message.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{
    AccountId, Address, Draft, FlagChanges, Flags, MessageId, ThreadId,
};
use hyperbox_core::contract::query::{Query, parse_search};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Action, Changes, Priority, SyncCursor};
use hyperbox_core::contract::store::Page;
use hyperbox_sync::{AccountState, DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event, MAX_ATTEMPTS};
use rusqlite::Connection;
use tokio::time::{Instant, sleep, timeout};

/// Longer than all tries of a job together.
const ALL_TRIES: u64 = 24 * 60 * 60;

fn id(n: u32) -> String {
    format!("m{n}")
}

fn archive(n: u32) -> Action {
    Action::Move {
        remote_id: id(n),
        add: vec!["Archive".into()],
        remove: vec!["INBOX".into()],
    }
}

fn star(n: u32, on: bool) -> Action {
    Action::SetFlags {
        remote_id: id(n),
        changes: FlagChanges {
            starred: Some(on),
            ..FlagChanges::default()
        },
    }
}

fn refused() -> Error {
    Error::Rejected("the server takes no mail there".into())
}

fn bug() -> Error {
    Error::Server {
        message: "[SERVERBUG] internal error".into(),
        retry_after: None,
    }
}

/// An IMAP Account after its first sync, with Messages 1 to `n` in the Inbox.
async fn synced(n: u32, ids: Ids) -> Setup {
    let fake = Fake::new(imap_folders());
    fake.page((1..=n).map(inbox).collect(), "c1", false);
    fake.script().ids = ids;
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;
    t
}

fn queue(t: &Setup) -> Connection {
    Connection::open(t.dir.path().join("queue.sqlite3")).unwrap()
}

/// Puts the changes into the queue in one step, without a change in the store.
fn wait_in_queue(t: &Setup, changes: impl Iterator<Item = Action>) {
    let mut queue = queue(t);
    let tx = queue.transaction().unwrap();
    for change in changes {
        let job = serde_json::json!({ "Apply": change }).to_string();
        tx.execute(
            "INSERT INTO actions (account, remote_id, job) VALUES (?, ?, ?)",
            rusqlite::params![t.account.0, target(&change), job],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

/// The Thread and the id of each Message, by `remote_id`.
async fn mail(engine: &Engine) -> HashMap<String, (ThreadId, MessageId)> {
    let page = Page {
        before: None,
        limit: 10_000,
    };
    engine
        .read(move |store| {
            let mut mail = HashMap::new();
            for row in store.threads(&Query::default(), page)? {
                for (meta, _) in store.thread(row.id)? {
                    mail.insert(meta.remote_id, (row.id, meta.id));
                }
            }
            Ok(mail)
        })
        .await
        .unwrap()
}

/// The person does this to Messages 1 to `n` while the server is away, and then it is back.
async fn change_all(t: &Setup, n: u32, change: Change) {
    t.fake.script().down = Some(Error::Offline("no network".into()));
    let mail = mail(&t.engine).await;
    for n in 1..=n {
        let (thread, message) = mail[&id(n)];
        match change {
            Change::Star => {
                let Action::SetFlags { changes, .. } = star(n, true) else {
                    unreachable!()
                };
                t.engine.set_flags(message, changes).await.unwrap();
            }
            Change::Archive => t.engine.archive(thread).await.unwrap(),
            Change::Trash => t.engine.trash(thread).await.unwrap(),
        }
    }
    // The loop saw every change, and waits for the server.
    run_for(1).await;
    let mut script = t.fake.script();
    script.down = None;
    script.calls.clear();
    script.group_sizes.clear();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Star,
    Archive,
    Trash,
}

fn waiting(t: &Setup) -> i64 {
    queue(t)
        .query_row("SELECT count(*) FROM actions", [], |r| r.get(0))
        .unwrap()
}

fn sizes(fake: &Fake) -> Vec<usize> {
    let script = fake.script();
    script.group_sizes.iter().map(|(size, _)| *size).collect()
}

/// How many times each Message was changed on the server.
fn times(fake: &Fake) -> BTreeMap<String, usize> {
    let mut times = BTreeMap::new();
    for action in &fake.script().applied {
        *times.entry(target(action).to_owned()).or_default() += 1;
    }
    times
}

/// Lets the engine run for `secs`, and gives its events.
async fn listen(t: &mut Setup, secs: u64) -> Vec<Event> {
    let mut events = t.events();
    for _ in 0..secs.div_ceil(60) {
        run_for(60).await;
        events.extend(t.events());
    }
    events
}

fn failures(events: &[Event]) -> usize {
    let failed = |e: &&Event| matches!(e, Event::ActionFailed { .. });
    events.iter().filter(failed).count()
}

fn changed(events: &[Event]) -> usize {
    let changed = |e: &&Event| matches!(e, Event::ThreadsChanged { .. });
    events.iter().filter(changed).count()
}

#[tokio::test(start_paused = true)]
async fn five_thousand_equal_changes_are_a_few_calls() {
    let mut t = synced(0, Ids::Stable).await;
    t.fake.seed(&(1..=5000).map(inbox).collect::<Vec<_>>());
    t.fake.script().groups = true;
    wait_in_queue(&t, (1..=5000).map(archive));
    t.events();
    t.engine.wake(t.account);
    run_for(10).await;

    let expected = [1, 5, 20, 80, 320, 1000, 1000, 1000, 1000, 574];
    assert_eq!(sizes(&t.fake), expected);
    assert_eq!(t.fake.calls("apply_all").len(), expected.len());
    let script = t.fake.script();
    assert_eq!(script.applied, (1..=5000).map(archive).collect::<Vec<_>>());
    let small = |size: usize| match size {
        0..=20 => Priority::Now,
        _ => Priority::Bulk,
    };
    let priorities = expected.map(|size| (size, small(size)));
    assert_eq!(script.group_sizes, priorities);
    drop(script);
    assert_eq!(waiting(&t), 0);
}

/// The source sends one request for each change: the person's work waits for a slice, as with
/// changes that go out one by one, also while the queue learns this.
#[tokio::test(start_paused = true)]
async fn single_requests_hold_up_a_send_a_folder_and_a_search_for_two_seconds() {
    let change = Duration::from_millis(200);
    let t = synced(0, Ids::Stable).await;
    let fake = t.fake.clone();
    fake.seed(&(1..=5000).map(inbox).collect::<Vec<_>>());
    fake.script().apply_delay = Some(change);
    wait_in_queue(&t, (1..=5000).map(archive));
    t.engine.wake(t.account);
    let started = Instant::now();
    for (at, after) in [50, 700, 900, 1700, 4000, 100].into_iter().enumerate() {
        sleep(Duration::from_millis(after)).await;
        fake.script().calls.clear();
        let asked = Instant::now();
        let draft = Draft {
            to: vec![Address {
                name: None,
                email: "lina@example.com".into(),
            }],
            subject: "Boarding pass".into(),
            ..Draft::default()
        };
        let sent = t.engine.send(t.account, draft, None, None).await.unwrap();
        t.engine.send_now(sent).await.unwrap();
        fake.script().folder_pages.push_back(Ok(Changes {
            changes: Vec::new(),
            cursor: SyncCursor("end".into()),
            more: false,
            unopened: Vec::new(),
        }));
        t.engine.select_folder(t.account, None);
        t.engine.select_folder(t.account, Some("Travel".into()));
        let query = parse_search(&format!("gate {at}")).unwrap();
        timeout(Duration::from_secs(10), async {
            let folder = t.engine.folder_page(t.account, "Travel".into(), None);
            let search = t.engine.search_remote(t.account, &query, 10);
            let (folder, search) = tokio::join!(folder, search);
            folder.unwrap();
            search.unwrap();
        })
        .await
        .unwrap();
        for call in ["send", "folder_page", "search"] {
            let wait = fake.calls(call).first().map(|started| *started - asked);
            assert!(
                wait.is_some_and(|wait| wait <= Duration::from_secs(2) + change),
                "{at}: {call} waited for {wait:?}"
            );
        }
    }
    // No slower than one by one.
    let done = fake.script().applied.len() as u32;
    assert!(change * (done + 10) >= started.elapsed(), "{done} changes");
}

#[tokio::test(start_paused = true)]
async fn one_refused_message_goes_back_alone() {
    let mut t = synced(1000, Ids::Stable).await;
    t.fake.script().groups = true;
    t.fake.script().apply_errors.insert(id(700), refused());
    change_all(&t, 1000, Change::Archive).await;
    t.events();
    t.engine.wake(t.account);
    run_for(20).await;

    let events = t.events();
    assert_eq!(failures(&events), 1);
    let calls = t.fake.calls("apply_all").len();
    // The last archives that came one by one are small changes: they go before the next group.
    let sizes = sizes(&t.fake);
    assert_eq!(sizes.iter().sum::<usize>(), 1000);
    assert!(sizes.len() <= 7, "{sizes:?}");
    assert!((7..=7 + 20).contains(&calls), "{calls} requests");
    assert!(changed(&events) <= 6, "{} events", changed(&events));
    let stored = stored(&t.engine, t.account).await;
    assert_eq!(stored, t.fake.listing());
    let back: Vec<&String> = stored.iter().filter(|m| m.contains("INBOX")).collect();
    assert_eq!(back, ["m700: INBOX"]);
    assert!(times(&t.fake).values().all(|times| *times == 1));
    assert_eq!(waiting(&t), 0);
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_is_gone_gives_all_back_with_one_message() {
    for groups in [true, false] {
        let mut t = synced(300, Ids::Stable).await;
        t.fake.script().groups = groups;
        change_all(&t, 300, Change::Archive).await;
        let errors = (1..=300).map(|n| (id(n), Error::NotFound("no such folder".into())));
        t.fake.script().apply_errors = errors.collect();
        t.events();
        t.engine.wake(t.account);
        run_for(20).await;

        assert_eq!(failures(&t.events()), 1, "groups: {groups}");
        let stored = stored(&t.engine, t.account).await;
        assert_eq!(stored.len(), 300);
        assert!(stored.iter().all(|m| m.ends_with(": INBOX")));
        assert_eq!(waiting(&t), 0);
    }
}

/// Hyperbox stops after the server did a group and before its answer came. The next start sends
/// the group again. No Message is lost, and none is there twice.
#[tokio::test(start_paused = true)]
async fn a_stop_before_the_answer_loses_no_message_and_doubles_none() {
    const N: u32 = 600;
    for (change, ids) in [
        (Change::Star, Ids::Stable),
        (Change::Trash, Ids::Copyuid),
        (Change::Trash, Ids::Stable),
        (Change::Archive, Ids::Copyuid),
        (Change::Archive, Ids::Unknown),
    ] {
        let fake = Fake::new(imap_folders());
        fake.page((1..=N).map(inbox).collect(), "c1", false);
        fake.script().ids = ids;
        fake.script().groups = true;
        let files = tempfile::tempdir().unwrap();
        let t = setup_on(imap_account(), fake.clone(), file_store(&files)).await;
        t.start();
        run_for(1).await;
        change_all(&t, N, change).await;
        t.engine.wake(t.account);
        // The first groups end, then the answer to a large one stays out.
        while sizes(&fake).len() < 5 {
            sleep(Duration::from_millis(1)).await;
            if sizes(&fake).len() == 4 {
                fake.script().answer_delay = Some(Duration::from_secs(60));
            }
        }
        run_for(5).await;
        let Setup {
            engine,
            account,
            dir,
            ..
        } = t;
        engine.shutdown().await;
        drop(engine);
        let cut = fake.script().applied.len();
        assert!(cut > 100, "{change:?} {ids:?}: {cut} changes");
        fake.script().answer_delay = None;

        let queue = dir.path().join("queue.sqlite3");
        let engine = Engine::open(file_store(&files), &queue, DEFAULT_UNDO_WINDOW)
            .await
            .unwrap();
        let mut events = engine.events();
        engine
            .start(account, Session::single(fake.clone()), DEFAULT_POLL)
            .unwrap();
        run_for(60 * 60).await;
        let on_server = fake.listing();
        assert_eq!(on_server.len(), N as usize, "{change:?} {ids:?}");
        assert_eq!(
            stored(&engine, account).await,
            on_server,
            "{change:?} {ids:?}"
        );
        let place = match change {
            Change::Star => "INBOX",
            Change::Archive => "Archive",
            Change::Trash => "Trash",
        };
        assert!(on_server.iter().all(|m| m.ends_with(&format!(": {place}"))));
        if change == Change::Star {
            let starred = fake.script().server.values().all(|m| m.flags.starred);
            assert!(starred);
        }
        while let Ok(event) = events.try_recv() {
            assert!(!action_failed(&[event]), "{change:?} {ids:?}");
        }
        let left: i64 = Connection::open(&queue)
            .unwrap()
            .query_row("SELECT count(*) FROM actions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "{change:?} {ids:?}");
    }
}

/// The server moves 1,000 Messages and does not say their new ids: one sync finds all of them,
/// with the star that waited for them.
#[tokio::test(start_paused = true)]
async fn a_sync_finds_a_thousand_moved_messages() {
    let mut t = synced(1000, Ids::Unknown).await;
    t.fake.script().groups = true;
    change_all(&t, 1000, Change::Archive).await;
    t.events();
    t.fake.script().answer_delay = Some(Duration::from_millis(100));
    let syncs = t.fake.calls("sync").len();
    t.engine.wake(t.account);
    // While the large group is on its way, the person stars one of it.
    while sizes(&t.fake).len() < 6 {
        sleep(Duration::from_millis(1)).await;
    }
    let (_, message) = mail(&t.engine).await[&id(900)];
    let starred = FlagChanges {
        starred: Some(true),
        ..FlagChanges::default()
    };
    t.engine.set_flags(message, starred).await.unwrap();
    run_for(60).await;

    assert!(t.fake.calls("sync").len() <= syncs + 4);
    let stored = stored(&t.engine, t.account).await;
    assert_eq!(stored.len(), 1000);
    assert_eq!(stored, t.fake.listing());
    assert!(stored.iter().all(|m| m.ends_with(": Archive")));
    let with_star = |m: &&Remote| m.flags.starred;
    assert_eq!(t.fake.script().server.values().filter(with_star).count(), 1);
    assert!(!action_failed(&t.events()));
    assert_eq!(waiting(&t), 0);
}

#[tokio::test(start_paused = true)]
async fn a_full_disk_after_the_answer_sends_no_change_twice() {
    for ids in [Ids::Stable, Ids::Copyuid] {
        let mut t = synced(400, ids).await;
        t.fake.script().groups = true;
        change_all(&t, 400, Change::Archive).await;
        let disk = queue(&t);
        disk.execute_batch(
            "CREATE TRIGGER full BEFORE DELETE ON actions
             BEGIN SELECT RAISE(FAIL, 'database or disk is full'); END",
        )
        .unwrap();
        t.events();
        t.engine.wake(t.account);
        run_for(60 * 60).await;
        let sent = times(&t.fake);
        assert_eq!(sent.len(), 400, "{ids:?}: the other groups go on");
        assert!(sent.values().all(|times| *times == 1), "{ids:?}");
        assert_eq!(waiting(&t), 400);

        disk.execute_batch("DROP TRIGGER full").unwrap();
        let events = listen(&mut t, 60 * 60).await;
        assert_eq!(times(&t.fake), sent, "{ids:?}");
        assert_eq!(waiting(&t), 0);
        assert_eq!(stored(&t.engine, t.account).await, t.fake.listing());
        assert!(!action_failed(&events));
    }
}

#[tokio::test(start_paused = true)]
async fn server_errors_of_whole_groups_count_for_no_change() {
    let mut t = synced(200, Ids::Stable).await;
    t.fake.script().groups = true;
    change_all(&t, 200, Change::Archive).await;
    t.fake.script().apply_delay = Some(Duration::from_millis(10));
    t.engine.wake(t.account);
    while sizes(&t.fake).len() < 3 {
        sleep(Duration::from_millis(1)).await;
    }
    t.fake.script().apply_answers = std::iter::repeat_n(Err(bug()), 10).collect();
    // Until a change is alone, no change counts an error.
    let counted = queue(&t);
    while !sizes(&t.fake)[3..].contains(&1) {
        sleep(Duration::from_millis(5)).await;
        let most: Option<i64> = counted
            .query_row("SELECT max(attempts) FROM actions", [], |r| r.get(0))
            .unwrap();
        assert!(sizes(&t.fake)[3..].contains(&1) || most == Some(0));
    }
    let events = listen(&mut t, 60 * 60).await;

    assert!(t.fake.script().apply_answers.is_empty());
    assert!(t.engine.failed_actions(t.account).await.unwrap().is_empty());
    assert!(!action_failed(&events));
    assert!(times(&t.fake).values().all(|times| *times == 1));
    assert_eq!(times(&t.fake).len(), 200);
    assert_eq!(waiting(&t), 0);
}

/// One Message makes each request with it fail, and the server gives no reason. It ends alone, and
/// only its change is `failed`.
#[tokio::test(start_paused = true)]
async fn a_message_that_breaks_each_group_fails_alone() {
    for groups in [true, false] {
        let mut t = synced(300, Ids::Stable).await;
        t.fake.script().groups = groups;
        t.fake.script().apply_errors.insert(id(150), bug());
        change_all(&t, 300, Change::Archive).await;
        t.events();
        t.engine.wake(t.account);
        let events = listen(&mut t, ALL_TRIES).await;
        // Between two syncs.
        run_for(30).await;

        let failed = t.engine.failed_actions(t.account).await.unwrap();
        let failed: Vec<&str> = (failed.iter())
            .filter_map(|job| job.action.as_ref().map(target))
            .collect();
        assert_eq!(failed, ["m150"], "groups: {groups}");
        assert_eq!(failures(&events), 1);
        let sent = times(&t.fake);
        assert_eq!(sent.len(), 299);
        assert!(sent.values().all(|times| *times == 1));
        assert_eq!(t.engine.account_state(t.account), Some(AccountState::Idle));
        let tries = sizes(&t.fake).iter().filter(|size| **size == 1).count();
        // Its first error can come in a group whose other changes work.
        assert!(tries >= MAX_ATTEMPTS as usize - 1, "{tries} tries alone");
    }
}

#[tokio::test(start_paused = true)]
async fn no_connection_in_the_middle_ends_the_calls() {
    let mut t = synced(100, Ids::Stable).await;
    change_all(&t, 100, Change::Archive).await;
    let offline = Err(Error::Offline("connection lost".into()));
    t.fake.script().apply_answers = (std::iter::repeat_n(Ok(()), 12).chain([offline])).collect();
    t.events();
    t.engine.wake(t.account);
    run_for(1).await;
    assert_eq!(t.fake.calls("apply").len(), 13);
    assert_eq!(t.fake.script().applied.len(), 12);
    assert_eq!(waiting(&t), 88);
    let counted: i64 = queue(&t)
        .query_row("SELECT max(attempts) FROM actions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(counted, 0);

    run_for(60 * 60).await;
    assert_eq!(times(&t.fake).len(), 100);
    assert!(times(&t.fake).values().all(|times| *times == 1));
    assert!(!action_failed(&t.events()));
}

/// Three changes of one Message between the same changes of 100 others.
#[tokio::test(start_paused = true)]
async fn a_group_never_has_two_changes_of_one_message() {
    let t = synced(0, Ids::Copyuid).await;
    t.fake.seed(&(1..=101).map(inbox).collect::<Vec<_>>());
    t.fake.script().groups = true;
    let one = 101;
    let changes = (1..=50)
        .map(|n| star(n, true))
        .chain([star(one, true)])
        .chain((1..=50).map(archive))
        .chain([archive(one)])
        .chain((51..=100).map(|n| star(n, false)))
        .chain([star(one, false)])
        .chain((51..=100).map(|n| star(n, true)));
    wait_in_queue(&t, changes);
    t.engine.wake(t.account);
    run_for(60).await;

    let script = t.fake.script();
    assert!(script.group_sizes.len() < 60, "{:?}", script.group_sizes);
    // The fake server refuses a group with one Message twice (`Fake::apply_all`).
    let gone: HashSet<&str> = script.renames.iter().map(|(old, _)| old.as_str()).collect();
    assert!(gone.len() <= 51);
    assert_eq!(script.server.len(), 101);
    for m in script.server.values() {
        let subject = String::from_utf8_lossy(&m.raw).into_owned();
        let n = (1..=101)
            .find(|n| subject.contains(&format!("Gate change {n}\r\n")))
            .unwrap();
        let folder = if n <= 50 || n == one {
            "Archive"
        } else {
            "INBOX"
        };
        assert_eq!(m.folders, [folder], "message {n}");
        assert_eq!(m.flags.starred, n != one, "message {n}");
    }
}

/// A source with a fault gives too few results. No change is lost.
#[tokio::test(start_paused = true)]
async fn a_change_without_a_result_goes_again() {
    for short in [0, 1, 3, 4] {
        let mut t = synced(40, Ids::Stable).await;
        t.fake.script().groups = true;
        change_all(&t, 40, Change::Star).await;
        t.fake.script().short_answer = Some(short);
        t.events();
        t.engine.wake(t.account);
        run_for(60).await;
        assert_eq!(times(&t.fake).len(), 40, "{short} results");
        assert_eq!(waiting(&t), 0);
        assert!(!action_failed(&t.events()));
        assert_eq!(t.engine.account_state(t.account), Some(AccountState::Idle));
    }
}

/// The same random changes of random Messages, in groups, in a loop and one by one: the server and
/// the store are the same in the end.
#[tokio::test(start_paused = true)]
async fn groups_change_the_same_as_single_changes() {
    for seed in 0..4 {
        for ids in [Ids::Stable, Ids::Copyuid, Ids::Unknown] {
            let mut ends = Vec::new();
            for (groups, delay) in [
                (true, Duration::ZERO),
                (false, Duration::ZERO),
                // So slow that the queue learns to send one change at a time.
                (false, Duration::from_secs(3)),
            ] {
                let mut t = synced(30, ids).await;
                random_changes(&t, seed, 200).await;
                {
                    let mut script = t.fake.script();
                    script.groups = groups;
                    script.apply_delay = Some(delay);
                    script.down = None;
                }
                t.events();
                t.engine.wake(t.account);
                let events = listen(&mut t, 60 * 60).await;
                assert_eq!(waiting(&t), 0, "seed {seed}, {ids:?}, groups: {groups}");
                assert!(!action_failed(&events));
                let server = by_header(&t.fake);
                assert_eq!(server.len(), 30);
                let account = t.account;
                assert_eq!(stored(&t.engine, account).await, t.fake.listing());
                let here = flags(&t.engine, account).await;
                for (id, there) in on_server(&t.fake) {
                    assert_eq!(
                        here[&id], there,
                        "seed {seed}, {ids:?}, {groups} {delay:?}: {id}"
                    );
                }
                ends.push(server);
            }
            for other in &ends[1..] {
                for (a, b) in ends[0].iter().zip(other) {
                    let subject = String::from_utf8_lossy(&a.0);
                    let subject = subject.lines().nth(2).unwrap_or_default();
                    assert_eq!((a.1, &a.2), (b.1, &b.2), "seed {seed}, {ids:?}: {subject}");
                }
            }
        }
    }
}

/// The person changes random Messages while the server is away.
async fn random_changes(t: &Setup, seed: u64, count: usize) {
    t.fake.script().down = Some(Error::Offline("no network".into()));
    let mail = mail(&t.engine).await;
    let mut random = fastrand::Rng::with_seed(seed);
    let travel = t.folder_id("Travel").await;
    for _ in 0..count {
        let (thread, message) = mail[&id(random.u32(1..=30))];
        let on = Some(random.bool());
        let flags = |changes| t.engine.set_flags(message, changes);
        match random.u32(0..6) {
            0 | 1 => flags(FlagChanges {
                starred: on,
                ..FlagChanges::default()
            })
            .await
            .unwrap(),
            2 => flags(FlagChanges {
                seen: on,
                ..FlagChanges::default()
            })
            .await
            .unwrap(),
            3 => t.engine.archive(thread).await.unwrap(),
            4 => drop(t.engine.move_thread(thread, travel, None).await.unwrap()),
            _ => t.engine.trash(thread).await.unwrap(),
        }
    }
}

type State = (Vec<u8>, Flags, Vec<String>);

fn by_header(fake: &Arc<Fake>) -> Vec<State> {
    let script = fake.script();
    let state = |m: &Remote| (m.raw.clone(), m.flags, m.folders.clone());
    let mut all: Vec<State> = script.server.values().map(state).collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

fn on_server(fake: &Arc<Fake>) -> BTreeMap<String, Flags> {
    let script = fake.script();
    let flags = script.server.iter().map(|(id, m)| (id.clone(), m.flags));
    flags.collect()
}

async fn flags(engine: &Engine, account: AccountId) -> BTreeMap<String, Flags> {
    engine
        .read(move |s| {
            let mut flags = BTreeMap::new();
            for id in s.remote_ids(account)? {
                if let Some((of, _)) = s.message_state(account, &id)? {
                    flags.insert(id, of);
                }
            }
            Ok(flags)
        })
        .await
        .unwrap()
}
