//! `apply_all` of many Messages on a mailbox that keeps the changes, under paused tokio time: the
//! time that goes by is the wait for Gmail's quota.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyperbox_conformance::gmail::{BatchTrash, FakeMailbox, FakeToken, TOKEN, Trouble, UnknownIds};
use hyperbox_core::contract::model::FlagChanges;
use hyperbox_core::contract::source::{Action, Applied, MailSource, Priority, TokenSource};
use hyperbox_core::contract::{BoxFuture, Error};
use tokio::time::Instant;

use crate::GmailSource;

const BATCH: &str = "POST messages/batchModify";

fn id(n: usize) -> String {
    format!("m{n:05}")
}

fn read(n: usize) -> Action {
    Action::SetFlags {
        remote_id: id(n),
        changes: FlagChanges {
            seen: Some(true),
            ..FlagChanges::default()
        },
    }
}

fn star(n: usize) -> Action {
    Action::SetFlags {
        remote_id: id(n),
        changes: FlagChanges {
            starred: Some(true),
            ..FlagChanges::default()
        },
    }
}

fn file(n: usize) -> Action {
    Action::Move {
        remote_id: id(n),
        add: vec!["Label_1".into()],
        remove: vec!["INBOX".into()],
    }
}

fn trash(n: usize) -> Action {
    Action::Trash { remote_id: id(n) }
}

/// Messages 0 to `n` in the Inbox, unread, and a label of the person that no Message has.
fn mailbox(n: usize) -> (FakeMailbox, GmailSource) {
    let server = FakeMailbox::start();
    {
        let mut mailbox = server.mailbox();
        mailbox.labels.insert("Label_1".into());
        for n in 0..n {
            mailbox.add(&id(n), &["INBOX", "UNREAD"]);
        }
    }
    let gmail = GmailSource::new(FakeToken::new(TOKEN), server.uri()).unwrap();
    (server, gmail)
}

fn all(n: usize, action: fn(usize) -> Action) -> Vec<Action> {
    (0..n).map(action).collect()
}

/// Whether the server did `action` to Message `n`.
fn done(server: &FakeMailbox, action: fn(usize) -> Action, n: usize) -> bool {
    let mailbox = server.mailbox();
    let has = |label| mailbox.has(&id(n), label);
    match action(n) {
        Action::Trash { .. } => has("TRASH") && !has("INBOX"),
        Action::Move { .. } => has("Label_1") && !has("INBOX"),
        Action::SetFlags { changes, .. } if changes.starred.is_some() => has("STARRED"),
        _ => mailbox.messages.contains_key(&id(n)) && !has("UNREAD"),
    }
}

#[tokio::test(start_paused = true)]
async fn five_thousand_changes_are_five_requests() {
    for (name, action, reads) in [
        ("read", read as fn(usize) -> Action, 0),
        ("star", star, 0),
        ("move", file, 0),
        ("trash", trash, 1),
    ] {
        let (server, gmail) = mailbox(5000);
        let start = Instant::now();
        let results = gmail.apply_all(&all(5000, action), Priority::Bulk).await;
        assert_eq!(results, vec![Ok(Applied::Unchanged); 5000], "{name}");
        assert!((0..5000).all(|n| done(&server, action, n)), "{name}");
        let mailbox = server.mailbox();
        assert_eq!(mailbox.count(BATCH), 5, "{name}");
        assert_eq!(mailbox.requests.len(), 5 + reads, "{name}");
        assert_eq!(mailbox.units, 250 + 20 * reads as u64, "{name}");
        let time = start.elapsed();
        assert!(time < Duration::from_secs(3), "{name}: {time:?}");
        println!(
            "{name}: {} requests, {} units, {time:?}",
            mailbox.requests.len(),
            mailbox.units
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_few_changes_go_alone_because_it_is_cheaper() {
    for (n, action, batches) in [
        (10, read as fn(usize) -> Action, 0),
        (11, read, 1),
        (2, trash, 0),
        (3, trash, 1),
    ] {
        let (server, gmail) = mailbox(n);
        let results = gmail.apply_all(&all(n, action), Priority::Now).await;
        assert_eq!(results, vec![Ok(Applied::Unchanged); n]);
        assert!((0..n).all(|n| done(&server, action, n)));
        assert_eq!(server.mailbox().count(BATCH), batches, "{n} messages");
    }
}

/// `gone` of 5,000 Messages, spread over all.
#[tokio::test(start_paused = true)]
async fn gone_messages_do_not_stop_the_others() {
    for action in [read as fn(usize) -> Action, trash] {
        let alone: u64 = if matches!(action(0), Action::Trash { .. }) {
            20
        } else {
            5
        };
        for unknown in [UnknownIds::Refuse, UnknownIds::Skip] {
            for gone in [0, 1, 50, 500] {
                let (server, gmail) = mailbox(5000);
                // A prime step, so that no part of a power of two has a pattern.
                let is_gone: Vec<usize> = (0..gone).map(|n| (n * 7919 + 1234) % 5000).collect();
                for n in &is_gone {
                    server.mailbox().delete(&id(*n));
                }
                server.mailbox().unknown_ids = unknown;
                let start = Instant::now();
                let results = gmail.apply_all(&all(5000, action), Priority::Bulk).await;
                for (n, result) in results.iter().enumerate() {
                    if is_gone.contains(&n) {
                        let skipped = *result == Ok(Applied::Unchanged);
                        let not_found = matches!(result, Err(Error::NotFound(_)));
                        assert!(
                            not_found || skipped && unknown == UnknownIds::Skip,
                            "{result:?}"
                        );
                    } else {
                        assert_eq!(*result, Ok(Applied::Unchanged), "message {n}");
                        assert!(done(&server, action, n), "message {n}");
                    }
                }
                let mailbox = server.mailbox();
                println!(
                    "{unknown:?}, a change of {alone} units, {gone} gone: {} requests, {} units, {:?}",
                    mailbox.requests.len(),
                    mailbox.units,
                    start.elapsed()
                );
                let most = match (unknown, gone) {
                    (UnknownIds::Skip, _) | (_, 0) => 310,
                    (_, 1) => 2_000,
                    // Never much more than one request for each Message.
                    _ => 5000 * alone * 13 / 10,
                };
                assert!(mailbox.units <= most, "{} units", mailbox.units);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_trash_that_gmail_ignores_goes_one_by_one() {
    for batch_trash in [BatchTrash::Ignored, BatchTrash::Refused] {
        let (server, gmail) = mailbox(400);
        server.mailbox().batch_trash = batch_trash;
        let first: Vec<Action> = (0..200).map(trash).collect();
        let results = gmail.apply_all(&first, Priority::Bulk).await;
        assert_eq!(results, vec![Ok(Applied::Unchanged); 200]);
        assert!((0..200).all(|n| done(&server, trash, n)), "{batch_trash:?}");
        assert_eq!(server.mailbox().count("POST messages/*/trash"), 200);

        // The Account goes on so.
        server.mailbox().count_from_now();
        let second: Vec<Action> = (200..400).map(trash).collect();
        let results = gmail.apply_all(&second, Priority::Bulk).await;
        assert_eq!(results, vec![Ok(Applied::Unchanged); 200]);
        assert!((200..400).all(|n| done(&server, trash, n)));
        assert_eq!(server.mailbox().count(BATCH), 0, "{batch_trash:?}");
        assert_eq!(server.mailbox().requests.len(), 200, "{batch_trash:?}");
        // Marks have nothing to do with it.
        gmail.apply_all(&all(200, star), Priority::Bulk).await;
        assert_eq!(server.mailbox().count(BATCH), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_trash_is_checked_with_a_message_that_still_exists() {
    let (server, gmail) = mailbox(100);
    server.mailbox().unknown_ids = UnknownIds::Skip;
    server.mailbox().batch_trash = BatchTrash::Ignored;
    server.mailbox().delete(&id(0));
    gmail.apply_all(&all(50, trash), Priority::Bulk).await;
    assert!((1..50).all(|n| done(&server, trash, n)));

    // No Message to look at: nothing is proved, so each one goes alone and the next group is
    // looked at.
    let (server, gmail) = mailbox(100);
    server.mailbox().unknown_ids = UnknownIds::Skip;
    for n in 0..3 {
        server.mailbox().delete(&id(n));
    }
    gmail.apply_all(&all(50, trash), Priority::Bulk).await;
    assert_eq!(server.mailbox().count("POST messages/*/trash"), 50);
    let next: Vec<Action> = (50..100).map(trash).collect();
    gmail.apply_all(&next, Priority::Bulk).await;
    assert!((3..100).all(|n| done(&server, trash, n)));
    assert_eq!(server.mailbox().count("POST messages/*/trash"), 50);
}

/// The check of a trash gets no answer: no Message counts as deleted.
#[tokio::test(start_paused = true)]
async fn a_trash_without_its_check_is_not_done() {
    let (server, gmail) = mailbox(100);
    server.mailbox().batch_trash = BatchTrash::Ignored;
    server.mailbox().fail_next_read = Some(503);
    let results = gmail.apply_all(&all(100, trash), Priority::Bulk).await;
    assert!(
        results
            .iter()
            .all(|r| matches!(r, Err(Error::Server { .. })))
    );
    let results = gmail.apply_all(&all(100, trash), Priority::Bulk).await;
    assert_eq!(results, vec![Ok(Applied::Unchanged); 100]);
    assert!((0..100).all(|n| done(&server, trash, n)));
}

/// The second request of three fails. The Messages of the first one keep their answer, nothing
/// more goes out, and the same changes again end well.
#[tokio::test(start_paused = true)]
async fn an_error_of_the_account_keeps_what_is_done() {
    for (trouble, wait) in [
        (
            Trouble::Status(429, Some(30), "rateLimitExceeded"),
            Some(30),
        ),
        (
            Trouble::Status(403, None, "userRateLimitExceeded"),
            Some(60),
        ),
        (Trouble::Status(503, Some(20), "backendError"), Some(20)),
        (Trouble::Status(500, None, "backendError"), None),
        (Trouble::Cut, None),
    ] {
        let (server, gmail) = mailbox(3000);
        server.mailbox().trouble.insert(1, trouble);
        let actions = all(3000, star);
        let results = gmail.apply_all(&actions, Priority::Bulk).await;
        assert_eq!(results[..1000], vec![Ok(Applied::Unchanged); 1000]);
        let error = results[1000].clone().unwrap_err();
        assert!(results[1000..].iter().all(|r| *r == Err(error.clone())));
        match trouble {
            Trouble::Cut => assert!(matches!(error, Error::Offline(_)), "{error:?}"),
            Trouble::Status(..) => {
                assert!(
                    matches!(&error, Error::Server { retry_after, .. } if *retry_after == wait)
                );
            }
        }
        assert_eq!(server.mailbox().count(BATCH), 2, "{trouble:?}");

        let start = Instant::now();
        let again = gmail.apply_all(&actions[1000..], Priority::Bulk).await;
        assert_eq!(again, vec![Ok(Applied::Unchanged); 2000]);
        assert!(start.elapsed() >= Duration::from_secs(wait.unwrap_or(0)));
        assert!((0..3000).all(|n| done(&server, star, n)));
    }
}

/// An access token ends after an hour, also between two requests.
#[tokio::test(start_paused = true)]
async fn a_new_token_goes_on_with_the_same_request() {
    let (server, _) = mailbox(3000);
    let token = FakeToken::rotating(&["old", "new"]);
    let gmail = GmailSource::new(token.clone(), server.uri()).unwrap();
    let refused = Trouble::Status(401, None, "authError");
    server.mailbox().trouble.insert(1, refused);
    let results = gmail.apply_all(&all(3000, star), Priority::Bulk).await;
    assert_eq!(results, vec![Ok(Applied::Unchanged); 3000]);
    assert_eq!(server.mailbox().count(BATCH), 4);
    assert_eq!(token.invalidated(), ["old"]);
}

#[tokio::test(start_paused = true)]
async fn a_label_that_is_gone_is_found_with_two_requests() {
    let (server, gmail) = mailbox(1000);
    server.mailbox().labels.clear();
    let mut actions = all(1000, file);
    actions.extend((0..1000).map(star));
    let results = gmail.apply_all(&actions, Priority::Bulk).await;
    let refused = |r: &Result<Applied, Error>| matches!(r, Err(Error::Rejected(_)));
    assert!(results[..1000].iter().all(refused));
    // The other change of the call still goes out.
    assert_eq!(results[1000..], vec![Ok(Applied::Unchanged); 1000]);
    assert_eq!(
        server.mailbox().requests,
        [BATCH, "GET labels", BATCH].map(str::to_owned)
    );
}

/// Simple numbers that look random, the same in each run.
fn random() -> impl FnMut(usize) -> usize {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    move |below| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    }
}

#[tokio::test(start_paused = true)]
async fn a_mixed_list_does_the_same_as_one_by_one() {
    let mut random = random();
    for unknown in [UnknownIds::Refuse, UnknownIds::Skip] {
        let actions: Vec<Action> = (0..600)
            .map(|n| match random(12) {
                0..=3 => read(n),
                4..=6 => star(n),
                7..=8 => file(n),
                9..=10 => trash(n),
                _ => Action::Delete { remote_id: id(n) },
            })
            .collect();
        let gone: Vec<usize> = (0..5).map(|_| random(600)).collect();
        let mut ends = Vec::new();
        for together in [true, false] {
            let (server, gmail) = mailbox(600);
            server.mailbox().unknown_ids = unknown;
            for n in &gone {
                server.mailbox().delete(&id(*n));
            }
            // Another program put these there.
            for n in (0..600).step_by(7) {
                server
                    .mailbox()
                    .change(&id(n), &["IMPORTANT", "TRASH"], &[]);
            }
            let results = if together {
                gmail.apply_all(&actions, Priority::Bulk).await
            } else {
                hyperbox_core::groups::one_by_one(&gmail, &actions).await
            };
            let messages = server.mailbox().messages.clone();
            ends.push((results, messages));
        }
        assert_eq!(ends[0].1, ends[1].1, "the labels on the server");
        for (n, (many, one)) in ends[0].0.iter().zip(&ends[1].0).enumerate() {
            let skipped = unknown == UnknownIds::Skip && gone.contains(&n);
            assert!(many == one || skipped, "message {n}: {many:?}, {one:?}");
        }
    }
}

/// Notes when each request got its quota: right after it, the request asks for its token.
struct Times(Mutex<Vec<Instant>>);

impl TokenSource for Times {
    fn access_token(&self) -> BoxFuture<'_, Result<String, Error>> {
        self.0.lock().unwrap().push(Instant::now());
        Box::pin(async { Ok(TOKEN.to_owned()) })
    }

    fn invalidate(&self, _: &str) {}
}

/// The changes of many Messages wait behind a body that a person opens after them.
#[tokio::test(start_paused = true)]
async fn a_person_does_not_wait_for_a_large_change() {
    let (server, _) = mailbox(1000);
    let times = Arc::new(Times(Mutex::default()));
    let gmail = GmailSource::new(times.clone(), server.uri()).unwrap();
    // More than the burst of the quota: the next request waits.
    for n in 0..2 {
        gmail.body(&id(n)).await.unwrap();
    }
    times.0.lock().unwrap().clear();
    let start = Instant::now();
    let actions = all(1000, star);
    let open = async {
        tokio::time::sleep(Duration::from_millis(1)).await;
        gmail.body(&id(2)).await.unwrap();
    };
    tokio::join!(gmail.apply_all(&actions, Priority::Bulk), open);
    // At 80 units a second: the 60 of the body, and then the 50 of the changes.
    let first = times.0.lock().unwrap()[0] - start;
    assert!(first >= Duration::from_millis(740), "{first:?}");
    assert_eq!(server.mailbox().requests.len(), 4);
}
