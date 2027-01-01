//! A new Folder on the fake Gmail API: a label with the complete path in its name.

use hyperbox_conformance::gmail::{FakeMailbox, Trouble};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};

fn fake() -> FakeMailbox {
    let fake = FakeMailbox::start();
    let labels = ["Work", "Work/2026"].map(String::from);
    fake.mailbox().labels.extend(labels);
    fake
}

/// The answer, after a check that the next list has one such row, and the same one.
async fn create(fake: &FakeMailbox, parent: Option<&str>, name: &str) -> Result<RemoteFolder> {
    let source = fake.source();
    let made = source.create_folder(parent, name).await?;
    let listed = source.folders().await.unwrap();
    let same: Vec<_> = listed.iter().filter(|f| f.name == name).collect();
    assert_eq!(same, [&made]);
    Ok(made)
}

/// The labels that a request made.
fn made(fake: &FakeMailbox) -> Vec<String> {
    let mailbox = fake.mailbox();
    let names = mailbox.label_settings.values().map(|label| &label["name"]);
    names.map(|n| n.as_str().unwrap().to_owned()).collect()
}

#[tokio::test]
async fn a_label_has_the_path_of_all_folders_around_it() {
    let fake = fake();
    let inside = create(&fake, Some("Work/2026"), "Entwürfe & 日本");
    assert_eq!(inside.await.unwrap().parent.as_deref(), Some("Work/2026"));
    assert_eq!(made(&fake), ["Work/2026/Entwürfe & 日本"]);

    let fake = self::fake();
    let long = "ä".repeat(200);
    assert_eq!(create(&fake, None, &long).await.unwrap().parent, None);
    assert_eq!(made(&fake), [long]);
}

#[tokio::test]
async fn a_refusal_gives_the_reason_and_no_label() {
    let fake = fake();
    let exists = create(&fake, Some("Work"), "2026").await;
    assert!(matches!(&exists, Err(Error::Rejected(e)) if e.contains("exists")));
    let sign = create(&fake, None, "Clients/Acme").await;
    assert!(matches!(&sign, Err(Error::Rejected(e)) if e.contains("“/”")));
    let closed = create(&fake, Some("INBOX"), "Acme").await;
    assert!(closed.is_err(), "{closed:?}");

    fake.mailbox().count_from_now();
    let refusal = Trouble::Status(400, None, "invalidArgument");
    fake.mailbox().trouble.insert(0, refusal);
    let refused = create(&fake, None, "Inbox").await;
    assert!(matches!(&refused, Err(Error::Rejected(e)) if e.contains("name")));
    assert!(made(&fake).is_empty());
}

#[tokio::test]
async fn a_lost_answer_never_makes_two_labels() {
    let fake = fake();
    fake.mailbox().count_from_now();
    fake.mailbox().trouble.insert(0, Trouble::Cut);
    create(&fake, Some("Work"), "Acme").await.unwrap();
    assert_eq!(made(&fake), ["Work/Acme"]);
}

#[tokio::test]
async fn a_sync_at_the_same_time_sees_one_label() {
    let fake = fake();
    let source = fake.source();
    let (first, listed, second) = tokio::join!(
        source.create_folder(None, "Acme"),
        source.folders(),
        source.create_folder(None, "Acme")
    );
    assert!(first.is_ok() && listed.is_ok());
    assert!(second.is_ok() || matches!(second, Err(Error::Rejected(_))));
    assert_eq!(made(&fake), ["Acme"]);
}
