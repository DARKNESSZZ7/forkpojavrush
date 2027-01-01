//! Which folders are hidden (`isSubscribed`), and how one is hidden or shown.

use hyperbox_conformance::jmap::{FakeJmap, mailbox};
use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::MailSource;
use hyperbox_jmap::{Jmap, SignIn};
use serde_json::{Value, json};

use super::{FakeToken, TOKEN, client};

/// The Inbox, an unsubscribed Archive, and three folders of the user.
async fn fake_with(subscribed: [bool; 3]) -> FakeJmap {
    let fake = FakeJmap::start().await;
    let folder = |id: &str, role: Option<&str>, subscribed: bool| {
        let mut folder = mailbox(id, id, role);
        folder["isSubscribed"] = subscribed.into();
        folder
    };
    let [work, travel, receipts] = subscribed;
    fake.state().mailboxes = vec![
        folder("inbox", Some("inbox"), true),
        folder("archive", Some("archive"), false),
        folder("work", None, work),
        folder("travel", None, travel),
        folder("receipts", None, receipts),
    ];
    fake
}

/// The same server as the one that Fastmail runs.
fn on_fastmail(fake: &FakeJmap) -> Jmap {
    fake.on_fastmail();
    let session = "https://api.fastmail.com/jmap/session";
    let hosts = ["api.fastmail.com", "fastmailusercontent.com"];
    let token = SignIn::Bearer(FakeToken::new(TOKEN));
    Jmap::routed(token, session, &hosts, &fake.uri()).unwrap()
}

async fn hidden(jmap: &Jmap) -> Vec<String> {
    let folders = jmap.folders().await.unwrap().into_iter();
    folders.filter(|f| f.hidden).map(|f| f.remote_id).collect()
}

/// The updates of each `Mailbox/set`.
fn sets(fake: &FakeJmap) -> Vec<Value> {
    let calls = fake.calls().into_iter().flatten();
    let sets = calls.filter(|call| call[0] == "Mailbox/set");
    sets.map(|call| call[1]["update"].clone()).collect()
}

#[tokio::test]
async fn a_folder_that_the_user_left_is_hidden_and_a_special_one_never() {
    let fake = fake_with([true, false, false]).await;
    assert_eq!(hidden(&client(&fake)).await, ["travel", "receipts"]);
}

/// Stalwart gives `isSubscribed: false` to each new folder. Fastmail gives it only on request.
#[tokio::test]
async fn no_subscription_hides_nothing_except_on_fastmail() {
    let fake = fake_with([false; 3]).await;
    assert!(hidden(&client(&fake)).await.is_empty());
    let all = ["work", "travel", "receipts"];
    assert_eq!(hidden(&on_fastmail(&fake)).await, all);
}

#[tokio::test]
async fn hide_and_show_change_only_that_folder() {
    let fake = fake_with([true, true, false]).await;
    let jmap = client(&fake);
    for _ in 0..2 {
        jmap.set_hidden("travel", true).await.unwrap();
    }
    assert_eq!(hidden(&jmap).await, ["travel", "receipts"]);
    for _ in 0..2 {
        jmap.set_hidden("receipts", false).await.unwrap();
    }
    assert_eq!(hidden(&jmap).await, ["travel"]);
    assert_eq!(
        sets(&fake),
        [
            json!({ "travel": { "isSubscribed": false } }),
            json!({ "receipts": { "isSubscribed": true } }),
        ]
    );
}

#[tokio::test]
async fn the_first_hidden_folder_keeps_the_others() {
    let fake = fake_with([false; 3]).await;
    let jmap = client(&fake);
    jmap.set_hidden("receipts", true).await.unwrap();
    assert_eq!(hidden(&jmap).await, ["receipts"]);
    jmap.set_hidden("receipts", false).await.unwrap();
    assert!(hidden(&jmap).await.is_empty());
}

#[tokio::test]
async fn the_last_folder_that_shows_is_hidden_only_on_fastmail() {
    let fake = fake_with([true, false, false]).await;
    let refused = client(&fake).set_hidden("work", true).await;
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    assert!(sets(&fake).is_empty());
    let jmap = on_fastmail(&fake);
    jmap.set_hidden("work", true).await.unwrap();
    assert_eq!(hidden(&jmap).await, ["work", "travel", "receipts"]);
    jmap.set_hidden("travel", false).await.unwrap();
    assert_eq!(hidden(&jmap).await, ["work", "receipts"]);
}

#[tokio::test]
async fn a_refusal_hides_no_other_folder() {
    let fake = fake_with([false; 3]).await;
    let jmap = client(&fake);
    for (kind, for_good) in [("forbidden", true), ("rateLimit", false)] {
        let refused = [("travel".to_owned(), kind.to_owned())];
        fake.state().refused_mailboxes = refused.into();
        let error = jmap.set_hidden("receipts", true).await.unwrap_err();
        assert_eq!(matches!(error, Error::Rejected(_)), for_good, "{error:?}");
        assert!(hidden(&jmap).await.is_empty());
    }
}

#[tokio::test]
async fn many_folders_go_in_the_calls_that_the_server_takes() {
    let fake = fake_with([false; 3]).await;
    fake.set_limit("maxObjectsInSet", json!(2));
    for n in 0..5 {
        let mut folder = mailbox(&format!("more-{n}"), "More", None);
        folder["isSubscribed"] = false.into();
        fake.state().mailboxes.push(folder);
    }
    let jmap = client(&fake);
    jmap.set_hidden("receipts", true).await.unwrap();
    assert_eq!(hidden(&jmap).await, ["receipts"]);
    assert_eq!(sets(&fake).len(), 4);
}

#[tokio::test]
async fn special_and_missing_folders_have_their_errors() {
    let fake = fake_with([true, true, true]).await;
    let jmap = client(&fake);
    for hide in [true, false] {
        for id in ["inbox", "archive"] {
            let answer = jmap.set_hidden(id, hide).await;
            assert!(matches!(answer, Err(Error::Rejected(_))), "{answer:?}");
        }
        let answer = jmap.set_hidden("gone", hide).await;
        assert!(matches!(answer, Err(Error::NotFound(_))), "{answer:?}");
    }
    assert!(sets(&fake).is_empty());
}
