//! The new place of a label on the fake Gmail API. The request is the one of a rename, so the
//! tests here are for what only a move has.

use std::time::{Duration, Instant};

use hyperbox_conformance::gmail::label_tree::*;
use hyperbox_conformance::gmail::{FakeMailbox, Trouble};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::EXISTS;

const CLIENTS: Option<&str> = Some("Clients");

/// The answer, after a check that the next list has the same row.
async fn move_work(fake: &FakeMailbox, parent: Option<&str>) -> Result<RemoteFolder> {
    let source = fake.source();
    let done = source.move_folder("Work", parent).await?;
    let listed = source.folders().await.unwrap();
    assert!(listed.contains(&done), "{done:?}");
    Ok(done)
}

fn rejected(answer: Result<RemoteFolder>) -> String {
    match answer {
        Err(Error::Rejected(message)) => message,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn each_label_inside_goes_along_into_a_label_and_out_of_it() {
    let fake = fake(12);
    let done = move_work(&fake, CLIENTS).await.unwrap();
    assert_eq!(done.parent.as_deref(), CLIENTS);
    assert_eq!(done.name, "Work");
    check(&fake, "Clients/Work");
    assert_eq!(patches(&fake), 13);
    assert_eq!(fake.mailbox().count("GET labels"), 4);

    let again = move_work(&fake, CLIENTS).await.unwrap();
    assert_eq!(again, done);
    assert_eq!(patches(&fake), 13);

    assert_eq!(move_work(&fake, None).await.unwrap().parent, None);
    check(&fake, "Work");
}

#[tokio::test]
async fn a_label_without_the_one_above_it_takes_its_complete_name_along() {
    let fake = FakeMailbox::start();
    for path in ["Old/2026", "Old/2026/May", "Clients"] {
        add(&fake, path);
    }
    let source = fake.source();
    let done = source.move_folder("Old.2026", CLIENTS).await.unwrap();
    assert_eq!(done.parent.as_deref(), CLIENTS);
    assert_eq!(done.name, "Old/2026");
    assert_eq!(names(&fake)["Old.2026"], "Clients/Old/2026");
    assert_eq!(names(&fake)["Old.2026.May"], "Clients/Old/2026/May");
    source.move_folder("Old.2026", None).await.unwrap();
    assert_eq!(names(&fake)["Old.2026.May"], "Old/2026/May");
}

#[tokio::test]
async fn a_refusal_comes_before_the_first_change() {
    let fake = fake(3);
    let source = fake.source();
    let long = "ä".repeat(216);
    add(&fake, &long);
    // "Work" itself fits with its 221 characters, and "Work/01/03" does not.
    let refused = source.move_folder("Work", Some(&long)).await;
    assert!(rejected(refused).contains("225"));
    let inside = source.move_folder("Work", Some("Work.01")).await;
    assert!(rejected(inside).contains("inside"));
    add(&fake, "Clients/work");
    assert_eq!(rejected(source.move_folder("Work", CLIENTS).await), EXISTS);
    let gone = source.move_folder("Gone", None).await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    assert_eq!(patches(&fake), 0);
}

#[tokio::test]
async fn a_refusal_in_the_middle_puts_the_first_ones_back() {
    for at in [0, 5, 12] {
        let fake = fake(12);
        let refusal = Trouble::Status(400, None, "invalidArgument");
        fake.mailbox().trouble.insert(at, refusal);
        assert!(rejected(move_work(&fake, CLIENTS).await).contains("place"));
        check(&fake, "Work");
    }
}

#[tokio::test]
async fn a_refusal_after_a_stop_puts_the_ones_before_the_stop_back_too() {
    for gone in [false, true] {
        let fake = fake(12);
        let offline = Trouble::Status(503, None, "backendError");
        fake.mailbox().trouble.insert(5, offline);
        let source = fake.source();
        let begun = source.move_folder("Work", CLIENTS).await.unwrap();
        assert_eq!(begun.parent, None);
        if gone {
            fake.mailbox().labels.remove("Clients");
        } else {
            let refusal = Trouble::Status(400, None, "invalidArgument");
            fake.mailbox().trouble.insert(8, refusal);
        }
        rejected(source.move_folder("Work", CLIENTS).await);
        check(&fake, "Work");
        let listed = source.folders().await.unwrap();
        let work = listed.iter().find(|f| f.remote_id == "Work").unwrap();
        assert_eq!(work.parent, None);
    }
}

#[tokio::test]
async fn a_stop_in_the_middle_goes_on_in_a_new_start() {
    for first in [5, 12] {
        let fake = fake(12);
        let offline = Trouble::Status(503, None, "backendError");
        fake.mailbox().trouble.insert(first, offline);
        let source = fake.source();
        let begun = source.move_folder("Work", CLIENTS).await.unwrap();
        assert_eq!(begun.parent, None);
        assert_eq!(moved(&fake, "Clients/Work"), first);
        assert_eq!(names(&fake)["Work"], "Work");
        // A sync in the meantime has all of them in the new place.
        let listed = source.folders().await.unwrap();
        let work = listed.iter().find(|f| f.remote_id == "Work").unwrap();
        assert_eq!(work.parent.as_deref(), CLIENTS);

        // The new start has no record of the first labels, and a stop there is no new beginning.
        let offline = Trouble::Status(503, None, "backendError");
        fake.mailbox().trouble.insert(first + 1, offline);
        let source = fake.source();
        let begun = source.move_folder("Work", CLIENTS).await.unwrap();
        assert_eq!(begun.parent, None);
        assert_eq!(move_work(&fake, CLIENTS).await.unwrap().name, "Work");
        check(&fake, "Clients/Work");
        // Both stops cost one request more, and nothing goes twice.
        assert_eq!(patches(&fake), 15);
    }
}

#[tokio::test]
async fn without_an_answer_to_the_last_request_the_move_is_not_refused() {
    let fake = fake(0);
    fake.mailbox().skip_label_lists = 1;
    fake.mailbox().cut_label_lists = 1;
    fake.mailbox().trouble.insert(0, Trouble::Cut);
    let source = fake.source();
    let begun = source.move_folder("Work", CLIENTS).await.unwrap();
    assert_eq!(begun.parent, None);
    let done = source.move_folder("Work", CLIENTS).await.unwrap();
    assert_eq!(done.parent.as_deref(), CLIENTS);
    assert_eq!(patches(&fake), 1);
}

#[tokio::test]
async fn without_an_answer_to_the_first_request_nothing_began() {
    let fake = fake(3);
    let offline = Trouble::Status(503, None, "backendError");
    fake.mailbox().trouble.insert(0, offline);
    let refused = move_work(&fake, CLIENTS).await;
    assert!(matches!(refused, Err(Error::Server { .. })), "{refused:?}");
    check(&fake, "Work");
}

#[tokio::test]
async fn many_labels_need_one_change_each_and_four_lists() {
    let fake = fake(300);
    let began = Instant::now();
    move_work(&fake, CLIENTS).await.unwrap();
    check(&fake, "Clients/Work");
    assert_eq!(patches(&fake), 301);
    assert_eq!(fake.mailbox().count("GET labels"), 4);
    eprintln!("300 labels inside: {:?}", began.elapsed());
}

#[tokio::test]
async fn a_rename_and_a_delete_wait_for_the_move() {
    let fake = fake(12);
    fake.mailbox().delay = Duration::from_millis(5);
    let source = fake.source();
    let (moved, renamed) = tokio::join!(
        source.move_folder("Work", CLIENTS),
        source.rename_folder("Work", "Projects"),
    );
    moved.unwrap();
    assert_eq!(renamed.unwrap().parent.as_deref(), CLIENTS);
    check(&fake, "Clients/Projects");
    let (moved, deleted) = tokio::join!(
        source.move_folder("Work", None),
        source.trash_folder("Clients"),
    );
    moved.unwrap();
    deleted.unwrap();
    check(&fake, "Projects");
}
