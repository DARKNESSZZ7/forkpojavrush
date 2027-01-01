//! A new Folder (`Mailbox/set create`): one folder each time, and it hides no other.

use hyperbox_conformance::jmap::{FakeJmap, mailbox};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use serde_json::{Value, json};

use super::client;

async fn fake() -> FakeJmap {
    let fake = FakeJmap::start().await;
    let mut closed = mailbox("closed", "Closed", None);
    closed["myRights"] = json!({ "mayCreateChild": false });
    fake.state().mailboxes = vec![
        mailbox("inbox", "Inbox", Some("inbox")),
        mailbox("work", "Work", None),
        closed,
    ];
    fake
}

/// The answer, after a check that the next list has one such row, and the same one.
async fn create(fake: &FakeJmap, parent: Option<&str>, name: &str) -> Result<RemoteFolder> {
    let jmap = client(fake);
    let made = jmap.create_folder(parent, name).await?;
    let listed = jmap.folders().await.unwrap();
    let same: Vec<_> = listed.iter().filter(|f| f.name == name).collect();
    assert_eq!(same, [&made]);
    Ok(made)
}

/// The creates that the server got.
fn asked(fake: &FakeJmap) -> Vec<Value> {
    let calls = fake.calls().into_iter().flatten();
    let sets = calls.filter(|call| call[0] == "Mailbox/set");
    sets.map(|call| call[1]["create"]["new"].clone()).collect()
}

#[tokio::test]
async fn a_folder_is_at_the_top_or_inside_another_one() {
    let fake = fake().await;
    let long = "ä".repeat(200);
    for name in ["Acme", "Entwürfe & 日本", "Clients/Acme", &long] {
        let top = create(&fake, None, name).await.unwrap();
        assert_eq!((&*top.name, top.parent), (name, None));
    }
    let inside = create(&fake, Some("work"), "2026").await.unwrap();
    assert_eq!(inside.parent.as_deref(), Some("work"));
}

#[tokio::test]
async fn a_refusal_gives_the_reason_and_no_folder() {
    let fake = fake().await;
    let exists = create(&fake, None, "Work").await;
    assert!(matches!(&exists, Err(Error::Rejected(e)) if e.contains("exists")));
    let closed = create(&fake, Some("closed"), "Acme").await;
    assert!(matches!(closed, Err(Error::Rejected(_))), "{closed:?}");
    let gone = create(&fake, Some("gone"), "Acme").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert!(asked(&fake).is_empty());

    fake.state().refuse_mailbox = Some(json!({ "type": "invalidProperties" }));
    let refused = create(&fake, None, "Acme").await;
    assert!(matches!(&refused, Err(Error::Rejected(e)) if e.contains("name")));
    assert_eq!(fake.state().mailboxes.len(), 3);
}

#[tokio::test]
async fn a_lost_answer_never_makes_two_folders() {
    let fake = fake().await;
    fake.state().cut_mailbox_set = true;
    create(&fake, Some("work"), "Acme").await.unwrap();
    let again = create(&fake, Some("work"), "Acme").await;
    assert!(matches!(again, Err(Error::Rejected(_))), "{again:?}");
    assert_eq!(fake.state().mailboxes.len(), 4);
}

#[tokio::test]
async fn a_sync_at_the_same_time_sees_one_folder() {
    let fake = fake().await;
    let jmap = client(&fake);
    let (made, listed, again) = tokio::join!(
        jmap.create_folder(None, "Acme"),
        jmap.folders(),
        jmap.create_folder(None, "Acme")
    );
    let (made, again) = (made.unwrap(), again.map(|f| f.remote_id));
    assert!(listed.is_ok());
    let first = made.remote_id.clone();
    assert!(again == Ok(first) || matches!(again, Err(Error::Rejected(_))));
    assert_eq!(fake.state().mailboxes.len(), 4);
}

#[tokio::test]
async fn the_new_folder_shows_and_hides_no_other() {
    let fake = fake().await;
    let subscribe = |to: bool| {
        for mailbox in &mut fake.state().mailboxes {
            mailbox["isSubscribed"] = to.into();
        }
    };
    subscribe(false);
    create(&fake, None, "Acme").await.unwrap();
    subscribe(true);
    create(&fake, None, "Beta").await.unwrap();
    let subscribed: Vec<_> = (asked(&fake).iter())
        .map(|folder| folder["isSubscribed"].clone())
        .collect();
    // The first subscription of an account would hide all folders without one.
    assert_eq!(subscribed, [false, true]);
    let listed = client(&fake).folders().await.unwrap();
    assert!(listed.iter().all(|f| !f.hidden));
}
