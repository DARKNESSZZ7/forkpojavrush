//! Labels at Proton Mail Bridge: a label is a mailbox below `Labels/`, and an email with two
//! labels is in its folder and in two such mailboxes. A label comes with UID COPY and goes with
//! UID EXPUNGE of its one copy. The email never leaves its folder.

use std::collections::BTreeMap;

use hyperbox_conformance::servers::message;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::{Action, Applied, MailSource};

use crate::imap::{World, sync_all};
use crate::marks::{DAY1, bulk, commands};
use crate::moves_many::{finish, name};

/// What Bridge says that it can do for a change.
const BRIDGE: &[&str] = &["UIDPLUS", "MOVE"];
const WORK: &str = "Folders/Work";
const BLUE: &str = "Labels/Blue";
const RED: &str = "Labels/Red";

/// Each email, with its mailboxes and the flags there.
type State = BTreeMap<String, Vec<(String, Vec<String>)>>;

/// `count` emails in the folder Work. The first `blue` ones are in Blue, and all are in Red.
async fn bridge(capabilities: &[&str], count: u32, blue: u32) -> World {
    let world = World::new(capabilities).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox(WORK, &[], 201);
        s.add_mailbox(BLUE, &[], 202);
        s.add_mailbox(RED, &[], 203);
        // The UID of a copy is never the one of the email.
        for n in 1..=3 {
            s.append(
                BLUE,
                &message(&format!("other.{n}@example.com"), "x"),
                DAY1,
                &[],
            );
            s.append(
                RED,
                &message(&format!("other.{n}@example.com"), "x"),
                DAY1,
                &[],
            );
        }
        for n in 1..=count {
            let uid = s.append(
                WORK,
                &message(&format!("{n}@example.com"), "one"),
                DAY1,
                &[],
            );
            s.copy(WORK, uid, RED);
            if n <= blue {
                s.copy(WORK, uid, BLUE);
            }
        }
    }
    world
}

fn change(uid: u32, add: &[&str], remove: &[&str]) -> Action {
    let paths = |paths: &[&str]| paths.iter().map(ToString::to_string).collect();
    Action::Move {
        remote_id: format!("{WORK}/201:{uid}"),
        add: paths(add),
        remove: paths(remove),
    }
}

fn trash(uid: u32) -> Action {
    Action::Trash {
        remote_id: format!("{WORK}/201:{uid}"),
    }
}

fn state(world: &World) -> State {
    let mut state = State::new();
    for mailbox in &world.imap.lock().mailboxes {
        for mail in &mailbox.messages {
            let flags = mail.flags.iter().cloned().collect();
            let of = state.entry(name(&mail.raw)).or_default();
            of.push((mailbox.path.clone(), flags));
        }
    }
    state
}

/// The state with the emails `1..=count` in these mailboxes, without a flag.
fn expected(mut state: State, count: u32, paths: &[&str]) -> State {
    for n in 1..=count {
        let places = paths.iter().map(|path| (path.to_string(), Vec::new()));
        state.insert(format!("{n}@example.com"), places.collect());
    }
    state
}

/// The commands that change the server never touch the folder, and no one is a plain EXPUNGE.
fn only_labels_changed(world: &World) {
    let s = world.imap.lock();
    assert_eq!(s.logged("EXPUNGE"), [""; 0]);
    assert_eq!(s.logged("UID MOVE"), [""; 0]);
    for line in s.logged("UID COPY") {
        assert!(line.contains("Labels/"), "{line}");
    }
    let mut open = String::new();
    for line in &s.log {
        if let Some(path) = line
            .strip_prefix("SELECT ")
            .or(line.strip_prefix("EXAMINE "))
        {
            open = path.to_owned();
        }
        if line.starts_with("UID STORE") || line.starts_with("UID EXPUNGE") {
            assert!(open.contains("Labels/"), "{line} in {open}");
        }
    }
}

#[tokio::test]
async fn a_label_comes_and_goes_and_the_email_stays_in_its_folder() {
    for synced in [true, false] {
        let world = bridge(BRIDGE, 3, 0).await;
        let before = state(&world);
        let source = world.source();
        if synced {
            sync_all(&source, None, 100).await;
        }
        let add = change(2, &[BLUE], &[]);
        let remove = change(2, &[], &[BLUE]);
        // The Undo of each one comes before a sync.
        for _ in 0..2 {
            assert_eq!(source.apply(&add).await, Ok(Applied::Unchanged));
            let mut with = before.clone();
            let places = with.get_mut("2@example.com").unwrap();
            places.insert(1, (BLUE.into(), Vec::new()));
            assert_eq!(state(&world), with, "{synced}");
            assert_eq!(source.apply(&remove).await, Ok(Applied::Unchanged));
            assert_eq!(state(&world), before, "{synced}");
        }
        only_labels_changed(&world);
    }
}

#[tokio::test]
async fn an_email_with_the_label_gets_no_second_copy() {
    let world = bridge(BRIDGE, 4, 2).await;
    let before = state(&world);
    let source = world.source();
    sync_all(&source, None, 100).await;
    let actions: Vec<Action> = (1..=4).map(|uid| change(uid, &[BLUE], &[])).collect();
    assert!(bulk(&source, &actions).await.iter().all(Result::is_ok));
    assert_eq!(state(&world), expected(before, 4, &[WORK, BLUE, RED]));
    only_labels_changed(&world);
}

#[tokio::test]
async fn many_labels_take_few_commands() {
    let world = bridge(BRIDGE, 2000, 2000).await;
    let before = state(&world);
    let source = world.source();
    sync_all(&source, None, 1000).await;
    for (add, remove) in [(&[][..], &[BLUE][..]), (&[BLUE], &[])] {
        world.imap.lock().log.clear();
        let actions: Vec<Action> = (1..=2000).map(|uid| change(uid, add, remove)).collect();
        assert!(bulk(&source, &actions).await.iter().all(Result::is_ok));
        let sent = commands(&world.imap.lock()).len();
        println!("add {add:?}, remove {remove:?}: {sent} commands");
        assert!(sent <= 40, "{sent} commands");
        only_labels_changed(&world);
        if add.is_empty() {
            assert_eq!(state(&world), expected(before.clone(), 2000, &[WORK, RED]));
        }
    }
    assert_eq!(state(&world), before);
}

/// The steps of a label that comes and of one that goes.
const STEPS: [(&[&str], &[&str], &[&str]); 2] = [
    (&[BLUE], &[], &["UID FETCH", "UID COPY"]),
    (&[], &[BLUE], &["UID FETCH", "UID STORE", "UID EXPUNGE"]),
];

#[tokio::test]
async fn a_cut_at_any_step_changes_only_the_label() {
    for (add, remove, steps) in STEPS {
        for &step in steps {
            for bytes in [None, Some(0), Some(24), Some(usize::MAX)] {
                // With a restart, the next try knows nothing of the first one.
                for (synced, restart) in [(true, false), (false, false), (false, true)] {
                    let world = bridge(BRIDGE, 20, if add.is_empty() { 20 } else { 0 }).await;
                    let before = state(&world);
                    let mut source = world.source();
                    if synced {
                        sync_all(&source, None, 100).await;
                    }
                    match bytes {
                        None => world.imap.lock().fail_next(step, "* BYE the server stops"),
                        Some(bytes) => world.imap.lock().cut_next(step, bytes),
                    }
                    let actions: Vec<Action> =
                        (1..=20).map(|uid| change(uid, add, remove)).collect();
                    if restart {
                        bulk(&source, &actions).await;
                        source = world.source();
                    }
                    let results = finish(&source, &actions).await;
                    let case = format!("{step} {bytes:?} {synced} {restart}");
                    println!("{case}");
                    assert!(results.iter().all(Result::is_ok), "{case}: {results:?}");
                    let paths: &[&str] = match remove {
                        [] => &[WORK, BLUE, RED],
                        _ => &[WORK, RED],
                    };
                    assert_eq!(state(&world), expected(before, 20, paths), "{case}");
                    only_labels_changed(&world);
                }
            }
        }
    }
}

/// The connection ends between the mark and the removal. The list of the label is open and still
/// shows the email, and the person deletes it there.
#[tokio::test]
async fn a_delete_after_a_removal_without_its_end_keeps_the_email_in_the_trash() {
    for (restart, again) in [(false, false), (true, false), (false, true), (true, true)] {
        let world = bridge(BRIDGE, 2, 2).await;
        let before = state(&world);
        let mut source = world.source();
        sync_all(&source, None, 100).await;
        world
            .imap
            .lock()
            .fail_next("UID EXPUNGE", "* BYE the server stops");
        let remove = [change(1, &[], &[BLUE])];
        assert!(bulk(&source, &remove).await[0].is_err());
        assert!(state(&world)["1@example.com"].contains(&(BLUE.into(), vec!["\\Deleted".into()])));
        if restart {
            source = world.source();
        }
        if again {
            finish(&source, &remove).await;
        }
        let result = finish(&source, &[trash(1)]).await;
        assert!(result[0].is_ok(), "{result:?}");
        let mut after = before;
        after.insert("1@example.com".into(), vec![("Trash".into(), Vec::new())]);
        assert_eq!(state(&world), after, "{restart} {again}");
        assert_eq!(world.imap.lock().logged("EXPUNGE"), [""; 0]);
    }
}

#[tokio::test]
async fn a_server_that_cannot_remove_one_copy_changes_nothing() {
    let refused = |result: &Result<Applied, Error>| matches!(result, Err(Error::Rejected(_)));
    let remove = [change(1, &[], &[BLUE])];

    let world = bridge(&["MOVE"], 2, 2).await;
    let before = state(&world);
    let results = bulk(&world.source(), &remove).await;
    assert!(refused(&results[0]), "{results:?}");
    assert_eq!(state(&world), before);
    only_labels_changed(&world);

    // The mark that came before the refusal goes off again.
    for (answer, is_refusal) in [
        ("NO not here", true),
        ("OK nothing expunged", true),
        ("NO [UNAVAILABLE] busy", false),
    ] {
        let world = bridge(BRIDGE, 2, 2).await;
        world.imap.lock().fail_next("UID EXPUNGE", answer);
        let results = bulk(&world.source(), &remove).await;
        assert!(results[0].is_err(), "{answer}: {results:?}");
        assert_eq!(refused(&results[0]), is_refusal, "{answer}: {results:?}");
        assert_eq!(state(&world), before, "{answer}");
        only_labels_changed(&world);
    }
}

#[tokio::test]
async fn another_email_with_the_same_message_id_keeps_its_label() {
    let world = bridge(BRIDGE, 2, 1).await;
    {
        let mut s = world.imap.lock();
        let twin = message("1@example.com", "another text, which is longer");
        s.append(BLUE, &twin, DAY1, &[]);
    }
    let blue = world.imap.lock().uids(BLUE);
    let source = world.source();
    let remove = [change(1, &[], &[BLUE])];
    assert_eq!(bulk(&source, &remove).await, [Ok(Applied::Unchanged)]);
    // The three first ones are of other emails, then comes the copy that goes.
    let left: Vec<u32> = blue.iter().copied().filter(|uid| *uid != blue[3]).collect();
    assert_eq!(world.imap.lock().uids(BLUE), left);

    let results = bulk(&source, &remove).await;
    assert!(matches!(results[0], Err(Error::Rejected(_))), "{results:?}");
    assert_eq!(world.imap.lock().uids(BLUE), left);
    only_labels_changed(&world);
}

#[tokio::test]
async fn a_label_that_is_gone_changes_no_email() {
    let world = bridge(BRIDGE, 2, 2).await;
    let source = world.source();
    sync_all(&source, None, 100).await;
    world.imap.lock().mailboxes.retain(|m| m.path != BLUE);
    let before = state(&world);
    let results = bulk(&source, &[change(1, &[], &[BLUE])]).await;
    assert_eq!(results, [Ok(Applied::Unchanged)]);
    let results = bulk(&source, &[change(1, &[BLUE], &[])]).await;
    assert!(results[0].is_err(), "{results:?}");
    assert_eq!(state(&world), before);
    only_labels_changed(&world);
}

/// A move takes the email from folder to folder. Its labels stay, as in Proton Mail.
#[tokio::test]
async fn a_move_keeps_the_labels() {
    let world = bridge(BRIDGE, 2, 2).await;
    let before = state(&world);
    let source = world.source();
    sync_all(&source, None, 100).await;
    let results = bulk(&source, &[change(1, &["Archive"], &[WORK])]).await;
    assert!(results[0].is_ok(), "{results:?}");
    let mut after = before;
    let places = ["Archive", BLUE, RED].map(|path| (path.to_owned(), Vec::new()));
    after.insert("1@example.com".into(), places.into());
    assert_eq!(state(&world), after);
}
