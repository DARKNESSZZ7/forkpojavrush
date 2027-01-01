//! The new place of a Folder of `GraphMail` on the fake Graph mail service.

use hyperbox_conformance::gmail::FakeToken;
use hyperbox_conformance::graph_mail::{FakeFolder, FakeGraphMail, TOKEN, personal_folders};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_graph::{GraphMail, MailboxLimit};

async fn mailbox() -> (FakeGraphMail, GraphMail) {
    let fake = FakeGraphMail::start().await;
    let mut folders = personal_folders();
    folders.push(FakeFolder::new("f-clients", "Clients", None));
    folders.push(FakeFolder::new("f-plans", "Plans", Some("f-work")));
    folders.push(FakeFolder::new("f-other", "WORK", Some("f-clients")));
    fake.state().folders = folders;
    let token = FakeToken::new(TOKEN);
    let mail = GraphMail::routed(token, &fake.uri(), &MailboxLimit::new()).unwrap();
    (fake, mail)
}

/// The parent of a folder on the server.
fn place(fake: &FakeGraphMail, id: &str) -> Option<String> {
    let state = fake.state();
    let folder = state.folders.iter().find(|f| f.id == id);
    folder.unwrap().parent.clone()
}

fn requests(fake: &FakeGraphMail) -> usize {
    let state = fake.state();
    let moves = |s: &&hyperbox_conformance::graph_mail::Seen| s.path.ends_with("/move");
    state.seen.iter().filter(moves).count()
}

/// The answer, after a check that the next list of this and of a new session have the same row.
async fn put(
    (fake, mail): &(FakeGraphMail, GraphMail),
    id: &str,
    parent: Option<&str>,
) -> Result<RemoteFolder> {
    let done = mail.move_folder(id, parent).await?;
    assert_eq!(done.parent.as_deref(), parent);
    let token = FakeToken::new(TOKEN);
    let other = GraphMail::routed(token, &fake.uri(), &MailboxLimit::new()).unwrap();
    for session in [mail, &other] {
        let listed = session.folders().await.unwrap();
        let row = listed.iter().find(|f| f.remote_id == done.remote_id);
        assert_eq!(row, Some(&done));
    }
    Ok(done)
}

#[tokio::test]
async fn a_folder_goes_to_its_place_and_keeps_its_id() {
    let world = mailbox().await;
    let folders = world.1.folders().await.unwrap();
    let inbox = folders.iter().find(|f| f.role.is_some()).unwrap();
    for parent in [
        Some("f-clients"),
        None,
        Some(&*inbox.remote_id),
        Some("f-work"),
    ] {
        let done = put(&world, "f-plans", parent).await.unwrap();
        assert_eq!(done.remote_id, "f-plans");
        assert_eq!(place(&world.0, "f-plans").as_deref(), parent);
    }
    assert_eq!(requests(&world.0), 4);
    // It is there already.
    put(&world, "f-plans", Some("f-work")).await.unwrap();
    assert_eq!(requests(&world.0), 4);
}

#[tokio::test]
async fn a_refusal_gives_the_reason_and_keeps_the_place() {
    let world = mailbox().await;
    let folders = world.1.folders().await.unwrap();
    let inbox = folders.iter().find(|f| f.role.is_some()).unwrap();
    let exists = put(&world, "f-work", Some("f-clients")).await;
    assert!(
        matches!(&exists, Err(Error::Rejected(e)) if e.contains("exists")),
        "{exists:?}"
    );
    for (id, parent) in [
        ("f-work", "f-plans"),
        ("f-work", "gone"),
        (&*inbox.remote_id, "f-work"),
    ] {
        let refused = put(&world, id, Some(parent)).await;
        assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    }
    let gone = put(&world, "gone", None).await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert_eq!(requests(&world.0), 0);

    world.0.state().move_answers.push_back(403);
    let refused = put(&world, "f-plans", None).await;
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    assert_eq!(place(&world.0, "f-plans").as_deref(), Some("f-work"));
}

#[tokio::test]
async fn a_lost_answer_looks_at_the_folder() {
    for new_id in [false, true] {
        let world = mailbox().await;
        world.0.state().lost_writes = 1;
        world.0.state().new_ids_for_moves = new_id;
        let done = put(&world, "f-plans", Some("f-clients")).await.unwrap();
        assert_eq!(done.remote_id != "f-plans", new_id);
        assert_eq!(requests(&world.0), 1);
    }
}

#[tokio::test]
async fn a_new_id_comes_from_the_answer() {
    let world = mailbox().await;
    world.0.state().new_ids_for_moves = true;
    let done = put(&world, "f-work", None).await.unwrap();
    assert_eq!(done.remote_id, "f-work");
    let done = put(&world, "f-plans", None).await.unwrap();
    assert_eq!(done.remote_id, "f-plans-moved");
}
