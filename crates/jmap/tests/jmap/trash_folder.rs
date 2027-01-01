//! A Folder that goes to Trash (`Mailbox/set update` of `parentId`): one request, and the same id.
//! An empty one goes for good with `Mailbox/set destroy`.

use hyperbox_conformance::jmap::{FakeJmap, mailbox};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use serde_json::{Value, json};

use super::client;

fn inside(id: &str, name: &str, parent: &str) -> Value {
    let mut made = mailbox(id, name, None);
    made["parentId"] = parent.into();
    made
}

async fn fake() -> FakeJmap {
    let fake = FakeJmap::start().await;
    let mut closed = mailbox("closed", "Closed", None);
    closed["myRights"] = json!({ "mayDelete": false });
    fake.state().mailboxes = vec![
        mailbox("inbox", "Inbox", Some("inbox")),
        mailbox("trash", "Trash", Some("trash")),
        mailbox("work", "Work", None),
        inside("2026", "2026", "work"),
        inside("june", "June", "2026"),
        closed,
    ];
    fake
}

/// The answer, after a check that the next list has the same row and that no other one changed.
async fn trash(fake: &FakeJmap, id: &str) -> Result<RemoteFolder> {
    let jmap = client(fake);
    let mut want = jmap.folders().await?;
    let done = jmap.trash_folder(id).await?.unwrap();
    let row = want.iter_mut().find(|f| f.remote_id == id).unwrap();
    row.parent.clone_from(&done.parent);
    row.name.clone_from(&done.name);
    assert_eq!(*row, done);
    let mut now = jmap.folders().await?;
    now.sort_by(|a, b| a.remote_id.cmp(&b.remote_id));
    want.sort_by(|a, b| a.remote_id.cmp(&b.remote_id));
    assert_eq!(now, want);
    Ok(done)
}

fn requests(fake: &FakeJmap) -> usize {
    let calls = fake.calls().into_iter().flatten();
    calls.filter(|call| call[0] == "Mailbox/set").count()
}

#[tokio::test]
async fn a_folder_goes_to_trash_in_one_request() {
    let fake = fake().await;
    let done = trash(&fake, "work").await.unwrap();
    assert_eq!(
        (&*done.name, done.parent.as_deref()),
        ("Work", Some("trash"))
    );
    assert_eq!(requests(&fake), 1);
    // It is there already, and so is the one inside it.
    for id in ["work", "june"] {
        trash(&fake, id).await.unwrap();
    }
    assert_eq!(requests(&fake), 1);
}

#[tokio::test]
async fn a_taken_name_gets_a_number_in_the_same_request() {
    let fake = fake().await;
    fake.state().mailboxes.push(inside("old", "WORK", "trash"));
    assert_eq!(trash(&fake, "work").await.unwrap().name, "Work 2");
    assert_eq!(requests(&fake), 1);
}

#[tokio::test]
async fn a_refusal_keeps_the_folder() {
    let fake = fake().await;
    for id in ["inbox", "trash", "closed"] {
        let refused = trash(&fake, id).await;
        assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    }
    let gone = trash(&fake, "gone").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert_eq!(requests(&fake), 0);

    let refused = [("work".to_owned(), "forbidden".to_owned())];
    fake.state().refused_mailboxes = refused.into();
    let refused = trash(&fake, "work").await;
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
}

#[tokio::test]
async fn a_lost_answer_looks_at_the_folder() {
    let fake = fake().await;
    fake.state().mailboxes.push(inside("old", "Work", "trash"));
    fake.state().cut_mailbox_set = true;
    assert_eq!(trash(&fake, "work").await.unwrap().name, "Work 2");
    assert_eq!(requests(&fake), 1);
}

#[tokio::test]
async fn an_empty_folder_goes_for_good() {
    let fake = fake().await;
    client(&fake).delete_folder("june").await.unwrap();
    let left = client(&fake).folders().await.unwrap();
    assert!(left.iter().all(|f| f.remote_id != "june"));
    assert_eq!(left.len(), 5);
    assert_eq!(requests(&fake), 1);
    // Another device was first.
    client(&fake).delete_folder("june").await.unwrap();
    assert_eq!(requests(&fake), 1);
}

#[tokio::test]
async fn a_folder_with_mail_or_a_folder_inside_stays() {
    let fake = fake().await;
    fake.state().emails = vec![json!({ "id": "new", "mailboxIds": { "june": true } })];
    for id in ["june", "2026", "inbox", "trash", "closed"] {
        let refused = client(&fake).delete_folder(id).await;
        assert!(
            matches!(refused, Err(Error::Rejected(_))),
            "{id}: {refused:?}"
        );
    }
    // Only the server knows about the mail.
    assert_eq!(requests(&fake), 1);
    assert_eq!(fake.state().mailboxes.len(), 6);
    assert_eq!(fake.state().emails.len(), 1);
}

#[tokio::test]
async fn a_delete_with_a_lost_answer_is_done() {
    let fake = fake().await;
    fake.state().cut_mailbox_set = true;
    client(&fake).delete_folder("june").await.unwrap();
    assert_eq!(requests(&fake), 1);
    assert_eq!(fake.state().mailboxes.len(), 5);
}
