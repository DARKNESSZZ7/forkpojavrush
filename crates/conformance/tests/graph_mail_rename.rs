//! The new name of a Folder of `GraphMail` on the fake Graph mail service.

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

fn name(fake: &FakeGraphMail, id: &str) -> String {
    let state = fake.state();
    let folder = state.folders.iter().find(|f| f.id == id);
    folder.unwrap().name.clone()
}

/// The answer, after a check that the next list of this and of a new session have the same row.
async fn rename(
    (fake, mail): &(FakeGraphMail, GraphMail),
    id: &str,
    name: &str,
) -> Result<RemoteFolder> {
    let done = mail.rename_folder(id, name).await?;
    let token = FakeToken::new(TOKEN);
    let other = GraphMail::routed(token, &fake.uri(), &MailboxLimit::new()).unwrap();
    for session in [mail, &other] {
        let listed = session.folders().await.unwrap();
        let row = listed.iter().find(|f| f.remote_id == id);
        assert_eq!(row, Some(&done));
    }
    Ok(done)
}

#[tokio::test]
async fn a_folder_gets_its_name_and_keeps_its_id() {
    let world = mailbox().await;
    let made = world.1.create_folder(Some("f-work"), "Beta").await.unwrap();
    let long = "ä".repeat(200);
    for name in [
        "Projects",
        "PROJECTS",
        "Entwürfe & 日本",
        "Clients/Acme",
        &long,
    ] {
        let done = rename(&world, "f-work", name).await.unwrap();
        assert_eq!((&*done.remote_id, &*done.name), ("f-work", name));
    }
    let inside = rename(&world, &made.remote_id, "Gamma").await.unwrap();
    assert_eq!(inside.parent.as_deref(), Some("f-work"));
}

#[tokio::test]
async fn a_refusal_gives_the_reason_and_keeps_the_name() {
    let world = mailbox().await;
    world.1.create_folder(None, "Clients").await.unwrap();
    for name in ["Clients", "cLIENTS", "Inbox"] {
        let exists = rename(&world, "f-work", name).await;
        assert!(
            matches!(&exists, Err(Error::Rejected(e)) if e.contains("exists")),
            "{name}: {exists:?}"
        );
    }
    let gone = rename(&world, "gone", "New").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    let folders = world.1.folders().await.unwrap();
    let inbox = folders.iter().find(|f| f.role.is_some()).unwrap();
    let fixed = rename(&world, &inbox.remote_id, "New").await;
    assert!(matches!(fixed, Err(Error::Rejected(_))), "{fixed:?}");
    assert_eq!(name(&world.0, "f-work"), "Work");
}

#[tokio::test]
async fn a_lost_answer_looks_at_the_folder() {
    for known in [false, true] {
        let world = mailbox().await;
        if known {
            world.1.folders().await.unwrap();
        }
        world.0.state().lost_writes = 1;
        rename(&world, "f-work", "Projects").await.unwrap();
        assert_eq!(name(&world.0, "f-work"), "Projects");
    }
}

#[tokio::test]
async fn a_sync_at_the_same_time_is_no_problem() {
    let world = mailbox().await;
    let (done, listed) = tokio::join!(
        world.1.rename_folder("f-work", "Projects"),
        world.1.folders()
    );
    assert!(listed.is_ok());
    assert_eq!(done.unwrap().name, "Projects");
    rename(&world, "f-work", "Later").await.unwrap();
}
