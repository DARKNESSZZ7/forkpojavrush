//! The new name of a label on the fake Gmail API: each label inside gets its new path too, and a
//! stop in the middle never leaves two labels.

use std::time::Duration;

use hyperbox_conformance::gmail::label_tree::*;
use hyperbox_conformance::gmail::{FakeMailbox, Trouble};
use hyperbox_core::contract::source::{MailSource, RemoteFolder};
use hyperbox_core::contract::{Error, Result};

/// The answer, after a check that the next list has the same row.
async fn rename(fake: &FakeMailbox, name: &str) -> Result<RemoteFolder> {
    let source = fake.source();
    let done = source.rename_folder("Work", name).await?;
    let listed = source.folders().await.unwrap();
    assert!(listed.contains(&done), "{done:?}");
    Ok(done)
}

#[tokio::test]
async fn each_label_inside_gets_its_new_path() {
    let fake = fake(12);
    let done = rename(&fake, "Entwürfe & 日本").await.unwrap();
    assert_eq!((&*done.remote_id, done.parent), ("Work", None));
    check(&fake, "Entwürfe & 日本");
    // One for each label and nothing twice; a look before, one after the labels inside, one at
    // the end, and the one of the check.
    assert_eq!(patches(&fake), 13);
    assert_eq!(fake.mailbox().count("GET labels"), 4);
}

#[tokio::test]
async fn only_other_capitals_are_a_new_name() {
    let fake = fake(3);
    assert_eq!(rename(&fake, "WORK").await.unwrap().name, "WORK");
    check(&fake, "WORK");
    fake.mailbox().count_from_now();
    rename(&fake, "WORK").await.unwrap();
    assert_eq!(patches(&fake), 0);
}

#[tokio::test]
async fn a_label_inside_another_one_keeps_its_place() {
    let fake = fake(3);
    let source = fake.source();
    let done = source.rename_folder("Work.01", "Übung").await.unwrap();
    assert_eq!(done.parent.as_deref(), Some("Work"));
    let names = names(&fake);
    assert_eq!(names["Work.01"], "Work/Übung");
    assert_eq!(names["Work.01.03"], "Work/Übung/03");
    assert_eq!(names["Work.02"], "Work/02");
}

#[tokio::test]
async fn a_label_without_the_one_above_it_keeps_the_path_in_its_name() {
    let fake = FakeMailbox::start();
    add(&fake, "Old/2026");
    let source = fake.source();
    let other = source.rename_folder("Old.2026", "New/2026").await;
    assert!(matches!(&other, Err(Error::Rejected(e)) if e.contains("“/”")));
    let done = source.rename_folder("Old.2026", "Old/2027").await.unwrap();
    assert_eq!(done.name, "Old/2027");
}

#[tokio::test]
async fn a_refusal_comes_before_the_first_change() {
    let fake = fake(3);
    add(&fake, "Plans/02");
    // "Plans" is free, but "Plans/02" is not.
    for name in ["Clients", "cLIENTS", "Plans"] {
        let refused = rename(&fake, name).await;
        assert!(
            matches!(&refused, Err(Error::Rejected(e)) if e.contains("exists")),
            "{name}: {refused:?}"
        );
    }
    let sign = rename(&fake, "Home/Work").await;
    assert!(matches!(&sign, Err(Error::Rejected(e)) if e.contains("“/”")));
    // 222 fit for the label itself, and not for the longest path inside ("/01/03").
    let long = rename(&fake, &"ä".repeat(222)).await;
    assert!(matches!(&long, Err(Error::Rejected(e)) if e.contains("225")));
    let source = fake.source();
    let gone = source.rename_folder("Gone", "New").await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    let system = source.rename_folder("INBOX", "New").await;
    assert!(matches!(system, Err(Error::Rejected(_))), "{system:?}");
    assert_eq!(patches(&fake), 0);
    rename(&fake, &"ä".repeat(219)).await.unwrap();
}

#[tokio::test]
async fn a_refusal_in_the_middle_puts_the_first_ones_back() {
    for at in [0, 5, 12] {
        let fake = fake(12);
        let refusal = Trouble::Status(400, None, "invalidArgument");
        fake.mailbox().trouble.insert(at, refusal);
        let refused = rename(&fake, "Projects").await;
        assert!(matches!(&refused, Err(Error::Rejected(e)) if e.contains("name")));
        check(&fake, "Work");
    }
}

#[tokio::test]
async fn a_lost_answer_looks_before_the_next_step() {
    for at in [0, 5, 12] {
        let fake = fake(12);
        fake.mailbox().trouble.insert(at, Trouble::Cut);
        assert_eq!(rename(&fake, "Projects").await.unwrap().name, "Projects");
        check(&fake, "Projects");
        assert_eq!(patches(&fake), 13);
    }
}

#[tokio::test]
async fn a_stop_in_the_middle_goes_on_and_shows_the_final_names() {
    for lost in [false, true] {
        let fake = fake(12);
        let trouble = if lost {
            // The look after the lost answer gets none too.
            fake.mailbox().skip_label_lists = 1;
            fake.mailbox().cut_label_lists = 1;
            Trouble::Cut
        } else {
            Trouble::Status(503, None, "backendError")
        };
        fake.mailbox().trouble.insert(5, trouble);
        let source = fake.source();
        let begun = source.rename_folder("Work", "Projects").await.unwrap();
        // Not finished: the label itself is the last one.
        assert_eq!(begun.name, "Work");
        let first = if lost { 6 } else { 5 };
        assert_eq!(moved(&fake, "Projects"), first);
        assert_eq!(names(&fake)["Work"], "Work");

        // A sync in the meantime has all of them in one place.
        let listed = source.folders().await.unwrap();
        let root = listed.iter().find(|f| f.remote_id == "Work").unwrap();
        assert_eq!(root.name, "Projects");
        let inside = |f: &&RemoteFolder| f.remote_id.starts_with("Work.");
        assert!(listed.iter().filter(inside).all(|f| f.parent.is_some()));

        fake.mailbox().count_from_now();
        let source = fake.source();
        let done = source.rename_folder("Work", "Projects").await.unwrap();
        assert_eq!(done.name, "Projects");
        check(&fake, "Projects");
        assert_eq!(patches(&fake), 13 - first);
        assert_eq!(fake.mailbox().count("GET labels"), 3);
    }
}

#[tokio::test]
async fn without_an_answer_to_the_first_request_nothing_began() {
    let fake = fake(0);
    let offline = Trouble::Status(503, None, "backendError");
    fake.mailbox().trouble.insert(0, offline);
    let refused = rename(&fake, "Projects").await;
    assert!(matches!(refused, Err(Error::Server { .. })), "{refused:?}");
    check(&fake, "Work");
}

#[tokio::test]
async fn a_kill_in_the_middle_goes_on_with_a_new_start() {
    let fake = fake(12);
    fake.mailbox().delay = Duration::from_millis(20);
    let source = fake.source();
    let killed = tokio::spawn(async move { source.rename_folder("Work", "Projects").await });
    while patches(&fake) < 5 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    killed.abort();
    assert!(killed.await.unwrap_err().is_cancelled());
    fake.mailbox().delay = Duration::ZERO;
    let done = moved(&fake, "Projects");
    assert!((4..12).contains(&done), "{done}");
    assert_eq!(names(&fake)["Work"], "Work");
    rename(&fake, "Projects").await.unwrap();
    check(&fake, "Projects");
}

#[tokio::test]
async fn a_label_that_another_device_makes_inside_gets_the_new_path_too() {
    let fake = fake(12);
    fake.mailbox().delay = Duration::from_millis(10);
    let source = fake.source();
    let other = async {
        while patches(&fake) < 5 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        add(&fake, "Work/late");
        fake.mailbox().labels.remove("Work.11");
    };
    let (done, ()) = tokio::join!(source.rename_folder("Work", "Projects"), other);
    assert_eq!(done.unwrap().name, "Projects");
    check(&fake, "Projects");
    assert_eq!(names(&fake)["Work.late"], "Projects/late");
}

#[tokio::test]
async fn a_list_at_the_same_time_never_has_a_half_state() {
    let fake = fake(12);
    fake.mailbox().delay = Duration::from_millis(2);
    let source = fake.source();
    let work = source.rename_folder("Work", "Projects");
    tokio::pin!(work);
    let mut lists = 0;
    loop {
        let listed = tokio::select! {
            done = &mut work => {
                assert_eq!(done.unwrap().name, "Projects");
                break;
            }
            listed = source.folders() => listed.unwrap(),
        };
        lists += 1;
        let top = |f: &&RemoteFolder| f.parent.is_none() && f.remote_id.starts_with("Work.");
        assert_eq!(listed.iter().filter(top).count(), 0);
    }
    assert!(lists > 3, "{lists}");
}

#[tokio::test]
async fn a_rename_back_and_one_on_another_device_show() {
    let fake = fake(3);
    let source = fake.source();
    let root = async || {
        let listed = source.folders().await.unwrap();
        let root = listed.into_iter().find(|f| f.remote_id == "Work");
        root.unwrap().name
    };
    source.rename_folder("Work", "Projects").await.unwrap();
    source.rename_folder("Work", "Work").await.unwrap();
    assert_eq!(root().await, "Work");
    source.rename_folder("Work", "Projects").await.unwrap();
    assert_eq!(root().await, "Projects");
    fake.source().rename_folder("Work", "Work").await.unwrap();
    assert_eq!(root().await, "Work");
}
