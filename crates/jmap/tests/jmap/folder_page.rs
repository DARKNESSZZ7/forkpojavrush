//! A page of the open folder and a recheck of single Emails, against the fake.

use hyperbox_conformance::jmap::{FakeJmap, email};
use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::{Change, MailSource, SyncCursor};
use serde_json::json;

use super::client;

fn ids(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .filter_map(|c| match c {
            Change::Summary(s) => Some(s.remote_id.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_open_folder_pages_newest_first_and_only_its_own_mail() {
    let fake = FakeJmap::start().await;
    for i in 1..=5 {
        let mailbox = if i % 2 == 0 { "mb-travel" } else { "mb-inbox" };
        fake.add_email(email(
            &format!("e{i}"),
            mailbox,
            &format!("2026-11-20T08:0{i}:00Z"),
        ));
    }
    let jmap = client(&fake);
    let first = jmap.folder_page("mb-inbox", None, 2).await.unwrap();
    assert_eq!(ids(&first.changes), ["e5", "e3"]);
    assert!(first.more);
    let second = jmap
        .folder_page("mb-inbox", Some(&first.cursor), 2)
        .await
        .unwrap();
    assert_eq!(ids(&second.changes), ["e1"]);
    assert!(!second.more);
    // A cursor belongs to its folder.
    assert!(matches!(
        jmap.folder_page("mb-travel", Some(&first.cursor), 2).await,
        Err(Error::CursorExpired(_))
    ));
    let junk = SyncCursor("{}".into());
    assert!(matches!(
        jmap.folder_page("mb-inbox", Some(&junk), 2).await,
        Err(Error::CursorExpired(_))
    ));
}

#[tokio::test]
async fn a_recheck_gives_the_state_or_deleted() {
    let fake = FakeJmap::start().await;
    fake.add_email(email("e1", "mb-inbox", "2026-11-20T08:00:00Z"));
    fake.update_email("e1", |e| e["keywords"] = json!({ "$seen": true }));
    let changes = client(&fake)
        .recheck_members(&["e1".into(), "gone".into()])
        .await
        .unwrap();
    assert!(changes.iter().any(
        |c| matches!(c, Change::Flags { remote_id, flags } if remote_id == "e1" && flags.seen)
    ));
    assert!(changes.iter().any(
        |c| matches!(c, Change::Folders { remote_id, folders } if remote_id == "e1" && folders == &["mb-inbox"])
    ));
    assert!(
        changes
            .iter()
            .any(|c| matches!(c, Change::Deleted { remote_id } if remote_id == "gone"))
    );
}
