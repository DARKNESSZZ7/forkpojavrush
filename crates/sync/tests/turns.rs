//! A large change and the sync take turns: new mail comes while thousands of changes wait, a
//! small change goes first, and the account shows a failure only while the server fails.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{
    Account, FlagChanges, Flags, MailBackend, MessageId, ThreadId,
};
use hyperbox_core::contract::query::{Query, parse_search};
use hyperbox_core::contract::source::{Action, Changes, SyncCursor};
use hyperbox_core::contract::store::Page;
use hyperbox_sync::{AccountState, DEFAULT_POLL, Event};
use rusqlite::Connection;
use tokio::time::{Instant, sleep, timeout};

/// One request for one change.
const CHANGE: Duration = Duration::from_millis(200);

fn archive(n: u32) -> Action {
    Action::Move {
        remote_id: format!("m{n}"),
        add: vec!["Archive".into()],
        remove: vec!["INBOX".into()],
    }
}

fn starred() -> FlagChanges {
    FlagChanges {
        starred: Some(true),
        ..FlagChanges::default()
    }
}

/// Puts changes that only the server has into the queue.
fn wait_in_queue(t: &Setup, changes: impl Iterator<Item = Action>) {
    let mut queue = Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
    queue.busy_timeout(Duration::from_secs(5)).unwrap();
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

fn waiting(t: &Setup) -> i64 {
    Connection::open(t.dir.path().join("queue.sqlite3"))
        .unwrap()
        .query_row("SELECT count(*) FROM actions", [], |r| r.get(0))
        .unwrap()
}

/// The changes take turns with the reads, or have a lane of their own.
fn accounts() -> [Account; 2] {
    [imap_account(), fastmail_account()]
}

fn two_lanes(account: &Account) -> bool {
    !matches!(account.mail.backend, MailBackend::Imap(_))
}

/// An engine that did not start, with the emails 1 to 10 in the first sync, and the emails from
/// 1001 to `last` on the server.
async fn made(account: &Account, last: u32) -> Setup {
    let fake = Fake::new(imap_folders());
    fake.page((1..=10).map(inbox).collect(), "c1", false);
    fake.seed(&(1001..=last).map(inbox).collect::<Vec<_>>());
    fake.script().apply_delay = Some(CHANGE);
    setup(account.clone(), fake).await
}

/// How long a new email needs from the server to the list.
async fn arrival(t: &Setup, n: u32) -> Duration {
    t.fake.page(vec![inbox(n)], &format!("new{n}"), false);
    let came = Instant::now();
    let there = async {
        loop {
            let stored = stored(&t.engine, t.account).await;
            if stored.contains(&format!("m{n}: INBOX")) {
                return;
            }
            sleep(Duration::from_millis(500)).await;
        }
    };
    timeout(DEFAULT_POLL * 20, there).await.expect("new mail");
    came.elapsed()
}

fn states(events: &[Event]) -> Vec<AccountState> {
    let state = |e: &Event| match e {
        Event::Account { state, .. } => Some(state.clone()),
        _ => None,
    };
    events.iter().filter_map(state).collect()
}

#[tokio::test(start_paused = true)]
async fn new_mail_comes_at_its_interval_while_five_thousand_changes_wait() {
    for account in accounts() {
        let t = made(&account, 6000).await;
        t.start();
        run_for(1).await;
        wait_in_queue(&t, (1001..=6000).map(archive));
        t.engine.wake(t.account);
        for n in 11..=14 {
            sleep(Duration::from_secs(17)).await;
            let wait = arrival(&t, n).await;
            assert!(wait <= DEFAULT_POLL + Duration::from_secs(5), "{wait:?}");
        }
        assert!(waiting(&t) > 3000);
        // And the change is not slower for it: 200 ms each.
        run_for(1000).await;
        assert_eq!(waiting(&t), 0);
        let applied: Vec<Action> = (1001..=6000).map(archive).collect();
        assert_eq!(t.fake.script().applied, applied);
    }
}

#[tokio::test(start_paused = true)]
async fn new_mail_comes_first_when_the_app_starts_with_a_full_queue() {
    for account in accounts() {
        let t = made(&account, 6000).await;
        wait_in_queue(&t, (1001..=6000).map(archive));
        t.start();
        run_for(4).await;
        assert_eq!(t.threads(Query::default()).await.len(), 10);
        let wait = arrival(&t, 11).await;
        assert!(wait <= DEFAULT_POLL + Duration::from_secs(5), "{wait:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn new_mail_comes_when_the_queue_never_gets_empty() {
    for account in accounts() {
        let t = made(&account, 9000).await;
        t.start();
        run_for(1).await;
        wait_in_queue(&t, (1001..=1200).map(archive));
        let more = async {
            for from in (1201..9000).step_by(30) {
                wait_in_queue(&t, (from..from + 30).map(archive));
                t.engine.wake(t.account);
                sleep(CHANGE * 30).await;
            }
        };
        let mail = async {
            for n in 11..=16 {
                sleep(Duration::from_secs(13)).await;
                let wait = arrival(&t, n).await;
                assert!(wait <= DEFAULT_POLL + Duration::from_secs(5), "{wait:?}");
                assert!(waiting(&t) > 0);
            }
        };
        tokio::select! {
            () = more => panic!("the queue got empty"),
            () = mail => {}
        }
    }
}

/// The server says each change of Hyperbox too, and a sync takes long. The changes still get half
/// of the time.
#[tokio::test(start_paused = true)]
async fn a_server_that_reports_each_change_does_not_stop_a_large_change() {
    for account in accounts() {
        let t = made(&account, 2000).await;
        t.start();
        run_for(1).await;
        t.fake.script().sync_delay = Some(Duration::from_secs(10));
        wait_in_queue(&t, (1001..=2000).map(archive));
        let started = Instant::now();
        while waiting(&t) > 0 {
            t.engine.wake(t.account);
            sleep(Duration::from_millis(500)).await;
            assert!(started.elapsed() < CHANGE * 1000 * 5 / 2, "{}", waiting(&t));
        }
        assert!(t.fake.calls("sync").len() >= 10, "the sync has its turn");
    }
}

#[tokio::test(start_paused = true)]
async fn a_click_goes_before_the_next_group_of_a_large_change() {
    for account in accounts() {
        // In a round of local work, then between the pages of a sync.
        for pages in [false, true] {
            let t = made(&account, 6000).await;
            t.start();
            run_for(1).await;
            if pages {
                for n in 20..200 {
                    t.fake.page(vec![inbox(n)], &format!("p{n}"), true);
                }
            }
            wait_in_queue(&t, (1001..=6000).map(archive));
            t.engine.wake(t.account);
            for n in 1..=5 {
                sleep(Duration::from_millis(3300)).await;
                let (_, message) = t.find(n).await;
                let before = t.fake.script().applied.len();
                t.engine.set_flags(message.id, starred()).await.unwrap();
                run_for(5).await;
                let after = t.fake.script().applied[before..].to_vec();
                let place = after.iter().position(|a| target(a) == format!("m{n}"));
                // At most the group on its way: half a second of single requests.
                assert!(place.is_some_and(|p| p <= 4), "pages {pages}: {place:?}");
            }
            assert!(waiting(&t) > 1000);
        }
    }
}

/// A click on an email of the large change keeps its place behind the change before it.
#[tokio::test(start_paused = true)]
async fn a_click_does_not_pass_an_earlier_change_of_its_email() {
    for account in accounts() {
        let t = made(&account, 1500).await;
        t.start();
        run_for(1).await;
        let star = |n: u32| Action::SetFlags {
            remote_id: format!("m{n}"),
            changes: starred(),
        };
        wait_in_queue(&t, (1001..=1500).map(archive));
        t.engine.wake(t.account);
        run_for(3).await;
        wait_in_queue(&t, [star(1400)].into_iter());
        run_for(200).await;
        let applied = t.fake.script().applied.clone();
        let of: Vec<&Action> = applied.iter().filter(|a| target(a) == "m1400").collect();
        assert_eq!(of, [&archive(1400), &star(1400)]);
        assert_eq!(waiting(&t), 0);
    }
}

/// A folder that loads page after page interrupts the sync each time. The changes that wait still
/// get their turn.
#[tokio::test(start_paused = true)]
async fn a_folder_that_loads_page_after_page_does_not_stop_the_changes() {
    for account in accounts() {
        let t = made(&account, 2000).await;
        t.start();
        run_for(1).await;
        t.fake.script().sync_delay = Some(Duration::from_secs(3));
        t.engine.wake(t.account);
        sleep(Duration::from_millis(100)).await;
        wait_in_queue(&t, (1001..=2000).map(archive));
        t.engine.select_folder(t.account, Some("Travel".into()));
        let started = Instant::now();
        for _ in 0..20 {
            t.fake.script().folder_pages.push_back(Ok(Changes {
                changes: Vec::new(),
                cursor: SyncCursor("end".into()),
                more: false,
                unopened: Vec::new(),
            }));
            t.engine
                .folder_page(t.account, "Travel".into(), None)
                .await
                .unwrap();
            sleep(Duration::from_millis(100)).await;
        }
        let applied = t.fake.script().applied.len();
        // No page waits for the changes of the other lane, so the pages take less time.
        let most = match two_lanes(&account) {
            false => 100,
            true => started.elapsed().div_duration_f64(CHANGE) as usize - 1,
        };
        assert!(applied >= most, "{applied} changes in 20 pages");
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_sync_and_a_large_change_during_it_both_end() {
    for account in accounts() {
        let t = made(&account, 1000).await;
        {
            let mut script = t.fake.script();
            script.pages.clear();
            script.sync_delay = Some(Duration::from_millis(500));
        }
        for page in 0..20 {
            let mail = (page * 50 + 1..=page * 50 + 50).map(inbox).collect();
            t.fake.page(mail, &format!("p{page}"), page < 19);
        }
        t.start();
        // The person archives what is there, while the rest still comes.
        let mut archived = 0;
        for _ in 0..4 {
            run_for(2).await;
            for (thread, _) in mail(&t).await.into_values() {
                t.engine.archive(thread).await.unwrap();
                archived += 1;
            }
        }
        assert!(archived >= 100, "{archived}");
        run_for(600).await;
        assert_eq!(waiting(&t), 0);
        assert_eq!(t.fake.script().server.len(), 1000);
        assert_eq!(stored(&t.engine, t.account).await, t.fake.listing());
    }
}

/// The Thread and the id of each email in the Inbox, by its id on the server.
async fn mail(t: &Setup) -> HashMap<String, (ThreadId, MessageId)> {
    let query = parse_search("in:inbox").unwrap();
    let page = Page {
        before: None,
        limit: 10_000,
    };
    t.engine
        .read(move |store| {
            let mut mail = HashMap::new();
            for row in store.threads(&query, page)? {
                for (meta, _) in store.thread(row.id)? {
                    mail.insert(meta.remote_id, (row.id, meta.id));
                }
            }
            Ok(mail)
        })
        .await
        .unwrap()
}

/// The server fails for a while in the middle of a large change: the account shows it once, and
/// works again after one try, not after the last change.
#[tokio::test(start_paused = true)]
async fn a_failure_shows_once_and_ends_with_the_first_answer() {
    for account in accounts() {
        for error in [
            Error::Offline("no route to host".into()),
            Error::Server {
                message: "busy".into(),
                retry_after: None,
            },
            Error::Server {
                message: "too many requests".into(),
                retry_after: Some(20),
            },
        ] {
            let mut t = made(&account, 6000).await;
            t.start();
            run_for(1).await;
            wait_in_queue(&t, (1001..=6000).map(archive));
            t.engine.wake(t.account);
            run_for(10).await;
            t.events();
            t.fake.script().down = Some(error.clone());
            run_for(30).await;
            assert_eq!(states(&t.events()), [AccountState::Offline(error.clone())]);
            // A long sync: the state does not wait for its end.
            for n in 20..80 {
                t.fake.page(vec![inbox(n)], &format!("p{n}"), n < 79);
            }
            t.fake.script().down = None;
            // The back-off after three tries is 40 s at most.
            run_for(45).await;
            let states_now = states(&t.events());
            if two_lanes(&account) {
                // The sync does not wait for the changes, so it has ended too.
                assert_eq!(states_now.last(), Some(&AccountState::Idle), "{error}");
                let works =
                    |s: &AccountState| matches!(s, AccountState::Syncing | AccountState::Idle);
                assert!(states_now.iter().all(works), "{states_now:?}");
            } else {
                assert_eq!(states_now, [AccountState::Syncing], "{error}");
            }
            run_for(1200).await;
            let after = states(&t.events());
            let failed = |s: &&AccountState| matches!(s, AccountState::Offline(_));
            assert_eq!(after.iter().find(failed), None);
            let mut applied = t.fake.script().applied.clone();
            // A change that met the error alone goes again a moment later, after its neighbours.
            applied.sort_by_key(|a| target(a).to_owned());
            let wanted: Vec<Action> = (1001..=6000).map(archive).collect();
            assert_eq!(applied, wanted, "each change once");
        }
    }
}

/// The server answers each sync but fails each change as a whole: a page that works does not
/// hide the failure of the changes, so the state does not go to and fro in a long sync.
#[tokio::test(start_paused = true)]
async fn a_page_that_works_does_not_end_the_failure_of_the_changes() {
    for account in accounts() {
        let mut t = made(&account, 1100).await;
        t.start();
        run_for(1).await;
        wait_in_queue(&t, (1001..=1100).map(archive));
        let error = Error::Offline("the connection for changes was refused".into());
        t.fake.script().apply_answers = (0..5000).map(|_| Err(error.clone())).collect();
        for n in 20..60 {
            t.fake.page(vec![inbox(n)], &format!("p{n}"), n % 5 != 4);
        }
        t.engine.wake(t.account);
        run_for(100).await;
        let states = states(&t.events());
        let offline = |s: &&AccountState| matches!(s, AccountState::Offline(_));
        let first = states.iter().position(|s| offline(&s)).unwrap();
        assert_eq!(states.len(), first + 1, "{states:?}");
    }
}

/// The queue has a change that is held, one that failed and one that waits for its time: the
/// account syncs at its interval, and does not look all the time.
#[tokio::test(start_paused = true)]
async fn changes_that_cannot_go_do_not_stop_the_sync_and_do_not_spin() {
    for account in accounts() {
        let t = made(&account, 1010).await;
        t.start();
        run_for(1).await;
        wait_in_queue(&t, (1001..=1003).map(archive));
        {
            let queue = Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
            for (id, change) in [
                ("m1001", "state = 'held'"),
                ("m1002", "state = 'failed', attempts = 9"),
                ("m1003", "next_at = 99999999999999, attempts = 1"),
            ] {
                queue
                    .execute(
                        &format!("UPDATE actions SET {change} WHERE remote_id = ?"),
                        [id],
                    )
                    .unwrap();
            }
        }
        t.engine.wake(t.account);
        run_for(5).await;
        t.fake.script().calls.clear();
        let polls = 10;
        run_for(DEFAULT_POLL.as_secs() * polls).await;
        let syncs = t.fake.calls("sync").len() as u64;
        assert!((polls - 1..=polls + 1).contains(&syncs), "{syncs} syncs");
        assert!(t.fake.calls("apply").is_empty());
        assert_eq!(waiting(&t), 3);
    }
}

/// Random changes of the person, new mail, wakes and failures of the server at the same time as a
/// large change. In the end the app and the server have the same, and no change went twice.
#[tokio::test(start_paused = true)]
async fn after_random_work_the_app_and_the_server_have_the_same() {
    for account in accounts() {
        for seed in 0..12 {
            let ids = [Ids::Stable, Ids::Copyuid, Ids::Unknown][seed as usize % 3];
            let mut random = fastrand::Rng::with_seed(seed);
            let mut t = made(&account, 1300).await;
            t.fake.script().ids = ids;
            t.fake.script().groups = random.bool();
            t.start();
            run_for(1).await;
            // The mail of the large change is in the app too.
            t.fake.page((1001..=1300).map(inbox).collect(), "c2", false);
            t.engine.wake(t.account);
            run_for(5).await;
            for (thread, _) in mail(&t).await.into_values() {
                t.engine.archive(thread).await.unwrap();
            }
            let mut next = 20;
            for _ in 0..60 {
                match random.u32(0..10) {
                    0..=3 => {
                        // The next answer says it, with the state of that moment.
                        next += 1;
                        t.fake.seed(&[inbox(next)]);
                        let new = (format!("none{next}"), format!("m{next}"));
                        t.fake.script().renames.push(new);
                        t.engine.wake(t.account);
                    }
                    4 | 5 => {
                        let mail = mail(&t).await;
                        let mut ids: Vec<_> = mail.into_iter().collect();
                        ids.sort();
                        if !ids.is_empty() {
                            let (_, (thread, message)) = ids[random.usize(0..ids.len())].clone();
                            if random.bool() {
                                t.engine.set_flags(message, starred()).await.unwrap();
                            } else {
                                t.engine.trash(thread).await.unwrap();
                            }
                        }
                    }
                    6 => t.engine.wake(t.account),
                    7 => {
                        t.fake.script().down = Some(Error::Offline("no network".into()));
                        run_for(random.u64(1..8)).await;
                        t.fake.script().down = None;
                    }
                    _ => {}
                }
                sleep(Duration::from_millis(random.u64(0..3000))).await;
            }
            t.fake.script().down = None;
            run_for(900).await;
            assert_eq!(waiting(&t), 0, "seed {seed}");
            let app = stored(&t.engine, t.account).await;
            assert_eq!(app, t.fake.listing(), "seed {seed}");
            assert_eq!(flags(&t).await, on_server(&t), "seed {seed}");
            assert!(!action_failed(&t.events()), "seed {seed}");
        }
    }
}

fn on_server(t: &Setup) -> BTreeMap<String, Flags> {
    let script = t.fake.script();
    let flags = script.server.iter().map(|(id, m)| (id.clone(), m.flags));
    flags.collect()
}

async fn flags(t: &Setup) -> BTreeMap<String, Flags> {
    let account = t.account;
    t.engine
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

/// A wrong sign-in in the middle: nothing is lost, and all of it goes after the person signs in.
#[tokio::test(start_paused = true)]
async fn a_refused_sign_in_keeps_the_changes() {
    for account in accounts() {
        let mut t = made(&account, 1200).await;
        t.start();
        run_for(1).await;
        wait_in_queue(&t, (1001..=1200).map(archive));
        t.engine.wake(t.account);
        run_for(10).await;
        t.events();
        t.fake.script().down = Some(Error::Auth("expired".into()));
        run_for(300).await;
        assert_eq!(states(&t.events()), [AccountState::SignInNeeded]);
        let calls = t.fake.script().calls.len();
        run_for(300).await;
        assert_eq!(
            t.fake.script().calls.len(),
            calls,
            "no try without a sign-in"
        );
        t.fake.script().down = None;
        t.engine.wake(t.account);
        run_for(50).await;
        let applied: Vec<Action> = (1001..=1200).map(archive).collect();
        assert_eq!(t.fake.script().applied, applied);
        assert_eq!(
            states(&t.events()),
            [AccountState::Syncing, AccountState::Idle]
        );
    }
}

/// The server gives a moved email a new id and does not tell it. The sync that finds it comes
/// when the last change is done, not at the next interval, and not after each slice.
#[tokio::test(start_paused = true)]
async fn moved_emails_are_found_right_after_a_large_change() {
    let fake = Fake::new(imap_folders());
    fake.page((1..=200).map(inbox).collect(), "c1", false);
    fake.script().ids = Ids::Unknown;
    fake.script().apply_delay = Some(CHANGE);
    // Without it, syncs without end would let no time pass, and the test would not end.
    fake.script().sync_delay = Some(CHANGE);
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;
    let syncs = t.fake.calls("sync").len();
    for (thread, _) in mail(&t).await.into_values() {
        t.engine.archive(thread).await.unwrap();
    }
    while t.fake.script().applied.len() < 200 {
        sleep(Duration::from_millis(100)).await;
    }
    run_for(2).await;
    assert_eq!(stored(&t.engine, t.account).await, t.fake.listing());
    let syncs = t.fake.calls("sync").len() - syncs;
    assert_eq!(syncs, 1);
}
