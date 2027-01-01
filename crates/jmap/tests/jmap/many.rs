//! Changes of many Emails in one `Email/set` against the fake.

use hyperbox_conformance::jmap::{FakeJmap, Fault, SetFault, email, mailbox};
use hyperbox_core::contract::model::FlagChanges;
use hyperbox_core::contract::source::{Action, Applied, MailSource, Priority};
use hyperbox_core::contract::{Error, Result};
use serde_json::{Value, json};

use super::client;

/// Emails `e0`, `e1`, … in the Inbox.
async fn fake_with(emails: usize) -> FakeJmap {
    let fake = FakeJmap::start().await;
    for n in 0..emails {
        fake.add_email(email(&id(n), "mb-inbox", "2026-11-20T08:00:00Z"));
    }
    fake
}

fn id(n: usize) -> String {
    format!("e{n}")
}

fn star(n: usize, on: bool) -> Action {
    flags(n, None, Some(on))
}

fn read(n: usize) -> Action {
    flags(n, Some(true), None)
}

fn flags(n: usize, seen: Option<bool>, starred: Option<bool>) -> Action {
    Action::SetFlags {
        remote_id: id(n),
        changes: FlagChanges {
            seen,
            starred,
            answered: None,
        },
    }
}

fn move_to(n: usize, add: &str, remove: &str) -> Action {
    Action::Move {
        remote_id: id(n),
        add: vec![add.into()],
        remove: vec![remove.into()],
    }
}

fn archive(n: usize) -> Action {
    move_to(n, "mb-archive", "mb-inbox")
}

fn trash(n: usize) -> Action {
    Action::Trash { remote_id: id(n) }
}

async fn apply(fake: &FakeJmap, actions: &[Action]) -> Vec<Result<Applied>> {
    client(fake).apply_all(actions, Priority::Bulk).await
}

/// The number of Emails in each `Email/set` that reached the server.
fn sets(fake: &FakeJmap) -> Vec<usize> {
    let calls = fake.calls();
    let sets = calls.iter().flatten().filter(|c| c[0] == "Email/set");
    sets.map(|c| c[1]["update"].as_object().map_or(0, |u| u.len()))
        .collect()
}

fn count(fake: &FakeJmap, method: &str) -> usize {
    let calls = fake.calls();
    calls.iter().flatten().filter(|c| c[0] == method).count()
}

/// The numbers of the Emails that have this keyword.
fn having(fake: &FakeJmap, keyword: &str) -> Vec<usize> {
    numbers(fake, |email| email["keywords"][keyword] == true)
}

/// The numbers of the Emails that are in this mailbox and in no other.
fn only_in(fake: &FakeJmap, mailbox: &str) -> Vec<usize> {
    numbers(fake, |email| {
        email["mailboxIds"] == json!({ mailbox: true })
    })
}

fn numbers(fake: &FakeJmap, which: impl Fn(&Value) -> bool) -> Vec<usize> {
    let state = fake.state();
    let emails = state.emails.iter().filter(|email| which(email));
    emails
        .map(|email| email["id"].as_str().unwrap()[1..].parse().unwrap())
        .collect()
}

fn refused(status: u16, retry_after: Option<u64>) -> SetFault {
    SetFault::Refused(Fault {
        status,
        retry_after,
        body: json!({}),
    })
}

#[tokio::test]
async fn five_thousand_changes_are_ten_requests() {
    let fake = fake_with(5_000).await;
    fake.set_limit("maxObjectsInSet", json!(500));
    let jmap = client(&fake);
    for (kind, change, looks) in [
        ("mark", read as fn(usize) -> Action, 0),
        ("star", |n| star(n, true), 0),
        ("move", archive, 0),
        ("trash", trash, 1),
    ] {
        fake.state().requests.clear();
        let actions: Vec<_> = (0..5_000).map(change).collect();
        for group in actions.chunks(1_000) {
            let results = jmap.apply_all(group, Priority::Bulk).await;
            assert_eq!(results, vec![Ok(Applied::Unchanged); group.len()], "{kind}");
        }
        assert_eq!(sets(&fake), [500; 10], "{kind}");
        let groups = actions.len() / 1_000;
        assert_eq!(fake.state().requests.len(), 10 + looks * groups, "{kind}");
    }
    let all: Vec<_> = (0..5_000).collect();
    assert_eq!(having(&fake, "$seen"), all);
    assert_eq!(having(&fake, "$flagged"), all);
    assert_eq!(only_in(&fake, "mb-trash"), all);
}

#[tokio::test]
async fn each_email_gets_its_own_answer() {
    let fake = fake_with(6).await;
    fake.state().set_faults.insert(1, SetFault::Unnamed("e4"));
    let actions = [
        archive(0),
        // It would be in no mailbox.
        Action::Move {
            remote_id: id(1),
            add: vec![],
            remove: vec!["mb-inbox".into()],
        },
        // The server has it no more.
        archive(77),
        archive(3),
        archive(4),
        // Nothing to change, and an id that is not from this server.
        flags(5, None, None),
        Action::Trash {
            remote_id: "../e5".into(),
        },
    ];
    let results = apply(&fake, &actions).await;
    let done = Ok(Applied::Unchanged);
    assert_eq!(results[0], done);
    assert!(
        matches!(&results[1], Err(Error::Rejected(text)) if text.contains("invalidProperties")),
        "{results:?}"
    );
    assert_eq!(results[2], done);
    assert_eq!(results[3], done);
    assert!(
        matches!(&results[4], Err(Error::Server { .. })),
        "{results:?}"
    );
    assert_eq!(results[5], done);
    assert!(matches!(&results[6], Err(Error::Invalid(_))), "{results:?}");
    assert_eq!(sets(&fake), [5], "the refused one costs no more requests");
    assert_eq!(only_in(&fake, "mb-archive"), [0, 3, 4]);
    assert_eq!(only_in(&fake, "mb-inbox"), [1, 2, 5]);
}

#[tokio::test]
async fn the_limit_of_the_server_holds() {
    for (told, parts) in [
        (json!(1), vec![1; 10]),
        (json!(200), vec![200, 50]),
        (json!(null), vec![100, 100, 50]),
        (json!(0), vec![100, 100, 50]),
        (json!("500"), vec![100, 100, 50]),
    ] {
        let emails = parts.iter().sum();
        let fake = fake_with(emails).await;
        fake.set_limit("maxObjectsInSet", told.clone());
        let actions: Vec<_> = (0..emails).map(read).collect();
        let results = apply(&fake, &actions).await;
        assert_eq!(results, vec![Ok(Applied::Unchanged); emails], "{told}");
        assert_eq!(sets(&fake), parts, "{told}");
        assert_eq!(having(&fake, "$seen").len(), emails, "{told}");
    }
}

#[tokio::test]
async fn a_server_that_takes_less_than_it_says_gets_smaller_parts() {
    let fake = fake_with(500).await;
    fake.set_limit("maxObjectsInSet", json!(500));
    fake.state().max_set = Some(100);
    let actions: Vec<_> = (0..500).map(read).collect();
    let results = apply(&fake, &actions).await;
    assert_eq!(results, vec![Ok(Applied::Unchanged); 500]);
    // It does not try the large parts again.
    let parts = sets(&fake);
    assert_eq!(parts[..3], [500, 250, 125]);
    assert!(parts[3..].iter().all(|n| *n <= 100), "{parts:?}");
    assert!(parts.len() <= 15, "{parts:?}");
}

#[tokio::test]
async fn a_request_that_is_too_large_gets_smaller_parts() {
    // The size that the session tells holds before anything goes out.
    let fake = fake_with(300).await;
    fake.set_limit("maxSizeRequest", json!(4_000));
    let actions: Vec<_> = (0..300).map(read).collect();
    let results = apply(&fake, &actions).await;
    assert_eq!(results, vec![Ok(Applied::Unchanged); 300]);
    assert!(sets(&fake).iter().all(|n| *n <= 150), "{:?}", sets(&fake));

    // A server or a proxy before it that takes less.
    let limit = json!({ "type": "urn:ietf:params:jmap:error:limit", "limit": "maxSizeRequest" });
    for (status, body) in [(413, json!({})), (400, limit)] {
        let fake = fake_with(300).await;
        let fault = Fault {
            status,
            retry_after: None,
            body,
        };
        fake.state().set_faults.insert(1, SetFault::Refused(fault));
        let results = apply(&fake, &actions).await;
        assert_eq!(results, vec![Ok(Applied::Unchanged); 300], "{status}");
        assert_eq!(sets(&fake), [300, 150, 150], "{status}");
    }

    // Not one Email fits: each one ends, none goes for ever.
    let fake = fake_with(3).await;
    fake.state().max_set = Some(0);
    let results = apply(&fake, &actions[..3]).await;
    assert!(
        results.iter().all(|r| matches!(r, Err(Error::Rejected(_)))),
        "{results:?}"
    );
}

#[tokio::test]
async fn an_error_of_the_account_ends_the_call_and_keeps_what_is_done() {
    for (fault, kind) in [
        (refused(401, None), "auth"),
        (refused(429, Some(30)), "wait"),
        (refused(500, None), "server"),
        (SetFault::Cut, "offline"),
    ] {
        let fake = fake_with(30).await;
        fake.set_limit("maxObjectsInSet", json!(10));
        {
            // Twice: a refused token is refreshed once.
            let faults = &mut fake.state().set_faults;
            faults.extend([(2, fault.clone()), (3, fault)]);
        }
        let actions: Vec<_> = (0..30).map(archive).collect();
        let results = apply(&fake, &actions).await;
        assert_eq!(results[..10], vec![Ok(Applied::Unchanged); 10], "{kind}");
        let error = results[10].clone().unwrap_err();
        let right = match &error {
            Error::Auth(_) => kind == "auth",
            Error::Server { retry_after, .. } => match retry_after {
                Some(_) => kind == "wait",
                None => kind == "server",
            },
            Error::Offline(_) => kind == "offline",
            _ => false,
        };
        assert!(right, "{kind}: {error:?}");
        assert_eq!(results[10..], vec![Err(error); 20], "{kind}");
        assert_eq!(sets(&fake).last(), Some(&10), "{kind}");
        // The next try does the rest, also what was done without an answer.
        if kind == "wait" {
            continue;
        }
        fake.state().set_faults.clear();
        let results = apply(&fake, &actions[10..]).await;
        assert_eq!(results, vec![Ok(Applied::Unchanged); 20], "{kind}");
        assert_eq!(
            only_in(&fake, "mb-archive"),
            (0..30).collect::<Vec<_>>(),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn two_changes_of_one_email_keep_their_order() {
    let fake = fake_with(3).await;
    let actions = [
        star(0, true),
        star(1, true),
        star(0, false),
        archive(1),
        move_to(1, "mb-travel", "mb-archive"),
        star(2, true),
    ];
    let results = apply(&fake, &actions).await;
    assert_eq!(results, vec![Ok(Applied::Unchanged); 6]);
    assert_eq!(sets(&fake), [2, 2, 2]);
    assert_eq!(having(&fake, "$flagged"), [1, 2]);
    assert_eq!(only_in(&fake, "mb-travel"), [1]);
}

#[tokio::test]
async fn the_trash_is_looked_up_once_for_each_call() {
    let fake = fake_with(4).await;
    let jmap = client(&fake);
    let first = jmap.apply_all(&[trash(0), trash(1)], Priority::Bulk).await;
    assert_eq!(first, vec![Ok(Applied::Unchanged); 2]);
    assert_eq!(count(&fake, "Mailbox/query"), 1);
    assert_eq!(only_in(&fake, "mb-trash"), [0, 1]);

    // Another client replaces the Trash.
    {
        let mut state = fake.state();
        state.mailboxes.retain(|m| m["id"] != "mb-trash");
        let new = mailbox("mb-trash2", "Trash", Some("trash"));
        state.mailboxes.push(new);
    }
    let second = jmap.apply_all(&[trash(2)], Priority::Bulk).await;
    assert_eq!(second, vec![Ok(Applied::Unchanged)]);
    assert_eq!(only_in(&fake, "mb-trash2"), [2]);

    // Without one, only the Emails that go there stay.
    fake.state().mailboxes.retain(|m| m["id"] != "mb-trash2");
    let third = jmap
        .apply_all(&[trash(3), star(3, true)], Priority::Bulk)
        .await;
    assert!(matches!(third[0], Err(Error::Rejected(_))), "{third:?}");
    assert_eq!(third[1], Ok(Applied::Unchanged));
    assert_eq!(only_in(&fake, "mb-inbox"), [3]);
}

#[tokio::test]
async fn a_folder_that_is_gone_refuses_only_the_emails_that_go_there() {
    let fake = fake_with(4).await;
    fake.state().mailboxes.retain(|m| m["id"] != "mb-travel");
    let actions = [
        move_to(0, "mb-travel", "mb-inbox"),
        archive(1),
        move_to(2, "mb-travel", "mb-inbox"),
        archive(3),
    ];
    let results = apply(&fake, &actions).await;
    for n in [0, 2] {
        assert!(matches!(results[n], Err(Error::Rejected(_))), "{results:?}");
    }
    assert_eq!(only_in(&fake, "mb-inbox"), [0, 2]);
    assert_eq!(only_in(&fake, "mb-archive"), [1, 3]);
}

#[tokio::test]
async fn what_another_program_changed_stays() {
    let fake = fake_with(3).await;
    for n in 0..3 {
        fake.update_email(&id(n), |email| {
            email["keywords"]["work"] = json!(true);
            email["keywords"]["$answered"] = json!(true);
            email["mailboxIds"]["mb-travel"] = json!(true);
        });
    }
    let actions = [read(0), star(1, true), archive(2)];
    assert_eq!(
        apply(&fake, &actions).await,
        vec![Ok(Applied::Unchanged); 3]
    );
    let all = [0, 1, 2];
    assert_eq!(having(&fake, "work"), all);
    assert_eq!(having(&fake, "$answered"), all);
    let state = fake.state();
    for email in &state.emails {
        assert_eq!(email["mailboxIds"]["mb-travel"], true, "{email}");
    }
}

/// The same random actions in one call and one by one: the same results and the same Emails.
#[tokio::test]
async fn many_at_once_do_the_same_as_one_by_one() {
    const EMAILS: usize = 12;
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut random = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    let boxes = ["mb-inbox", "mb-archive", "mb-travel", "mb-trash", "mb-gone"];
    for round in 0..40 {
        let (together, single) = (fake_with(EMAILS).await, fake_with(EMAILS).await);
        let most = 2 + random(8);
        together.set_limit("maxObjectsInSet", json!(most));
        let actions: Vec<_> = (0..16)
            .map(|_| {
                // Two of the Emails are not on the server.
                let n = random(EMAILS + 2);
                match random(20) {
                    0..9 => flags(
                        n,
                        [None, Some(true), Some(false)][random(3)],
                        Some(n % 2 == 0),
                    ),
                    9..17 => move_to(n, boxes[random(5)], boxes[random(5)]),
                    17..19 => trash(n),
                    _ => Action::Delete { remote_id: id(n) },
                }
            })
            .collect();
        let many = apply(&together, &actions).await;
        for (at, action) in actions.iter().enumerate() {
            // A new client each time: one holds a rate of requests, which takes the test's time.
            let alone = client(&single).apply(action).await;
            assert_eq!(many[at], alone, "{round}: {action:?}");
        }
        assert_eq!(together.state().emails, single.state().emails, "{round}");
        assert!(sets(&together).iter().all(|n| *n <= most), "{round}");
        assert!(sets(&together).len() < sets(&single).len());
    }
}
