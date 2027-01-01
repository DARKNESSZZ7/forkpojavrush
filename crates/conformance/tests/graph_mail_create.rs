//! A new Folder of `GraphMail` on the fake Graph mail service.

use hyperbox_conformance::gmail::FakeToken;
use hyperbox_conformance::graph_mail::{FakeGraphMail, TOKEN, personal_folders};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_graph::{GraphMail, MailboxLimit};

async fn mailbox() -> (FakeGraphMail, GraphMail) {
    let fake = FakeGraphMail::start().await;
    fake.state().folders = personal_folders();
    let token = FakeToken::new(TOKEN);
    let mail = GraphMail::routed(token, &fake.uri(), &MailboxLimit::new()).unwrap();
    (fake, mail)
}

/// The answer, after a check that the next list of this and of a new session have the same row.
async fn create(
    (fake, mail): &(FakeGraphMail, GraphMail),
    parent: Option<&str>,
    name: &str,
) -> Result<RemoteFolder> {
    let made = mail.create_folder(parent, name).await?;
    let token = FakeToken::new(TOKEN);
    let other = GraphMail::routed(token, &fake.uri(), &MailboxLimit::new()).unwrap();
    for session in [mail, &other] {
        let listed = session.folders().await.unwrap();
        let same: Vec<_> = listed.iter().filter(|f| f.name == name).collect();
        assert_eq!(same, [&made]);
    }
    Ok(made)
}

#[tokio::test]
async fn a_folder_is_at_the_top_or_inside_another_one() {
    let world = mailbox().await;
    let long = "ä".repeat(200);
    for name in ["Acme", "Entwürfe & 日本", "Clients/Acme", &long] {
        assert_eq!(create(&world, None, name).await.unwrap().parent, None);
    }
    let inside = create(&world, Some("f-work"), "Beta").await.unwrap();
    assert_eq!(inside.parent.as_deref(), Some("f-work"));
}

#[tokio::test]
async fn a_refusal_gives_the_reason_and_no_folder() {
    let world = mailbox().await;
    let before = world.0.state().folders.len();
    let exists = create(&world, None, "Work").await;
    assert!(matches!(&exists, Err(Error::Rejected(e)) if e.contains("exists")));
    // Graph compares without the case, and its refusal has only a code.
    let case = create(&world, None, "WORK").await;
    assert!(matches!(&case, Err(Error::Rejected(e)) if e.contains("name")));
    let gone = create(&world, Some("gone"), "Acme").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert_eq!(world.0.state().folders.len(), before);
}

#[tokio::test]
async fn a_lost_answer_never_makes_two_folders() {
    for known in [false, true] {
        let world = mailbox().await;
        if known {
            world.1.folders().await.unwrap();
        }
        let before = world.0.state().folders.len();
        world.0.state().lost_writes = 1;
        create(&world, Some("f-work"), "Acme").await.unwrap();
        assert_eq!(world.0.state().folders.len(), before + 1);
    }
}

#[tokio::test]
async fn a_sync_at_the_same_time_sees_one_folder() {
    let world = mailbox().await;
    let before = world.0.state().folders.len();
    let (first, listed, second) = tokio::join!(
        world.1.create_folder(None, "Acme"),
        world.1.folders(),
        world.1.create_folder(None, "Acme")
    );
    assert!(first.is_ok() && listed.is_ok());
    assert!(second.is_ok() || matches!(second, Err(Error::Rejected(_))));
    assert_eq!(world.0.state().folders.len(), before + 1);
}
