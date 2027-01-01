//! Flags, moves, trash and the permanent delete against the fake.

use std::collections::HashMap;

use hyperbox_conformance::jmap::{FakeJmap, email, mailbox};
use hyperbox_core::contract::model::FlagChanges;
use hyperbox_core::contract::source::{Action, Applied, Change, MailSource};
use hyperbox_core::contract::{Error, Result};
use serde_json::{Value, json};

use super::client;

async fn fake_with_mail() -> FakeJmap {
    let fake = FakeJmap::start().await;
    fake.add_email(email("e1", "mb-inbox", "2026-11-20T08:00:00Z"));
    fake
}

fn stored(fake: &FakeJmap, property: &str) -> Value {
    fake.state().emails[0][property].clone()
}

/// Deletes the Email `id` for good.
async fn delete(fake: &FakeJmap, id: &str) -> Result<Applied> {
    let remote_id = id.into();
    client(fake).apply(&Action::Delete { remote_id }).await
}

/// Puts the Email `id` in these mailboxes alone.
fn put(fake: &FakeJmap, id: &str, mailboxes: &[&str]) {
    let set = json!(
        mailboxes
            .iter()
            .map(|m| (*m, true))
            .collect::<HashMap<_, _>>()
    );
    fake.update_email(id, |email| email["mailboxIds"] = set);
}

/// How often the client called the method `name`.
fn count(fake: &FakeJmap, name: &str) -> usize {
    let calls = fake.calls();
    calls.iter().flatten().filter(|c| c[0] == name).count()
}

fn set_flags(seen: Option<bool>, starred: Option<bool>) -> Action {
    Action::SetFlags {
        remote_id: "e1".into(),
        changes: FlagChanges {
            seen,
            starred,
            answered: None,
        },
    }
}

#[tokio::test]
async fn flags_are_set_and_removed_and_the_sync_sees_them() {
    let fake = fake_with_mail().await;
    let jmap = client(&fake);
    let cursor = jmap.sync(None, 50).await.unwrap().cursor;

    let applied = jmap
        .apply(&set_flags(Some(true), Some(true)))
        .await
        .unwrap();
    assert_eq!(applied, Applied::Unchanged);
    assert_eq!(
        stored(&fake, "keywords"),
        json!({ "$seen": true, "$flagged": true })
    );
    let page = jmap.sync(Some(&cursor), 50).await.unwrap();
    let flags = page.changes.iter().find_map(|c| match c {
        Change::Flags { flags, .. } => Some(*flags),
        Change::Summary(s) => Some(s.flags),
        _ => None,
    });
    assert!(
        flags.is_some_and(|f| f.seen && f.starred),
        "{:?}",
        page.changes
    );

    // Removed with null: the strict fake refuses `false`.
    jmap.apply(&set_flags(None, Some(false))).await.unwrap();
    assert_eq!(stored(&fake, "keywords"), json!({ "$seen": true }));
}

#[tokio::test]
async fn a_move_patches_only_the_mailboxes_it_names() {
    let fake = fake_with_mail().await;
    // A label set in another client stays.
    fake.update_email("e1", |e| e["mailboxIds"]["mb-travel"] = json!(true));
    let archive = Action::Move {
        remote_id: "e1".into(),
        add: vec!["mb-archive".into()],
        remove: vec!["mb-inbox".into()],
    };
    client(&fake).apply(&archive).await.unwrap();
    assert_eq!(
        stored(&fake, "mailboxIds"),
        json!({ "mb-travel": true, "mb-archive": true })
    );
}

#[tokio::test]
async fn trash_leaves_the_email_in_the_trash_alone() {
    let fake = fake_with_mail().await;
    fake.update_email("e1", |e| e["mailboxIds"]["mb-travel"] = json!(true));
    let trash = Action::Trash {
        remote_id: "e1".into(),
    };
    client(&fake).apply(&trash).await.unwrap();
    assert_eq!(stored(&fake, "mailboxIds"), json!({ "mb-trash": true }));
    // Nothing is destroyed.
    assert_eq!(fake.state().emails.len(), 1);
}

#[tokio::test]
async fn a_change_sent_again_after_a_lost_answer_gives_the_same_email() {
    let fake = fake_with_mail().await;
    let jmap = client(&fake);
    let archive = Action::Move {
        remote_id: "e1".into(),
        add: vec!["mb-archive".into()],
        remove: vec!["mb-inbox".into()],
    };
    for action in [
        &archive,
        &archive,
        &set_flags(Some(true), None),
        &set_flags(Some(true), None),
    ] {
        assert_eq!(jmap.apply(action).await.unwrap(), Applied::Unchanged);
    }
    assert_eq!(stored(&fake, "mailboxIds"), json!({ "mb-archive": true }));
    assert_eq!(stored(&fake, "keywords"), json!({ "$seen": true }));
}

#[tokio::test]
async fn a_message_the_server_has_no_more_is_a_success() {
    let fake = fake_with_mail().await;
    fake.destroy_email("e1");
    let trash = Action::Trash {
        remote_id: "e1".into(),
    };
    assert_eq!(
        client(&fake).apply(&trash).await.unwrap(),
        Applied::Unchanged
    );
}

#[tokio::test]
async fn a_refused_change_is_rejected_and_never_retried() {
    let fake = fake_with_mail().await;
    // Out of every mailbox: the server refuses it.
    let out = Action::Move {
        remote_id: "e1".into(),
        add: vec![],
        remove: vec!["mb-inbox".into()],
    };
    let jmap = client(&fake);
    assert!(matches!(jmap.apply(&out).await, Err(Error::Rejected(_))));
    assert_eq!(fake.calls().len(), 1);
    // A bad id never reaches the server.
    let bad = Action::Trash {
        remote_id: "e1/x".into(),
    };
    assert!(matches!(jmap.apply(&bad).await, Err(Error::Invalid(_))));
    assert_eq!(stored(&fake, "mailboxIds"), json!({ "mb-inbox": true }));
}

#[tokio::test]
async fn trash_without_a_trash_folder_is_rejected() {
    let fake = fake_with_mail().await;
    fake.state().mailboxes.retain(|m| m["role"] != "trash");
    let trash = Action::Trash {
        remote_id: "e1".into(),
    };
    assert!(matches!(
        client(&fake).apply(&trash).await,
        Err(Error::Rejected(_))
    ));
}

#[tokio::test]
async fn a_permanent_delete_destroys_only_the_mail_that_is_in_the_trash_alone() {
    let fake = fake_with_mail().await;
    let trashed = json!({ "mb-trash": true });
    let both = json!({ "mb-trash": true, "mb-travel": true });
    for (id, mailboxes) in [("e2", &trashed), ("e3", &both), ("e4", &trashed)] {
        let mut state = fake.state();
        let mut email = state.emails[0].clone();
        email["id"] = json!(id);
        email["mailboxIds"] = mailboxes.clone();
        state.emails.push(email);
    }
    let jmap = client(&fake);
    for (id, applied) in [
        ("e1", Applied::Unchanged),
        ("e2", Applied::Gone),
        ("e3", Applied::Unchanged),
    ] {
        let delete = Action::Delete {
            remote_id: id.into(),
        };
        assert_eq!(jmap.apply(&delete).await.unwrap(), applied, "{id}");
    }
    let state = fake.state();
    let left: Vec<_> = state
        .emails
        .iter()
        .map(|e| (&e["id"], &e["mailboxIds"]))
        .collect();
    assert_eq!(
        left,
        [
            (&json!("e1"), &json!({ "mb-inbox": true })),
            (&json!("e3"), &json!({ "mb-travel": true })),
            (&json!("e4"), &trashed),
        ]
    );
}

#[tokio::test]
async fn a_message_that_is_also_in_another_folder_only_leaves_trash_and_spam() {
    for (before, after, applied) in [
        (&["mb-junk"][..], None, Applied::Gone),
        (&["mb-trash", "mb-junk"], None, Applied::Gone),
        (
            &["mb-junk", "mb-inbox"],
            Some(json!({ "mb-inbox": true })),
            Applied::Unchanged,
        ),
        (
            &["mb-trash", "mb-junk", "mb-travel"],
            Some(json!({ "mb-travel": true })),
            Applied::Unchanged,
        ),
    ] {
        let fake = fake_with_mail().await;
        put(&fake, "e1", before);
        assert_eq!(delete(&fake, "e1").await.unwrap(), applied, "{before:?}");
        let state = fake.state();
        let left = state.emails.first().map(|e| e["mailboxIds"].clone());
        assert_eq!(left, after, "{before:?}");
    }
}

#[tokio::test]
async fn a_message_that_leaves_the_trash_right_before_its_delete_stays() {
    let fake = fake_with_mail().await;
    put(&fake, "e1", &["mb-trash"]);
    // Another app takes it back between the look and the delete.
    fake.state().after_email_get = Some(|state| {
        state.after_email_get = None;
        state.update_email("e1", |e| e["mailboxIds"] = json!({ "mb-inbox": true }));
    });
    assert_eq!(delete(&fake, "e1").await.unwrap(), Applied::Unchanged);
    assert_eq!(stored(&fake, "mailboxIds"), json!({ "mb-inbox": true }));
    // The server refused the first delete, and the second look ends it.
    assert_eq!(count(&fake, "Email/get"), 2);
    assert_eq!(count(&fake, "Email/set"), 1);

    // The same when it only goes in one folder more.
    put(&fake, "e1", &["mb-trash"]);
    fake.state().after_email_get = Some(|state| {
        state.after_email_get = None;
        state.update_email("e1", |e| e["mailboxIds"]["mb-travel"] = json!(true));
    });
    assert_eq!(delete(&fake, "e1").await.unwrap(), Applied::Unchanged);
    assert_eq!(stored(&fake, "mailboxIds"), json!({ "mb-travel": true }));
}

#[tokio::test]
async fn new_mail_during_a_delete_needs_only_a_new_look() {
    let fake = fake_with_mail().await;
    put(&fake, "e1", &["mb-trash"]);
    fake.state().after_email_get = Some(|state| {
        state.after_email_get = None;
        state.add_email(email("e2", "mb-trash", "2026-11-20T09:00:00Z"));
    });
    assert_eq!(delete(&fake, "e1").await.unwrap(), Applied::Gone);
    assert_eq!(stored(&fake, "id"), "e2");

    // An account whose mail changes all the time: the delete is tried again later.
    fake.state().after_email_get = Some(|state| state.email_state += 1);
    let busy = delete(&fake, "e2").await;
    assert!(matches!(busy, Err(Error::Server { .. })), "{busy:?}");
    assert_eq!(stored(&fake, "mailboxIds"), json!({ "mb-trash": true }));
}

#[tokio::test]
async fn a_delete_sent_again_after_a_lost_answer_is_done() {
    let fake = fake_with_mail().await;
    put(&fake, "e1", &["mb-trash"]);
    assert_eq!(delete(&fake, "e1").await.unwrap(), Applied::Gone);
    assert_eq!(delete(&fake, "e1").await.unwrap(), Applied::Gone);
    assert_eq!(count(&fake, "Email/set"), 1);
}

#[tokio::test]
async fn a_refused_delete_keeps_the_message() {
    let fake = fake_with_mail().await;
    for mailboxes in [&["mb-trash"][..], &["mb-trash", "mb-travel"]] {
        put(&fake, "e1", mailboxes);
        let before = stored(&fake, "mailboxIds");
        fake.state().refuse_set = Some("forbidden".into());
        let refused = delete(&fake, "e1").await;
        assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
        fake.state().refuse_set = Some("rateLimit".into());
        let later = delete(&fake, "e1").await;
        assert!(matches!(later, Err(Error::Server { .. })), "{later:?}");
        assert_eq!(stored(&fake, "mailboxIds"), before);
    }
    // A bad id never reaches the server.
    let calls = fake.calls().len();
    let bad = delete(&fake, "e1/x").await;
    assert!(matches!(bad, Err(Error::Invalid(_))), "{bad:?}");
    assert_eq!(fake.calls().len(), calls);
}

#[tokio::test]
async fn a_trash_folder_without_a_role_is_the_trash_too() {
    let fake = fake_with_mail().await;
    fake.state().mailboxes.retain(|m| m["role"] != "trash");
    fake.state()
        .mailboxes
        .push(mailbox("mb-bin", "Trash", None));
    put(&fake, "e1", &["mb-bin"]);
    assert_eq!(delete(&fake, "e1").await.unwrap(), Applied::Gone);
}

#[tokio::test]
async fn without_a_look_that_shows_the_trash_nothing_is_deleted() {
    let fake = fake_with_mail().await;
    assert_eq!(delete(&fake, "e1").await.unwrap(), Applied::Unchanged);
    // An answer without the folders of the message, and one with no folder.
    for mailboxes in [Value::Null, json!({})] {
        fake.update_email("e1", |email| email["mailboxIds"] = mailboxes.clone());
        let unclear = delete(&fake, "e1").await;
        assert!(matches!(unclear, Err(Error::Server { .. })), "{unclear:?}");
    }
    assert_eq!(count(&fake, "Email/set"), 0);
}
