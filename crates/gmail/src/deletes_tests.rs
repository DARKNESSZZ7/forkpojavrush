//! Permanent deletes of many Messages on a mailbox that keeps the changes, under paused tokio
//! time: the time that goes by is the wait for Gmail's quota.

use std::collections::BTreeSet;
use std::time::Duration;

use hyperbox_conformance::gmail::{FakeMailbox, FakeToken, TOKEN, Trouble};
use hyperbox_core::contract::source::{Action, Applied, MailSource, Priority, SyncCursor};
use hyperbox_core::contract::{Error, Result};
use tokio::time::Instant;

use crate::GmailSource;

const BATCH: &str = "POST messages/batchDelete";
const HISTORY: &str = "GET history";

fn id(n: usize) -> String {
    format!("m{n:05}")
}

fn chosen(numbers: impl IntoIterator<Item = usize>) -> Vec<Action> {
    let numbers = numbers.into_iter();
    numbers
        .map(|n| Action::Delete { remote_id: id(n) })
        .collect()
}

/// Messages 0 to `n`: each tenth one is in Spam, the others are in the trash.
fn mailbox(n: usize) -> (FakeMailbox, GmailSource) {
    let server = FakeMailbox::start();
    for n in 0..n {
        let bin = if n % 10 == 9 { "SPAM" } else { "TRASH" };
        server.mailbox().add(&id(n), &[bin, "UNREAD"]);
    }
    let gmail = GmailSource::new(FakeToken::new(TOKEN), server.uri()).unwrap();
    (server, gmail)
}

fn left(server: &FakeMailbox) -> BTreeSet<String> {
    server.mailbox().messages.keys().cloned().collect()
}

async fn delete(gmail: &GmailSource, actions: &[Action]) -> Vec<Result<Applied>> {
    gmail.apply_all(actions, Priority::Bulk).await
}

#[tokio::test(start_paused = true)]
async fn five_thousand_deletes_take_few_requests() {
    // The whole trash, and a part of it.
    for (all, most) in [(5000, 50), (10_000, 90)] {
        let (server, gmail) = mailbox(all);
        let start = Instant::now();
        let results = delete(&gmail, &chosen((0..5000).map(|n| n * all / 5000))).await;
        assert_eq!(results, vec![Ok(Applied::Gone); 5000]);
        assert_eq!(left(&server).len(), all - 5000);
        let mailbox = server.mailbox();
        let sent = mailbox.requests.len();
        println!(
            "5000 deletes of {all}: {sent} requests, {} units, {:?}",
            mailbox.units,
            start.elapsed()
        );
        assert!(sent <= most, "{sent}");
        assert!(start.elapsed() < Duration::from_secs(12));
    }
}

/// Each answer is the one that the Message gets alone.
#[tokio::test(start_paused = true)]
async fn only_messages_in_the_trash_or_spam_go() {
    let (server, gmail) = mailbox(40);
    {
        let mut mailbox = server.mailbox();
        // Out of the trash, gone before, and in the trash with another label.
        for n in [3, 9, 15, 20] {
            mailbox.change(&id(n), &["INBOX"], &["TRASH", "SPAM"]);
        }
        for n in [1, 2, 4, 5, 6] {
            mailbox.delete(&id(n));
        }
        mailbox.labels.insert("Label_1".into());
        mailbox.change(&id(7), &["Label_1"], &[]);
    }
    let results = delete(&gmail, &chosen(0..30)).await;
    for (n, result) in results.iter().enumerate() {
        let expected = match n {
            3 | 9 | 15 | 20 => Applied::Unchanged,
            _ => Applied::Gone,
        };
        assert_eq!(*result, Ok(expected), "{n}");
    }
    let stay = [3, 9, 15, 20].into_iter().chain(30..40).map(id);
    assert_eq!(left(&server), stay.collect());
}

#[tokio::test(start_paused = true)]
async fn a_message_that_leaves_right_before_the_delete_stays() {
    for request in ["GET messages", HISTORY] {
        let (server, gmail) = mailbox(40);
        server.mailbox().before = Some((
            request.into(),
            Box::new(|mailbox| {
                mailbox.change(&id(3), &["INBOX"], &["TRASH"]);
                mailbox.change(&id(9), &["INBOX"], &["SPAM"]);
                // Back again, and only read: both are in the trash.
                mailbox.change(&id(4), &["INBOX"], &["TRASH"]);
                mailbox.change(&id(4), &["TRASH"], &["INBOX"]);
                mailbox.change(&id(5), &[], &["UNREAD"]);
                mailbox.add("new", &["TRASH"]);
            }),
        ));
        let results = delete(&gmail, &chosen(0..40)).await;
        assert!(server.mailbox().before.is_none());
        for (n, result) in results.iter().enumerate() {
            let expected = match n {
                3 | 9 => Applied::Unchanged,
                _ => Applied::Gone,
            };
            assert_eq!(*result, Ok(expected), "{request} {n}");
        }
        let stay = [id(3), id(9), "new".into()];
        assert_eq!(left(&server), stay.into_iter().collect(), "{request}");
    }
}

/// The list of the trash can be a little behind. The history since the last sync knows more.
#[tokio::test(start_paused = true)]
async fn an_old_list_deletes_nothing_that_left_since_the_last_sync() {
    let (server, gmail) = mailbox(20);
    let since = SyncCursor(format!("history:{}", server.mailbox().history_id()));
    gmail.sync(Some(&since), 100).await.unwrap();
    {
        let mut mailbox = server.mailbox();
        mailbox.change(&id(3), &["INBOX"], &["TRASH"]);
        mailbox.old_trash.insert(id(3));
    }
    let results = delete(&gmail, &chosen(0..20)).await;
    assert_eq!(results[3], Ok(Applied::Unchanged));
    assert_eq!(left(&server), [id(3)].into_iter().collect());
}

#[tokio::test(start_paused = true)]
async fn an_error_between_two_groups_keeps_what_is_done() {
    for trouble in [
        Trouble::Cut,
        Trouble::Status(429, Some(30), "rateLimitExceeded"),
        Trouble::Status(503, None, "backendError"),
    ] {
        let (server, gmail) = mailbox(3010);
        server.mailbox().trouble.insert(1, trouble);
        let actions = chosen(0..3000);
        let results = delete(&gmail, &actions).await;
        let done = results.iter().filter(|r| **r == Ok(Applied::Gone)).count();
        assert_eq!(done, 1000, "{trouble:?}");
        assert!(
            matches!(results[1000], Err(Error::Offline(_) | Error::Server { .. })),
            "{:?}",
            results[1000]
        );
        assert!(results[1000..].iter().all(|r| r.is_err()));

        // The next try: the ones that went without an answer cost no request each.
        server.mailbox().count_from_now();
        let results = delete(&gmail, &actions[1000..]).await;
        assert!(results.iter().all(|r| *r == Ok(Applied::Gone)));
        assert_eq!(left(&server), (3000..3010).map(id).collect());
        assert_eq!(server.mailbox().count("GET messages/*"), 0, "{trouble:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_sign_in_without_the_right_refuses_all_of_them_at_once() {
    let (server, gmail) = mailbox(1000);
    server.mailbox().change(&id(3), &["INBOX"], &["TRASH"]);
    server.mailbox().keeps_mail = true;
    let results = delete(&gmail, &chosen(0..1000)).await;
    for (n, result) in results.iter().enumerate() {
        match n {
            3 => assert_eq!(*result, Ok(Applied::Unchanged)),
            _ => assert_eq!(*result, Err(crate::error::may_not_delete()), "{n}"),
        }
    }
    assert_eq!(left(&server).len(), 1000);
    assert_eq!(server.mailbox().count(BATCH), 1);
    assert!(server.mailbox().requests.len() < 10);
}
