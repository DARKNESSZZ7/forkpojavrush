//! The new place of a Folder (`Mailbox/set update` of `parentId`): one request, and the same id.

use hyperbox_conformance::jmap::{FakeJmap, mailbox};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use serde_json::json;

use super::client;

async fn fake() -> FakeJmap {
    let fake = FakeJmap::start().await;
    let inside = |id: &str, name: &str, parent: &str| {
        let mut made = mailbox(id, name, None);
        made["parentId"] = parent.into();
        made
    };
    let mut closed = mailbox("closed", "Closed", None);
    closed["myRights"] = json!({ "mayRename": false, "mayCreateChild": false });
    fake.state().mailboxes = vec![
        mailbox("inbox", "Inbox", Some("inbox")),
        mailbox("work", "Work", None),
        mailbox("clients", "Clients", None),
        inside("2026", "2026", "work"),
        inside("other", "WORK", "clients"),
        closed,
    ];
    fake
}

/// The answer, after a check that the next list has the same row and that no other one changed.
async fn put(fake: &FakeJmap, id: &str, parent: Option<&str>) -> Result<RemoteFolder> {
    let jmap = client(fake);
    let mut want = jmap.folders().await?;
    let done = jmap.move_folder(id, parent).await?;
    let row = want.iter_mut().find(|f| f.remote_id == id).unwrap();
    row.parent = parent.map(str::to_owned);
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
async fn a_folder_goes_to_its_place_in_one_request() {
    let fake = fake().await;
    for parent in [Some("clients"), None, Some("inbox"), Some("work")] {
        put(&fake, "2026", parent).await.unwrap();
    }
    assert_eq!(requests(&fake), 4);
    // It is there already.
    put(&fake, "2026", Some("work")).await.unwrap();
    assert_eq!(requests(&fake), 4);
}

#[tokio::test]
async fn a_refusal_gives_the_reason_and_keeps_the_place() {
    let fake = fake().await;
    let exists = put(&fake, "work", Some("clients")).await;
    assert!(matches!(&exists, Err(Error::Rejected(e)) if e.contains("exists")));
    for (id, parent) in [
        ("work", "2026"),
        ("work", "closed"),
        ("work", "gone"),
        ("closed", "work"),
        ("inbox", "work"),
    ] {
        let refused = put(&fake, id, Some(parent)).await;
        assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    }
    let gone = put(&fake, "gone", None).await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert_eq!(requests(&fake), 0);

    let refused = [("2026".to_owned(), "forbidden".to_owned())];
    fake.state().refused_mailboxes = refused.into();
    let refused = put(&fake, "2026", None).await;
    assert!(matches!(&refused, Err(Error::Rejected(e)) if e.contains("place")));
}

#[tokio::test]
async fn a_lost_answer_looks_at_the_folder() {
    let fake = fake().await;
    fake.state().cut_mailbox_set = true;
    put(&fake, "2026", None).await.unwrap();
    assert_eq!(requests(&fake), 1);
}
