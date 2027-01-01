//! Permanent deletes of many Emails in one `Email/set` against the fake.

use hyperbox_conformance::jmap::{FakeJmap, Fault, JmapState, SetFault, email};
use hyperbox_core::contract::source::{Action, Applied, MailSource, Priority};
use hyperbox_core::contract::{Error, Result};
use serde_json::json;

use super::client;

fn id(n: usize) -> String {
    format!("e{n}")
}

/// Emails `e0`, `e1`, …: each tenth one is in Spam, the others are in the Trash.
async fn fake_with(emails: usize) -> FakeJmap {
    let fake = FakeJmap::start().await;
    for n in 0..emails {
        let bin = if n % 10 == 9 { "mb-junk" } else { "mb-trash" };
        fake.add_email(email(&id(n), bin, "2026-11-20T08:00:00Z"));
    }
    fake
}

fn chosen(numbers: impl IntoIterator<Item = usize>) -> Vec<Action> {
    let numbers = numbers.into_iter();
    numbers
        .map(|n| Action::Delete { remote_id: id(n) })
        .collect()
}

async fn delete(fake: &FakeJmap, actions: &[Action]) -> Vec<Result<Applied>> {
    client(fake).apply_all(actions, Priority::Bulk).await
}

fn left(fake: &FakeJmap) -> Vec<String> {
    let state = fake.state();
    let ids = state.emails.iter().map(|e| e["id"].as_str().unwrap());
    ids.map(str::to_owned).collect()
}

fn move_to(state: &mut JmapState, n: usize, mailboxes: &[&str]) {
    let map: serde_json::Map<_, _> = mailboxes
        .iter()
        .map(|id| ((*id).to_owned(), json!(true)))
        .collect();
    state.update_email(&id(n), |e| e["mailboxIds"] = json!(map));
}

#[tokio::test]
async fn five_thousand_deletes_take_few_requests() {
    let fake = fake_with(5_010).await;
    fake.set_limit("maxObjectsInSet", json!(500));
    let jmap = client(&fake);
    for group in chosen(0..5_000).chunks(1_000) {
        let results = jmap.apply_all(group, Priority::Bulk).await;
        assert_eq!(results, vec![Ok(Applied::Gone); 1_000]);
    }
    assert_eq!(left(&fake), (5_000..5_010).map(id).collect::<Vec<_>>());
    // A look and a change for each 500, and the list of the folders for each group.
    let sent = fake.state().requests.len();
    println!("5000 deletes: {sent} requests");
    assert!(sent <= 30, "{sent}");
}

/// What every email gets, also when the mail changes right after the look.
async fn mixed(change: bool) {
    let fake = fake_with(30).await;
    let changes = |state: &mut JmapState| {
        state.after_email_get = None;
        move_to(state, 1, &["mb-inbox"]);
        move_to(state, 2, &["mb-trash", "mb-travel"]);
        move_to(state, 3, &["mb-trash", "mb-junk"]);
        state.emails.retain(|e| e["id"] != "e4");
        state.add_email(email("new", "mb-trash", "2026-11-20T09:00:00Z"));
    };
    if change {
        fake.state().after_email_get = Some(changes);
    } else {
        changes(&mut fake.state());
    }
    let results = delete(&fake, &chosen(0..20)).await;
    for (n, result) in results.iter().enumerate() {
        let expected = match n {
            1 | 2 => Applied::Unchanged,
            _ => Applied::Gone,
        };
        assert_eq!(*result, Ok(expected), "{n}");
    }
    let mut stay = vec![id(1), id(2)];
    stay.extend((20..30).map(id));
    stay.push("new".into());
    assert_eq!(left(&fake), stay);
    let state = fake.state();
    assert_eq!(state.emails[1]["mailboxIds"], json!({ "mb-travel": true }));
}

#[tokio::test]
async fn only_emails_that_are_in_the_trash_or_spam_alone_go() {
    mixed(false).await;
    mixed(true).await;
}

#[tokio::test]
async fn an_error_between_two_parts_keeps_what_is_done() {
    let answer = |status, retry_after| {
        SetFault::Refused(Fault {
            status,
            retry_after,
            body: json!({}),
        })
    };
    for (fault, name) in [
        (SetFault::Cut, "cut"),
        (answer(503, None), "503"),
        (answer(429, Some(30)), "429"),
    ] {
        let fake = fake_with(60).await;
        fake.set_limit("maxObjectsInSet", json!(20));
        fake.state().set_faults.insert(2, fault);
        let results = delete(&fake, &chosen(0..50)).await;
        assert_eq!(results[..20], vec![Ok(Applied::Gone); 20], "{name}");
        assert!(
            (results[20..].iter())
                .all(|r| matches!(r, Err(Error::Offline(_) | Error::Server { .. }))),
            "{name}: {:?}",
            results[20]
        );
        let again = delete(&fake, &chosen(20..50)).await;
        assert_eq!(again, vec![Ok(Applied::Gone); 30], "{name}");
        assert_eq!(left(&fake), (50..60).map(id).collect::<Vec<_>>(), "{name}");
    }
}

#[tokio::test]
async fn one_answer_for_each_email() {
    let fake = fake_with(10).await;
    fake.state().set_faults.insert(1, SetFault::Unnamed("e3"));
    let results = delete(&fake, &chosen(0..5)).await;
    for (n, result) in results.iter().enumerate() {
        match n {
            3 => assert!(matches!(result, Err(Error::Server { .. })), "{result:?}"),
            _ => assert_eq!(*result, Ok(Applied::Gone)),
        }
    }
    fake.state().refuse_set = Some("forbidden".into());
    let results = delete(&fake, &chosen(5..10)).await;
    assert!(
        (results.iter()).all(|r| matches!(r, Err(Error::Rejected(_)))),
        "{results:?}"
    );
    assert_eq!(left(&fake).len(), 5);
}

#[tokio::test]
async fn a_server_that_takes_less_than_it_says_gets_smaller_parts() {
    let fake = fake_with(40).await;
    fake.state().max_set = Some(7);
    let results = delete(&fake, &chosen(0..40)).await;
    assert_eq!(results, vec![Ok(Applied::Gone); 40]);
}
