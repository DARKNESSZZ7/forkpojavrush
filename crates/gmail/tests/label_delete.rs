//! The delete of a label on the fake Gmail API: the labels inside go first, and every email stays.

use std::collections::BTreeSet;

use hyperbox_conformance::gmail::{FakeMailbox, Trouble};
use hyperbox_core::contract::source::MailSource;
use hyperbox_core::contract::{Error, Result};

/// The id of a label in these tests is its path, with points.
fn add(fake: &FakeMailbox, path: &str) {
    let (id, mut mailbox) = (path.replace('/', "."), fake.mailbox());
    let name = [("name".to_owned(), path.into())];
    mailbox
        .label_settings
        .insert(id.clone(), name.into_iter().collect());
    mailbox.labels.insert(id);
}

/// "Work" with three labels inside, and labels that look almost the same. One email in each.
fn fake() -> FakeMailbox {
    let fake = FakeMailbox::start();
    for path in ["Work", "Work/2026", "Work/2026/June", "Work/2027"] {
        add(&fake, path);
    }
    for path in ["Workshop", "Workshop/2026", "Clients"] {
        add(&fake, path);
    }
    let mut mailbox = fake.mailbox();
    for id in mailbox.labels.clone() {
        mailbox.add(&format!("m-{id}"), &[&id, "Clients", "INBOX"]);
    }
    mailbox.count_from_now();
    drop(mailbox);
    fake
}

async fn delete(fake: &FakeMailbox) -> Result<()> {
    let done = fake.source().trash_folder("Work").await?;
    assert_eq!(done, None);
    Ok(())
}

/// The labels of "Work" that the server still has.
fn left(fake: &FakeMailbox) -> Vec<String> {
    let labels = fake.mailbox().labels.clone();
    let of_work = |l: &String| l == "Work" || l.starts_with("Work.");
    labels.into_iter().filter(of_work).collect()
}

fn deletes(fake: &FakeMailbox) -> Vec<String> {
    let requests = fake.mailbox().requests.clone();
    let id = |r: &String| r.strip_prefix("DELETE labels/").map(str::to_owned);
    requests.iter().filter_map(id).collect()
}

#[tokio::test]
async fn the_labels_inside_go_first_and_the_emails_stay() {
    let fake = fake();
    delete(&fake).await.unwrap();
    let asked = deletes(&fake);
    assert_eq!(asked.len(), 4);
    assert_eq!(asked[0], "Work.2026.June");
    assert_eq!(asked[3], "Work");
    assert_eq!(left(&fake), Vec::<String>::new());
    let mailbox = fake.mailbox();
    assert_eq!(mailbox.labels.len(), 3);
    assert_eq!(mailbox.messages.len(), 7);
    let others: BTreeSet<String> = ["Clients", "INBOX"].map(String::from).into();
    assert_eq!(mailbox.messages["m-Work.2026.June"], others);
    assert!(mailbox.has("m-Workshop.2026", "Workshop.2026"));
}

#[tokio::test]
async fn a_label_that_is_gone_or_stays_needs_no_request() {
    let fake = fake();
    let source = fake.source();
    let gone = source.trash_folder("Gone").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    for id in ["INBOX", "CATEGORY_SOCIAL"] {
        let system = source.trash_folder(id).await;
        assert!(system.is_err(), "{id}: {system:?}");
    }
    assert!(deletes(&fake).is_empty());
}

#[tokio::test]
async fn a_refusal_in_the_middle_keeps_the_labels_around() {
    for (at, want) in [(0, 4), (2, 2), (3, 1)] {
        let fake = fake();
        let refusal = Trouble::Status(400, None, "invalidArgument");
        fake.mailbox().trouble.insert(at, refusal);
        let refused = delete(&fake).await;
        assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
        let left = left(&fake);
        assert_eq!(left.len(), want, "{left:?}");
        assert!(left.contains(&"Work".to_owned()));
    }
}

#[tokio::test]
async fn a_lost_answer_looks_before_the_next_step() {
    for at in 0..4 {
        let fake = fake();
        fake.mailbox().trouble.insert(at, Trouble::Cut);
        delete(&fake).await.unwrap();
        assert!(left(&fake).is_empty());
        assert_eq!(deletes(&fake).len(), 4);
    }
}

#[tokio::test]
async fn a_second_call_goes_on_where_the_first_one_stopped() {
    let fake = fake();
    let trouble = Trouble::Status(503, None, "backendError");
    fake.mailbox().trouble.insert(2, trouble);
    let stopped = delete(&fake).await;
    assert!(matches!(stopped, Err(Error::Server { .. })), "{stopped:?}");
    assert_eq!(left(&fake).len(), 2);
    fake.mailbox().count_from_now();
    fake.mailbox().trouble.clear();
    delete(&fake).await.unwrap();
    assert_eq!(deletes(&fake).len(), 2);
    assert!(left(&fake).is_empty());
}

#[tokio::test]
async fn a_label_that_another_program_deletes_meanwhile_is_done() {
    let fake = fake();
    fake.mailbox().before = Some((
        "DELETE labels/Work.2026".into(),
        Box::new(|mailbox| {
            mailbox.labels.remove("Work.2026");
        }),
    ));
    delete(&fake).await.unwrap();
    assert!(left(&fake).is_empty());
}
