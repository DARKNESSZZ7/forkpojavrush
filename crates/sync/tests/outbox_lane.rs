//! The Outbox has a lane of its own: a send waits for no sync, no queued change and no error of
//! the mail service, and none of them waits for a send.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{Address, Draft, FlagChanges, Flags};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Action, Change, RemoteMessage};
use hyperbox_sync::{
    AccountState, DEFAULT_POLL, Event, OutboxEnd, OutboxId, OutboxState, Service, Watch,
};
use rusqlite::Connection;
use tokio::time::{Instant, sleep};

const SECOND: Duration = Duration::from_secs(1);
const HOUR: Duration = Duration::from_secs(3600);

fn draft(subject: &str) -> Draft {
    Draft {
        to: vec![Address {
            name: None,
            email: "lina@example.com".into(),
        }],
        subject: subject.into(),
        text: "The gate is B4.".into(),
        ..Draft::default()
    }
}

fn offline() -> Error {
    Error::Offline("network down".into())
}

fn refused() -> Error {
    Error::Auth("535 authentication failed".into())
}

/// Sends without an undo window.
async fn send_now(t: &Setup, subject: &str) -> OutboxId {
    t.engine.set_undo_window(Duration::ZERO);
    (t.engine)
        .send(t.account, draft(subject), None, None)
        .await
        .unwrap()
}

/// An IMAP Account whose submission is a server of its own.
async fn two_servers() -> (Setup, Arc<Fake>) {
    let submit = Fake::new(imap_folders());
    let t = setup(imap_account(), Fake::new(imap_folders())).await;
    let session = Session {
        mail: t.fake.clone(),
        submit: submit.clone(),
        calendar: None,
    };
    t.engine.start(t.account, session, DEFAULT_POLL).unwrap();
    run_for(1).await;
    (t, submit)
}

fn header<'a>(raw: &'a [u8], name: &str) -> &'a str {
    std::str::from_utf8(raw)
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix(name))
        .unwrap()
        .trim()
}

fn subjects(fake: &Fake) -> Vec<String> {
    (fake.script().sent.iter())
        .map(|(raw, _)| header(raw, "Subject:").to_owned())
        .collect()
}

fn accounts(events: &[Event]) -> Vec<AccountState> {
    (events.iter())
        .filter_map(|e| match e {
            Event::Account { state, .. } => Some(state.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_send_does_not_wait_for_a_sync_page_that_hangs() {
    // The first sync of the Account, then a sync after it.
    for first in [true, false] {
        let fake = Fake::new(imap_folders());
        let t = setup(imap_account(), fake.clone()).await;
        if first {
            fake.script().sync_delay = Some(HOUR);
            t.start();
            run_for(1).await;
        } else {
            t.start();
            run_for(1).await;
            fake.script().sync_delay = Some(HOUR);
            t.engine.wake(t.account);
            run_for(1).await;
        }
        let asked = Instant::now();
        send_now(&t, "Boarding pass").await;
        run_for(1).await;
        assert_eq!(subjects(&fake), ["Boarding pass"], "first sync: {first}");
        assert!(fake.calls("send")[0] - asked < SECOND);
        assert!(t.engine.outbox().await.unwrap().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_send_does_not_wait_for_a_large_change() {
    let fake = Fake::new(imap_folders());
    fake.seed(&(1..=5000).map(inbox).collect::<Vec<_>>());
    fake.script().apply_delay = Some(3 * SECOND);
    let t = setup(imap_account(), fake.clone()).await;
    t.start();
    run_for(1).await;
    let mut queue = Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
    let tx = queue.transaction().unwrap();
    for n in 1..=5000 {
        let star = Action::SetFlags {
            remote_id: format!("m{n}"),
            changes: FlagChanges {
                starred: Some(true),
                ..FlagChanges::default()
            },
        };
        tx.execute(
            "INSERT INTO actions (account, remote_id, job) VALUES (?, ?, ?)",
            rusqlite::params![
                t.account.0,
                format!("m{n}"),
                serde_json::json!({ "Apply": star }).to_string()
            ],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    t.engine.wake(t.account);
    // In the middle of a change.
    sleep(Duration::from_millis(31_500)).await;

    let (asked, applied) = (Instant::now(), fake.calls("apply").len());
    assert!(applied > 5, "{applied} changes went");
    send_now(&t, "Boarding pass").await;
    sleep(SECOND / 2).await;
    assert!(fake.calls("send").first().unwrap().duration_since(asked) < SECOND);
    assert_eq!(fake.calls("apply").len(), applied, "the same change runs");

    run_for(60).await;
    assert!(fake.calls("apply").len() >= applied + 18, "they go on");
    // The Sent copy is a job behind them: it goes in its turn, one time.
    assert!(fake.script().appended.len() <= 1);
}

#[tokio::test(start_paused = true)]
async fn a_sync_that_fails_does_not_hold_a_send() {
    for error in [offline(), refused()] {
        let (t, submit) = two_servers().await;
        t.fake.script().down = Some(error);
        t.engine.wake(t.account);
        // The back-off of the mail is at its longest.
        run_for(40 * 60).await;
        let (state, syncs) = (t.engine.account_state(t.account), t.fake.calls("connect"));
        assert!(
            matches!(
                state,
                Some(AccountState::Offline(_) | AccountState::SignInNeeded)
            ),
            "{state:?}"
        );

        let asked = Instant::now();
        send_now(&t, "Boarding pass").await;
        sleep(SECOND / 2).await;
        assert!(submit.calls("send")[0] - asked < SECOND);
        assert_eq!(subjects(&submit), ["Boarding pass"]);
        // The send says nothing of the mail, and does not make it try.
        assert_eq!(t.engine.account_state(t.account), state);
        assert_eq!(t.fake.calls("connect"), syncs);
    }
}

/// The person sees why the Message still waits, with no flicker while the mail syncs.
#[tokio::test(start_paused = true)]
async fn a_send_that_fails_shows_it_and_does_not_hold_the_mail() {
    let (mut t, submit) = two_servers().await;
    let later = Error::Server {
        message: "451 try again later".into(),
        retry_after: Some(3000),
    };
    submit.script().down = Some(later.clone());
    let id = send_now(&t, "Boarding pass").await;
    run_for(1).await;
    assert_eq!(submit.calls("send").len(), 1);
    let syncs = t.fake.calls("sync").len();
    t.events();
    t.fake.page(vec![inbox(5)], "c2", false);
    run_for(10 * DEFAULT_POLL.as_secs() + 1).await;
    assert_eq!(t.fake.calls("sync").len(), syncs + 10, "each poll on time");
    assert_eq!(t.find(5).await.1.subject, "Gate change 5");
    assert_eq!(
        t.engine.account_state(t.account),
        Some(AccountState::Offline(later))
    );
    assert_eq!(accounts(&t.events()), []);
    let waiting = t.engine.outbox().await.unwrap();
    assert_eq!(
        (waiting[0].id, &waiting[0].state),
        (id, &OutboxState::Queued)
    );

    // "Check now": the try that works ends it.
    submit.script().down = None;
    t.engine.wake(t.account);
    run_for(1).await;
    assert_eq!(subjects(&submit), ["Boarding pass"]);
    assert_eq!(t.engine.account_state(t.account), Some(AccountState::Idle));
}

/// A send finds the network down before the next poll does: the mail looks at once, so the
/// Account shows offline. When the mail server answers again, the Message goes with it.
#[tokio::test(start_paused = true)]
async fn a_send_without_a_network_shows_the_account_offline_and_goes_with_the_mail() {
    let fake = Fake::new(imap_folders());
    let t = setup(imap_account(), fake.clone()).await;
    t.engine
        .start(t.account, Session::single(fake.clone()), 24 * HOUR)
        .unwrap();
    run_for(1).await;
    fake.script().down = Some(offline());
    send_now(&t, "Boarding pass").await;
    run_for(1).await;
    assert_eq!(
        t.engine.account_state(t.account),
        Some(AccountState::Offline(offline()))
    );
    run_for(3 * 3600).await;
    fake.script().down = None;
    while t.engine.account_state(t.account) != Some(AccountState::Idle) {
        sleep(SECOND).await;
    }
    run_for(1).await;
    assert_eq!(subjects(&fake), ["Boarding pass"]);
}

/// Only the submission refuses the sign-in. The person hears it, the mail goes on, nothing tries
/// the password again by itself, and the Message goes once after the new sign-in.
#[tokio::test(start_paused = true)]
async fn a_refused_sign_in_keeps_the_message_until_the_new_sign_in() {
    let (mut t, submit) = two_servers().await;
    submit.script().down = Some(refused());
    let id = send_now(&t, "Boarding pass").await;
    run_for(1).await;
    let signed_out = Some(AccountState::SignInNeeded);
    assert_eq!(t.engine.account_state(t.account), signed_out);

    t.fake.page(vec![inbox(5)], "c2", false);
    run_for(3600).await;
    assert_eq!(t.engine.account_state(t.account), signed_out);
    assert_eq!(t.find(5).await.1.subject, "Gate change 5");
    assert_eq!(submit.calls("send").len(), 1);
    let waiting = t.engine.outbox().await.unwrap();
    assert_eq!(
        (waiting[0].id, &waiting[0].state),
        (id, &OutboxState::Queued)
    );

    // Refused again: the state comes back.
    t.engine.wake(t.account);
    run_for(1).await;
    assert_eq!(submit.calls("send").len(), 2);
    assert_eq!(t.engine.account_state(t.account), signed_out);

    submit.script().down = None;
    t.events();
    t.engine.wake(t.account);
    run_for(1).await;
    assert_eq!(subjects(&submit), ["Boarding pass"]);
    assert_eq!(t.engine.account_state(t.account), Some(AccountState::Idle));
    assert!(!accounts(&t.events()).contains(&AccountState::SignInNeeded));
}

#[tokio::test(start_paused = true)]
async fn a_message_taken_back_ends_its_refused_sign_in() {
    let (t, submit) = two_servers().await;
    submit.script().down = Some(refused());
    let id = send_now(&t, "Boarding pass").await;
    run_for(1).await;
    t.engine.undo(id).await.unwrap();
    run_for(1).await;
    assert_eq!(t.engine.account_state(t.account), Some(AccountState::Idle));
    assert_eq!(submit.calls("send").len(), 1);
}

/// A wake, a new sign-in and a large sync during a send: it is asked once, and the Messages
/// after it wait for their turn.
#[tokio::test(start_paused = true)]
async fn one_message_leaves_at_a_time_in_order() {
    let (t, submit) = two_servers().await;
    submit.script().send_delay = Some(20 * SECOND);
    // The first Message fails once: the second one does not pass it.
    submit.script().send_answers.push_back(Err(offline()));
    send_now(&t, "First").await;
    send_now(&t, "Second").await;
    for _ in 0..30 {
        t.engine.wake(t.account);
        t.engine.retry_service(t.account, Service::Submit);
        t.engine.send_all_queued_now().await.unwrap();
        run_for(5).await;
    }
    assert_eq!(subjects(&submit), ["First", "Second"]);
    let calls = submit.calls("send");
    assert_eq!(calls.len(), 3);
    assert!(calls.windows(2).all(|two| two[1] - two[0] >= 20 * SECOND));
    assert_eq!(t.fake.script().appended.len(), 2, "one Sent copy each");
}

#[tokio::test(start_paused = true)]
async fn an_account_removed_during_a_send_sends_nothing_more() {
    let (mut t, submit) = two_servers().await;
    submit.script().send_delay = Some(20 * SECOND);
    send_now(&t, "First").await;
    send_now(&t, "Second").await;
    run_for(5).await;
    let removed = t.engine.remove_account(t.account).await.unwrap();
    assert_eq!(removed.drafts.len(), 2);
    t.events();
    run_for(3600).await;
    assert_eq!(submit.calls("send").len(), 1);
    assert_eq!(t.events(), [], "no lane runs for it");
}

/// A sync page brings the server's copy before the submission said that the Message left.
#[tokio::test(start_paused = true)]
async fn a_copy_that_syncs_before_its_send_ends_is_named() {
    let fake = Fake::new(gmail_folders());
    fake.page(vec![inbox(1)], "c1", false);
    let mut t = setup(gmail_account(), fake.clone()).await;
    t.start();
    run_for(1).await;
    {
        let mut script = fake.script();
        script.send_keeps_copy = true;
        script.send_delay = Some(30 * SECOND);
    }
    let id = send_now(&t, "Boarding pass").await;
    run_for(1).await;
    let raw = fake.script().sent[0].0.clone();
    let copy = Change::New(RemoteMessage {
        remote_id: "copy".into(),
        provider_thread: None,
        folders: vec!["SENT".into()],
        flags: Flags {
            seen: true,
            ..Flags::default()
        },
        received: None,
        raw,
    });
    fake.page(vec![copy], "c2", false);
    t.engine.wake(t.account);
    run_for(5).await;
    let (thread, stored) = t.find_remote("copy").await;
    assert_eq!(
        t.engine.outbox().await.unwrap()[0].state,
        OutboxState::Sending
    );
    t.events();

    run_for(30).await;
    let (rows, outcomes) = t.engine.outbox_snapshot().await.unwrap();
    assert!(rows.is_empty());
    assert!(matches!(outcomes[0].how, OutboxEnd::Sent { .. }));
    let named = outcomes[0].copy.expect("the copy is named");
    assert_eq!((named.message, named.thread), (stored.id, thread));
    let told: Vec<Event> = (t.events().into_iter())
        .filter(|e| matches!(e, Event::Outbox { .. } | Event::SentCopy { .. }))
        .collect();
    let account = t.account;
    let sent = Event::Outbox {
        id,
        account,
        state: OutboxState::Sent,
    };
    let copy = Event::SentCopy {
        account,
        outbox: id,
        message: stored.id,
        thread,
    };
    assert_eq!(told, [sent, copy]);
}

/// A scheduled reply comes due during a sync that began before its time. It asks for one sync
/// more, and leaves when that one ends, not at the next poll.
#[tokio::test(start_paused = true)]
async fn a_scheduled_reply_leaves_at_the_end_of_the_sync_it_waits_for() {
    let fake = Fake::new(gmail_folders());
    fake.page(vec![inbox(1)], "c1", false);
    let t = setup(gmail_account(), fake.clone()).await;
    t.engine
        .start(t.account, Session::single(fake.clone()), 24 * HOUR)
        .unwrap();
    run_for(1).await;
    let reply = t.message_id(1).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let at = now.as_secs() as i64 + 600;
    let watch = Watch {
        cancel_on_reply: true,
        ..Watch::default()
    };
    t.engine
        .send_watched(
            t.account,
            draft("Re: Gate"),
            Some(reply),
            Some(at),
            watch,
            None,
        )
        .await
        .unwrap();
    run_for(590).await;
    fake.script().sync_delay = Some(30 * SECOND);
    let syncs = fake.calls("sync").len();
    t.engine.wake(t.account);
    run_for(35).await;
    assert_eq!(fake.calls("sync").len(), syncs + 1);
    assert!(fake.calls("send").is_empty(), "the sync began too early");
    run_for(30).await;
    assert_eq!(subjects(&fake), ["Re: Gate"]);
    run_for(600).await;
    assert_eq!(fake.calls("sync").len(), syncs + 2);
}
