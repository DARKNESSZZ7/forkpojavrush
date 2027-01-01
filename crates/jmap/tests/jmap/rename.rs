//! The new name of a Folder (`Mailbox/set update`): one request, and the same id.

use hyperbox_conformance::jmap::{FakeJmap, mailbox};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use serde_json::json;

use super::client;

async fn fake() -> FakeJmap {
    let fake = FakeJmap::start().await;
    let mut closed = mailbox("closed", "Closed", None);
    closed["myRights"] = json!({ "mayRename": false });
    let mut inside = mailbox("2026", "2026", None);
    inside["parentId"] = "work".into();
    fake.state().mailboxes = vec![
        mailbox("inbox", "Inbox", Some("inbox")),
        mailbox("work", "Work", None),
        mailbox("clients", "Clients", None),
        inside,
        closed,
    ];
    fake
}

/// The answer, after a check that the next list has the same row and that no other one changed.
async fn rename(fake: &FakeJmap, id: &str, name: &str) -> Result<RemoteFolder> {
    let jmap = client(fake);
    let mut want = jmap.folders().await?;
    let done = jmap.rename_folder(id, name).await?;
    let row = want.iter_mut().find(|f| f.remote_id == id).unwrap();
    row.name = name.into();
    assert_eq!(*row, done);
    assert_eq!(jmap.folders().await?, want);
    Ok(done)
}

fn requests(fake: &FakeJmap) -> usize {
    let calls = fake.calls().into_iter().flatten();
    calls.filter(|call| call[0] == "Mailbox/set").count()
}

#[tokio::test]
async fn a_folder_gets_its_name_in_one_request() {
    let fake = fake().await;
    let long = "ä".repeat(200);
    for name in [
        "Projects",
        "PROJECTS",
        "Entwürfe & 日本",
        "Clients/Acme",
        &long,
    ] {
        rename(&fake, "work", name).await.unwrap();
    }
    let inside = rename(&fake, "2026", "Work").await.unwrap();
    assert_eq!(inside.parent.as_deref(), Some("work"));
    assert_eq!(requests(&fake), 6);
    rename(&fake, "2026", "Work").await.unwrap();
    assert_eq!(requests(&fake), 6);
}

#[tokio::test]
async fn a_refusal_gives_the_reason_and_keeps_the_name() {
    let fake = fake().await;
    for name in ["Clients", "cLIENTS", "inbox"] {
        let exists = rename(&fake, "work", name).await;
        assert!(matches!(&exists, Err(Error::Rejected(e)) if e.contains("exists")));
    }
    for id in ["closed", "inbox"] {
        let fixed = rename(&fake, id, "New").await;
        assert!(matches!(fixed, Err(Error::Rejected(_))), "{fixed:?}");
    }
    let gone = rename(&fake, "gone", "New").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert_eq!(requests(&fake), 0);

    for (kind, wants) in [("invalidProperties", "name"), ("forbidden", "name")] {
        let refused = [("work".to_owned(), kind.to_owned())];
        fake.state().refused_mailboxes = refused.into();
        let refused = rename(&fake, "work", "New").await;
        assert!(matches!(&refused, Err(Error::Rejected(e)) if e.contains(wants)));
    }
    let refused = [("work".to_owned(), "notFound".to_owned())];
    fake.state().refused_mailboxes = refused.into();
    let gone = rename(&fake, "work", "New").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
}

#[tokio::test]
async fn a_lost_answer_looks_at_the_folder() {
    let fake = fake().await;
    fake.state().cut_mailbox_set = true;
    rename(&fake, "work", "Projects").await.unwrap();
    assert_eq!(requests(&fake), 1);
}

#[tokio::test]
async fn a_sync_at_the_same_time_is_no_problem() {
    let fake = fake().await;
    let jmap = client(&fake);
    let (done, listed) = tokio::join!(jmap.rename_folder("work", "Projects"), jmap.folders());
    assert_eq!(done.unwrap().name, "Projects");
    assert_eq!(listed.unwrap().len(), 5);
}
