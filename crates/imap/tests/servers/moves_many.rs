//! `apply_all` with moves, archives and trashes: few commands for many emails, and each email in
//! one place after a cut at any step.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use hyperbox_conformance::gmail_imap::{self, ALL, INBOX, SPAM, WORK};
use hyperbox_conformance::imap::{FakeImap, PASSWORD, Server};
use hyperbox_conformance::servers::{Mode, closed_port, message, password, settings, source};
use hyperbox_conformance::tls::localhost;
use hyperbox_core::contract::source::{Action, Applied, Change, MailSource};
use hyperbox_core::contract::{Error, Result};
use hyperbox_imap::ImapSource;

use crate::imap::{PLAIN, QRESYNC, World, new_messages, sync_all};
use crate::mail_gone::AllStored;
use crate::marks::{DAY1, bulk, commands, fill};

const MOVE_ONLY: &[&str] = &["MOVE"];
/// The most cuts in a row before a test gives up.
const TRIES: usize = 8;

fn archive(uid: u32) -> Action {
    move_to("Archive", uid)
}

fn move_to(target: &str, uid: u32) -> Action {
    Action::Move {
        remote_id: format!("INBOX/101:{uid}"),
        add: vec![target.into()],
        remove: vec!["INBOX".into()],
    }
}

fn trash(uid: u32) -> Action {
    Action::Trash {
        remote_id: format!("INBOX/101:{uid}"),
    }
}

async fn inbox(capabilities: &[&str], count: u32) -> World {
    let world = World::new(capabilities).await;
    fill(&mut world.imap.lock(), "INBOX", count);
    world
}

/// The Message-ID in a mail.
pub(crate) fn name(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("Message-ID: "));
    line.unwrap_or("none").trim_matches(['<', '>']).to_owned()
}

/// The mailboxes of each Message-ID.
fn places(world: &World) -> BTreeMap<String, Vec<String>> {
    let mut places: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for mailbox in &world.imap.lock().mailboxes {
        for mail in &mailbox.messages {
            let of = places.entry(name(&mail.raw)).or_default();
            of.push(mailbox.path.clone());
        }
    }
    places
}

/// The Message-ID of the email that `fill` gave this UID.
fn original(uid: u32) -> String {
    format!("{uid}.INBOX@example.com")
}

/// Each of the emails is in `target` and in no other place.
fn all_once_in(world: &World, target: &str, count: u32) {
    let expected: BTreeMap<_, _> = (1..=count)
        .map(|uid| (original(uid), vec![target.to_owned()]))
        .collect();
    assert_eq!(places(world), expected);
}

/// The Message-ID at a `remote_id`.
fn at(world: &World, remote_id: &str) -> Option<String> {
    let (path, rest) = remote_id.rsplit_once('/')?;
    let (uidvalidity, uid) = rest.split_once(':')?;
    let uid: u32 = uid.parse().ok()?;
    let mut s = world.imap.lock();
    let mailbox = s.mailbox(path);
    assert_eq!(mailbox.uidvalidity.to_string(), uidvalidity);
    let mail = mailbox.messages.iter().find(|m| m.uid == uid)?;
    Some(name(&mail.raw))
}

/// Each result is the new id of the email of its action. Returns how many ids are not known.
fn right_ids(world: &World, results: &[Result<Applied>]) -> usize {
    let mut unknown = 0;
    let mut given = BTreeSet::new();
    for (uid, result) in (1..).zip(results) {
        match result {
            Ok(Applied::Renamed(id)) => {
                assert_eq!(at(world, id), Some(original(uid)), "{id}");
                assert!(given.insert(id), "{id} twice");
            }
            Ok(Applied::Unknown) => unknown += 1,
            other => panic!("{uid}: {other:?}"),
        }
    }
    unknown
}

fn stopped(result: &Result<Applied>) -> bool {
    matches!(result, Err(Error::Offline(_) | Error::Server { .. }))
}

/// Applies the actions as the engine does: those that stopped go again.
pub(crate) async fn finish(source: &ImapSource, actions: &[Action]) -> Vec<Result<Applied>> {
    let mut results = bulk(source, actions).await;
    for _ in 0..TRIES {
        let left: Vec<usize> = (0..actions.len())
            .filter(|&i| stopped(&results[i]))
            .collect();
        if left.is_empty() {
            return results;
        }
        let again: Vec<Action> = left.iter().map(|&i| actions[i].clone()).collect();
        for (i, result) in left.into_iter().zip(bulk(source, &again).await) {
            results[i] = result;
        }
    }
    panic!(
        "the moves do not end: {:?}",
        results.iter().find(|r| stopped(r))
    );
}

#[tokio::test]
async fn five_thousand_moves_take_few_commands() {
    type Make = fn(u32) -> Action;
    let kinds: [(&str, Make, &str); 3] = [
        ("move", |uid| move_to("Sent", uid), "Sent"),
        ("archive", archive, "Archive"),
        ("trash", trash, "Trash"),
    ];
    // Without MOVE each part takes a COPY, a STORE and an EXPUNGE.
    for (capabilities, most) in [(QRESYNC, 40), (PLAIN, 60)] {
        for (what, action, target) in kinds {
            let world = inbox(capabilities, 5000).await;
            let source = world.source();
            sync_all(&source, None, 1000).await;
            world.imap.lock().log.clear();
            let actions: Vec<Action> = (1..=5000).map(action).collect();
            let started = Instant::now();
            let results = bulk(&source, &actions).await;
            let took = started.elapsed();
            let sent = commands(&world.imap.lock()).len();
            println!("{what} {capabilities:?}: {sent} commands, {took:?}");
            assert!(sent <= most, "{sent} commands");
            assert_eq!(right_ids(&world, &results), 0);
            all_once_in(&world, target, 5000);
        }
    }
}

/// The steps of a move with each kind of server.
const STEPS: [(&[&str], &[&str]); 3] = [
    (QRESYNC, &["UID FETCH", "UID MOVE"]),
    (MOVE_ONLY, &["UID FETCH", "UID MOVE", "UID SEARCH"]),
    (
        PLAIN,
        &["UID FETCH", "UID COPY", "UID STORE", "UID EXPUNGE"],
    ),
];

#[tokio::test]
async fn a_cut_at_any_step_leaves_each_email_in_one_place() {
    for (capabilities, steps) in STEPS {
        for &step in steps {
            // Before the command runs, and after it with nothing, with a part or with all of
            // its answer. Without a sync the copy in the target can be any copy.
            for bytes in [None, Some(0), Some(9), Some(24), Some(60), Some(usize::MAX)] {
                for synced in [true, false] {
                    let world = inbox(capabilities, 30).await;
                    let source = world.source();
                    if synced {
                        sync_all(&source, None, 100).await;
                    }
                    {
                        let mut s = world.imap.lock();
                        match bytes {
                            None => s.fail_next(step, "* BYE the server stops"),
                            Some(bytes) => s.cut_next(step, bytes),
                        }
                    }
                    let actions: Vec<Action> = (1..=30).map(archive).collect();
                    let results = finish(&source, &actions).await;
                    let case = format!("{capabilities:?} {step} {bytes:?} {synced}");
                    println!("{case}");
                    all_once_in(&world, "Archive", 30);
                    let unknown = right_ids(&world, &results);
                    assert!(!synced || unknown == 0, "{case}: {unknown}");
                }
            }
        }
    }
}

#[tokio::test]
async fn a_cut_and_a_restart_leave_each_email_in_one_place() {
    for (capabilities, steps) in STEPS {
        for &step in steps {
            for bytes in [None, Some(0), Some(24), Some(usize::MAX)] {
                let world = inbox(capabilities, 30).await;
                {
                    let mut s = world.imap.lock();
                    match bytes {
                        None => s.fail_next(step, "* BYE the server stops"),
                        Some(bytes) => s.cut_next(step, bytes),
                    }
                }
                let actions: Vec<Action> = (1..=30).map(archive).collect();
                // The results of the first run are lost with the app.
                bulk(&world.source(), &actions).await;
                let results = finish(&world.source(), &actions).await;
                println!("{capabilities:?} {step} {bytes:?}");
                all_once_in(&world, "Archive", 30);
                right_ids(&world, &results);
            }
        }
    }
}

/// Two cuts in a row, at each pair of steps.
#[tokio::test]
async fn a_second_cut_in_the_second_try_changes_nothing() {
    for (capabilities, steps) in STEPS {
        for &first in steps {
            for &second in steps {
                let world = inbox(capabilities, 12).await;
                let source = world.source();
                sync_all(&source, None, 100).await;
                {
                    let mut s = world.imap.lock();
                    s.cut_next(first, 0);
                    s.cut_next(second, 0);
                }
                let actions: Vec<Action> = (1..=12).map(trash).collect();
                let results = finish(&source, &actions).await;
                println!("{capabilities:?} {first} {second}");
                all_once_in(&world, "Trash", 12);
                assert_eq!(right_ids(&world, &results), 0);
            }
        }
    }
}

#[tokio::test]
async fn a_server_without_move_and_uidplus_refuses_before_any_change() {
    let world = inbox(&[], 5).await;
    let actions: Vec<Action> = (1..=5).map(archive).collect();
    let results = bulk(&world.source(), &actions).await;
    let refused = |r: &Result<Applied>| matches!(r, Err(Error::Rejected(_)));
    assert!(results.iter().all(refused), "{results:?}");
    all_once_in(&world, "INBOX", 5);
    let s = world.imap.lock();
    for command in ["UID COPY", "UID STORE", "UID EXPUNGE", "EXPUNGE"] {
        assert!(s.logged(command).is_empty(), "{command}");
    }
}

/// Mail that the person or another program marked as deleted stays.
#[tokio::test]
async fn only_the_emails_of_the_set_are_expunged() {
    let world = inbox(PLAIN, 6).await;
    world.imap.lock().set_flags("INBOX", 4, &["\\Deleted"]);
    let actions: Vec<Action> = [1, 2, 3, 5].map(archive).into();
    bulk(&world.source(), &actions).await;
    let mut s = world.imap.lock();
    assert_eq!(s.uids("INBOX"), [4, 6]);
    assert!(s.logged("EXPUNGE").is_empty());
}

#[tokio::test]
async fn a_wrong_copyuid_gives_no_wrong_pair() {
    let codes = [
        "[COPYUID 102 1:4 4:1]",
        "[COPYUID 102 4:1 1:4]",
        "[COPYUID 102 1,3,2,4 1,3,2,4]",
        "[COPYUID 102 1:4 1:3]",
        "[COPYUID 102 1:3 1:3]",
        "[COPYUID 102 1:4 1:4294967295]",
        "[COPYUID 102 1:4294967295 1:4294967295]",
        "[COPYUID 102 1:4 1,1,2,3]",
        "[COPYUID 102 7:10 1:4]",
        "[COPYUID 0 1:4 1:4]",
        "[COPYUID 102 0:3 1:4]",
        "[COPYUID 102 1:4]",
        "[COPYUID 102 * *]",
        "[COPYUID x y z]",
        "[COPYUID",
        "",
    ];
    for capabilities in [QRESYNC, PLAIN] {
        for code in codes {
            let world = inbox(capabilities, 4).await;
            let source = world.source();
            sync_all(&source, None, 100).await;
            world.imap.lock().copyuid = Some(code.to_owned());
            let actions: Vec<Action> = (1..=4).map(archive).collect();
            let results = finish(&source, &actions).await;
            println!("{capabilities:?} {code}");
            assert_eq!(right_ids(&world, &results), 0);
            all_once_in(&world, "Archive", 4);
        }
    }
}

/// The new ids of emails that a Message-ID does not name stay unknown when the server does not
/// tell them.
#[tokio::test]
async fn an_email_without_a_message_id_and_two_with_the_same_get_no_guess() {
    for (capabilities, told) in [(QRESYNC, true), (PLAIN, true), (MOVE_ONLY, false)] {
        let world = World::new(capabilities).await;
        {
            let mut s = world.imap.lock();
            let none = message("x", "none").replace("Message-ID: <x>\n", "");
            s.append("INBOX", &none, DAY1, &[]);
            // Not the same email, and equal in all that a server tells cheaply.
            s.append("INBOX", &message("same@example.com", "aaa"), DAY1, &[]);
            s.append("INBOX", &message("same@example.com", "bbb"), DAY1, &[]);
            s.append("INBOX", &message("own@example.com", "own"), DAY1, &[]);
        }
        let source = world.source();
        sync_all(&source, None, 100).await;
        let actions: Vec<Action> = (1..=4).map(archive).collect();
        let results = finish(&source, &actions).await;
        let renamed = |uid| Ok(Applied::Renamed(format!("Archive/102:{uid}")));
        assert_eq!(results[3], renamed(4), "{capabilities:?}");
        for (uid, result) in (1..=3).zip(&results) {
            let expected = if told {
                renamed(uid)
            } else {
                Ok(Applied::Unknown)
            };
            assert_eq!(*result, expected, "{capabilities:?} {uid}");
        }
        let mut s = world.imap.lock();
        assert!(s.uids("INBOX").is_empty());
        assert_eq!(s.uids("Archive"), [1, 2, 3, 4]);
    }
}

/// After a cut the two stay two, and the email without a Message-ID stays one.
#[tokio::test]
async fn a_cut_does_not_lose_or_double_emails_that_are_alike() {
    for (capabilities, steps) in STEPS {
        for &step in steps {
            let world = World::new(capabilities).await;
            {
                let mut s = world.imap.lock();
                let none = message("x", "none").replace("Message-ID: <x>\n", "");
                s.append("INBOX", &none, DAY1, &[]);
                for subject in ["aaa", "bbb", "bbb"] {
                    let raw = message("same@example.com", subject);
                    s.append("INBOX", &raw, DAY1, &[]);
                }
            }
            let source = world.source();
            sync_all(&source, None, 100).await;
            world.imap.lock().cut_next(step, 0);
            let actions: Vec<Action> = (1..=4).map(archive).collect();
            let results = finish(&source, &actions).await;
            let mut s = world.imap.lock();
            for (result, name) in results.iter().zip(["none", "aaa", "bbb", "bbb"]) {
                let Ok(Applied::Renamed(id)) = result else {
                    continue;
                };
                let uid: u32 = id.strip_prefix("Archive/102:").unwrap().parse().unwrap();
                let mut messages = s.mailbox("Archive").messages.iter();
                let raw = &messages.find(|m| m.uid == uid).unwrap().raw;
                let text = String::from_utf8_lossy(raw);
                assert!(
                    text.contains(name),
                    "{capabilities:?} {step}: {id} is not {name}"
                );
            }
            let of = |path: &str| {
                let mailbox = s.mailboxes.iter().find(|m| m.path == path).unwrap();
                let mut raw: Vec<_> = mailbox.messages.iter().map(|m| m.raw.clone()).collect();
                raw.sort();
                raw
            };
            assert!(of("INBOX").is_empty(), "{capabilities:?} {step}");
            let archived = of("Archive");
            let kinds: BTreeSet<_> = archived.iter().collect();
            assert_eq!(kinds.len(), 3, "{capabilities:?} {step}: one is lost");
            println!("{capabilities:?} {step}: {} emails", archived.len());
        }
    }
}

/// Another app takes one of two equal emails out of the target before the search for the new
/// ids: the one that is left can be either.
#[tokio::test]
async fn one_of_two_equal_emails_in_the_target_is_no_answer() {
    let world = World::new(MOVE_ONLY).await;
    for _ in 0..2 {
        let raw = message("same@example.com", "aaa");
        world.imap.lock().append("INBOX", &raw, DAY1, &[]);
    }
    let source = world.source();
    sync_all(&source, None, 100).await;
    let (release, paused) = tokio::sync::oneshot::channel();
    world.imap.lock().pause = Some(("EXAMINE Archive".into(), paused));
    let actions = [archive(1), archive(2)];
    let other_app = async {
        while world.imap.lock().pause.is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        world.imap.lock().expunge("Archive", 1);
        release.send(()).unwrap();
    };
    let (results, ()) = tokio::join!(bulk(&source, &actions), other_app);
    assert_eq!(results, [Ok(Applied::Unknown), Ok(Applied::Unknown)]);
}

/// The server moves some of the emails and is then too busy for the others.
#[tokio::test]
async fn a_busy_answer_after_half_of_a_move_keeps_that_half() {
    let world = inbox(QRESYNC, 10).await;
    refuse(&mut world.imap.lock(), 6, "NO [UNAVAILABLE] later");
    world.imap.lock().partial_moves = true;
    let source = world.source();
    let actions: Vec<Action> = (1..=10).map(archive).collect();
    let results = bulk(&source, &actions).await;
    assert_eq!(right_ids(&world, &results[..5]), 0);
    assert!(results[5..].iter().all(stopped), "{results:?}");
    world.imap.lock().refused_uids.clear();
    let rest = finish(&source, &actions[5..]).await;
    assert!(rest.iter().all(Result::is_ok), "{rest:?}");
    all_once_in(&world, "Archive", 10);
}

fn refuse(s: &mut Server, uid: u32, answer: &str) {
    s.refused_uids.push((uid, answer.into()));
}

#[tokio::test]
async fn one_gone_and_one_refused_email_do_not_hold_back_the_others() {
    for capabilities in [QRESYNC, MOVE_ONLY, PLAIN] {
        for partial in [false, true] {
            let world = inbox(capabilities, 200).await;
            {
                let mut s = world.imap.lock();
                s.expunge("INBOX", 40);
                refuse(&mut s, 77, "NO not this one");
                s.partial_moves = partial;
            }
            let actions: Vec<Action> = (1..=200).map(archive).collect();
            let results = bulk(&world.source(), &actions).await;
            for (uid, result) in (1..).zip(&results) {
                match uid {
                    40 => assert!(
                        matches!(result, Ok(Applied::Unknown) | Err(Error::NotFound(_))),
                        "{result:?}"
                    ),
                    77 => assert!(matches!(result, Err(Error::Rejected(_))), "{result:?}"),
                    _ => {
                        let Ok(Applied::Renamed(id)) = result else {
                            panic!("{capabilities:?} {partial} {uid}: {result:?}")
                        };
                        assert_eq!(at(&world, id), Some(original(uid)));
                    }
                }
            }
            let mut s = world.imap.lock();
            assert_eq!(s.uids("INBOX"), [77]);
            assert_eq!(s.uids("Archive").len(), 198);
            let sent = commands(&s).len();
            println!("{capabilities:?} partial {partial}: {sent} commands");
            assert!(sent <= 60, "{sent} commands");
        }
    }
}

#[tokio::test]
async fn a_target_that_takes_no_email_is_asked_once() {
    for capabilities in [QRESYNC, PLAIN] {
        let world = inbox(capabilities, 1000).await;
        let actions: Vec<Action> = (1..=1000).map(|uid| move_to("Gone", uid)).collect();
        let results = bulk(&world.source(), &actions).await;
        assert!(results.iter().all(Result::is_err));
        assert!(!results.iter().any(stopped), "{:?}", results[0]);
        all_once_in(&world, "INBOX", 1000);
        let sent = commands(&world.imap.lock()).len();
        assert!(sent <= 12, "{sent} commands");

        // The target is there, and nobody can put an email in it.
        let world = inbox(capabilities, 1000).await;
        for uid in 1..=1000 {
            refuse(&mut world.imap.lock(), uid, "NO [NOPERM] not here");
        }
        let actions: Vec<Action> = (1..=1000).map(archive).collect();
        let results = bulk(&world.source(), &actions).await;
        let rejected = |r: &Result<Applied>| matches!(r, Err(Error::Rejected(_)));
        assert!(results.iter().all(rejected), "{:?}", results[0]);
        all_once_in(&world, "INBOX", 1000);
        let sent = commands(&world.imap.lock()).len();
        assert!(sent <= 12, "{sent} commands");
    }
}

#[tokio::test]
async fn a_full_mailbox_and_a_read_only_one_change_nothing() {
    for capabilities in [QRESYNC, PLAIN] {
        let world = inbox(capabilities, 1000).await;
        for uid in 1..=1000 {
            refuse(&mut world.imap.lock(), uid, "NO [OVERQUOTA] full");
        }
        let actions: Vec<Action> = (1..=1000).map(archive).collect();
        let results = bulk(&world.source(), &actions).await;
        let rejected = |r: &Result<Applied>| matches!(r, Err(Error::Rejected(_)));
        assert!(results.iter().all(rejected), "{:?}", results[0]);
        all_once_in(&world, "INBOX", 1000);
        let sent = commands(&world.imap.lock()).len();
        println!("{capabilities:?} full: {sent} commands");
        assert!(sent <= 50, "{sent} commands");

        let world = inbox(capabilities, 1000).await;
        world.imap.lock().read_only.push("INBOX".into());
        let results = bulk(&world.source(), &actions).await;
        assert!(results.iter().all(rejected), "{:?}", results[0]);
        all_once_in(&world, "INBOX", 1000);
        let sent = commands(&world.imap.lock()).len();
        println!("{capabilities:?} read-only: {sent} commands");
        assert!(sent <= 12, "{sent} commands");
    }
}

#[tokio::test]
async fn another_uidvalidity_moves_nothing() {
    let world = inbox(QRESYNC, 5).await;
    world.imap.lock().mailbox("INBOX").uidvalidity = 999;
    let actions: Vec<Action> = (1..=5).map(archive).collect();
    let results = bulk(&world.source(), &actions).await;
    let one = world.source().apply(&actions[0]).await;
    assert!(results.iter().all(|r| *r == one), "{results:?} {one:?}");
    all_once_in(&world, "INBOX", 5);
}

/// An email that is also in another own mailbox: the copy decides as in the single move.
async fn with_copies(capabilities: &[&str]) -> World {
    let world = inbox(capabilities, 60).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("Work", &[], 201);
        s.add_mailbox("Bills", &[], 202);
        for uid in 1..=60 {
            if uid % 3 == 0 {
                s.copy("INBOX", uid, "Work");
            }
            if uid % 5 == 0 {
                s.copy("INBOX", uid, "Bills");
            }
            if uid % 7 == 0 {
                s.copy("INBOX", uid, "Archive");
            }
        }
    }
    world
}

/// Everything at the server that a person sees.
fn state(world: &World) -> BTreeMap<String, Vec<(String, Vec<String>)>> {
    let of = |m: &hyperbox_conformance::imap::Mailbox| {
        let mails = m.messages.iter();
        let mut mails: Vec<_> = mails
            .map(|m| (name(&m.raw), m.flags.iter().cloned().collect()))
            .collect();
        mails.sort();
        (m.path.clone(), mails)
    };
    world.imap.lock().mailboxes.iter().map(of).collect()
}

/// The emails that a result names, in place of their new UID: two moves in another order give
/// other numbers.
fn named(world: &World, results: &[Result<Applied>]) -> Vec<Result<Option<String>>> {
    let name = |applied: &Applied| match applied {
        Applied::Renamed(id) => {
            let path = id.rsplit_once('/').unwrap().0;
            Some(format!("{path} {:?}", at(world, id)))
        }
        _ => None,
    };
    let result = |r: &Result<Applied>| r.as_ref().map(name).map_err(Clone::clone);
    results.iter().map(result).collect()
}

#[tokio::test]
async fn many_random_moves_end_as_one_after_the_other() {
    let mut random = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = |below: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % below
    };
    for round in 0..24 {
        let capabilities = [QRESYNC, PLAIN, MOVE_ONLY][round % 3];
        let (one, many) = (
            with_copies(capabilities).await,
            with_copies(capabilities).await,
        );
        let sources = [one.source(), many.source()];
        let (gone, refused) = (1 + next(60) as u32, 1 + next(60) as u32);
        for (world, source) in [&one, &many].into_iter().zip(&sources) {
            sync_all(source, None, 500).await;
            let mut s = world.imap.lock();
            s.expunge("INBOX", gone);
            if refused != gone {
                refuse(&mut s, refused, "NO not this one");
            }
        }
        let paths = ["Archive", "Work", "Bills", "Sent"];
        let mut actions = Vec::new();
        for uid in 1..=60 {
            let target = paths[next(4) as usize];
            actions.push(match next(4) {
                0 => trash(uid),
                1 => Action::Move {
                    remote_id: format!("INBOX/101:{uid}"),
                    add: vec![target.into()],
                    remove: vec!["INBOX".into(), "Work".into()],
                },
                _ => move_to(target, uid),
            });
        }
        let mut alone = Vec::new();
        for action in &actions {
            alone.push(sources[0].apply(action).await);
        }
        let results = bulk(&sources[1], &actions).await;
        assert_eq!(named(&many, &results), named(&one, &alone), "{round}");
        assert_eq!(state(&many), state(&one), "{round}");
    }
}

/// After a restart the queue goes out before the first sync, so the server tells where the
/// copies are. A trash takes each of them, and a large mailbox is not read whole.
#[tokio::test]
async fn many_moves_before_the_first_sync_find_the_copies_with_few_commands() {
    let world = inbox(QRESYNC, 1000).await;
    {
        let mut s = world.imap.lock();
        for n in 0..20 {
            let path = format!("Folder {n}");
            s.add_mailbox(&path, &[], 300 + n);
            for uid in 1..=1000 {
                if uid % 20 == n {
                    s.copy("INBOX", uid, &path);
                }
            }
        }
    }
    let actions: Vec<Action> = (1..=1000).map(trash).collect();
    let results = bulk(&world.source(), &actions).await;
    assert_eq!(results.iter().find(|r| r.is_err()), None);
    for (name, places) in places(&world) {
        assert!(
            places.iter().all(|path| path == "Trash"),
            "{name} {places:?}"
        );
    }
    let sent = commands(&world.imap.lock()).len();
    println!("trash before a sync: {sent} commands");
    assert!(sent <= 110, "{sent} commands");
}

/// A copy that came after the last sync stays where it is, and the next sync shows it.
#[tokio::test]
async fn a_copy_that_came_after_the_sync_stays() {
    let world = inbox(QRESYNC, 3).await;
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 100).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("Work", &[], 201);
        s.copy("INBOX", 2, "Work");
    }
    let actions: Vec<Action> = (1..=3).map(trash).collect();
    let results = bulk(&source, &actions).await;
    assert_eq!(right_ids(&world, &results), 0);
    assert_eq!(places(&world)[&original(2)], ["Trash", "Work"]);
    let (calls, _) = sync_all(&source, Some(cursor), 100).await;
    let shown = format!("{:?}", calls.concat());
    assert!(shown.contains("Work"), "{shown}");
}

/// A copy that Hyperbox made after the last sync goes too: the state of that sync does not have it.
#[tokio::test]
async fn a_copy_that_hyperbox_made_goes_too() {
    for capabilities in [QRESYNC, PLAIN] {
        let world = inbox(capabilities, 3).await;
        world.imap.lock().add_mailbox("Work", &[], 201);
        let source = world.source();
        sync_all(&source, None, 100).await;
        let copy = Action::Move {
            remote_id: "INBOX/101:2".into(),
            add: vec!["Work".into()],
            remove: Vec::new(),
        };
        assert_eq!(bulk(&source, &[copy]).await, [Ok(Applied::Unchanged)]);
        assert_eq!(places(&world)[&original(2)], ["INBOX", "Work"]);
        let actions: Vec<Action> = (1..=3).map(trash).collect();
        assert_eq!(right_ids(&world, &bulk(&source, &actions).await), 0);
        all_once_in(&world, "Trash", 3);
    }
}

/// The Undo of a large archive: the new ids go back, and each email is in INBOX once.
#[tokio::test]
async fn a_large_archive_goes_back() {
    for capabilities in [QRESYNC, PLAIN, MOVE_ONLY] {
        let world = inbox(capabilities, 2000).await;
        let source = world.source();
        sync_all(&source, None, 500).await;
        let actions: Vec<Action> = (1..=2000).map(archive).collect();
        let results = bulk(&source, &actions).await;
        assert_eq!(right_ids(&world, &results), 0);
        let back: Vec<Action> = results
            .iter()
            .map(|result| match result {
                Ok(Applied::Renamed(id)) => Action::Move {
                    remote_id: id.clone(),
                    add: vec!["INBOX".into()],
                    remove: vec!["Archive".into()],
                },
                other => panic!("{other:?}"),
            })
            .collect();
        let results = bulk(&source, &back).await;
        assert_eq!(right_ids(&world, &results), 0);
        all_once_in(&world, "INBOX", 2000);
    }
}

/// After a restart the queue goes out before the first sync, in small groups. Only the first group
/// looks in each mailbox for a copy that would name its email: the sync names the others.
#[tokio::test]
async fn single_moves_before_the_first_sync_search_the_account_once() {
    let world = inbox(QRESYNC, 40).await;
    {
        let mut s = world.imap.lock();
        for n in 0..20 {
            s.add_mailbox(&format!("Folder {n}"), &[], 300 + n);
        }
        s.copy("INBOX", 40, "Folder 7");
    }
    let (_, cursor) = sync_all(&world.source(), None, 500).await;
    let source = world.source();
    world.imap.lock().log.clear();
    let mut results = Vec::new();
    for uid in 1..=40 {
        results.extend(bulk(&source, &[archive(uid)]).await);
    }
    let sent = commands(&world.imap.lock()).len();
    println!("40 single moves before the first sync: {sent} commands");
    assert!(sent <= 220, "{sent} commands");
    assert_eq!(right_ids(&world, &results), 39);
    assert_eq!(results[39], Ok(Applied::Unknown));
    let (calls, _) = sync_all(&source, Some(cursor), 500).await;
    let named = ids_of(&calls);
    for uid in 1..=39 {
        assert_eq!(places(&world)[&original(uid)], ["Archive"], "{uid}");
        assert!(named[&original(uid)].starts_with("Archive"), "{uid}");
    }
    assert_eq!(places(&world)[&original(40)], ["Archive", "Folder 7"]);
}

/// The sync that follows a large archive has many pages. An Undo, and a move of other emails, go out
/// between two of them, and they must not search each mailbox.
#[tokio::test]
async fn moves_between_two_pages_of_a_sync_take_few_commands() {
    for capabilities in [QRESYNC, PLAIN] {
        let world = inbox(capabilities, 600).await;
        world.imap.lock().add_mailbox("Work", &[], 201);
        let source = world.source();
        let (_, cursor) = sync_all(&source, None, 500).await;
        let actions: Vec<Action> = (1..=300).map(archive).collect();
        let results = bulk(&source, &actions).await;
        assert_eq!(right_ids(&world, &results), 0);
        // A new email, and its copy that a later page has.
        {
            let mut s = world.imap.lock();
            for n in 1..=50 {
                let new = message(&format!("new-{n}@example.com"), "one");
                let uid = s.append("INBOX", &new, DAY1, &[]);
                s.copy("INBOX", uid, "Work");
            }
        }
        let page = source.sync(Some(&cursor), 50).await.unwrap();
        assert!(page.more);
        let shown = ids_of(&[page.changes]);
        assert!(shown["new-1@example.com"].starts_with("INBOX"), "{shown:?}");
        world.imap.lock().log.clear();

        let back = results.iter().map(|result| match result {
            Ok(Applied::Renamed(id)) => Action::Move {
                remote_id: id.clone(),
                add: vec!["INBOX".into()],
                remove: vec!["Archive".into()],
            },
            other => panic!("{other:?}"),
        });
        let results = bulk(&source, &back.collect::<Vec<_>>()).await;
        assert_eq!(right_ids(&world, &results), 0);
        let others: Vec<Action> = (301..=600).map(archive).collect();
        let results = bulk(&source, &others).await;
        assert!(
            results
                .iter()
                .all(|result| matches!(result, Ok(Applied::Renamed(_))))
        );
        let sent = commands(&world.imap.lock()).len();
        println!("two moves between two pages: {sent} commands");
        assert!(sent <= 10, "{sent} commands");
        for (uid, target) in (1..=300)
            .map(|uid| (uid, "INBOX"))
            .chain([(301, "Archive"), (600, "Archive")])
        {
            assert_eq!(places(&world)[&original(uid)], [target], "{uid}");
        }

        let trash = Action::Trash {
            remote_id: shown["new-1@example.com"].clone(),
        };
        assert!(bulk(&source, &[trash]).await[0].is_ok());
        let new = &places(&world)["new-1@example.com"];
        assert!(new.iter().all(|path| path == "Trash"), "{new:?}");
    }
}

/// An email with another copy gets the id of a copy after its move. The page that takes the old id
/// away gives the email with all its mailboxes, also when the target has more new emails than a
/// page: the store keeps its row, so an Undo finds it.
#[tokio::test]
async fn the_page_without_the_old_id_names_the_new_mailbox() {
    for (capabilities, target) in [(QRESYNC, "Archive"), (PLAIN, "Archive"), (QRESYNC, "Later")] {
        let world = inbox(capabilities, 200).await;
        {
            let mut s = world.imap.lock();
            s.add_mailbox("Copies", &[], 201);
            s.add_mailbox("Later", &[], 202);
            for uid in 1..=70 {
                s.copy("INBOX", uid, "Copies");
            }
        }
        let source = world.source();
        let (_, cursor) = sync_all(&source, None, 500).await;
        let actions: Vec<Action> = (1..=200).map(|uid| move_to(target, uid)).collect();
        let results = bulk(&source, &actions).await;
        assert_eq!(right_ids(&world, &results), 70);
        // A new email is no part of the move.
        let new = message("new@example.com", "one");
        world.imap.lock().append(target, &new, DAY1, &[]);
        let (calls, cursor) = sync_all(&source, Some(cursor), 50).await;
        assert!(calls.len() > 2, "{} pages", calls.len());
        let mut shown = BTreeMap::new();
        for (page, changes) in calls.iter().enumerate() {
            for mail in new_messages(changes) {
                let folders: BTreeSet<_> = mail.folders.iter().cloned().collect();
                let had = shown.insert(name(&mail.headers), (page, folders));
                assert_eq!(had, None, "{}", mail.remote_id);
            }
        }
        for uid in 1..=70 {
            let both = BTreeSet::from(["Copies".to_owned(), target.to_owned()]);
            assert_eq!(shown[&original(uid)], (0, both), "{uid}");
        }
        assert_eq!(shown.len(), 201);
        let (calls, _) = sync_all(&source, Some(cursor), 50).await;
        assert_eq!(calls.concat(), []);
    }
}

/// The `remote_id` of each new email.
fn ids_of(calls: &[Vec<Change>]) -> BTreeMap<String, String> {
    (calls.iter().flat_map(|changes| new_messages(changes)))
        .map(|mail| (name(&mail.headers), mail.remote_id.clone()))
        .collect()
}

/// The same for an email that another copy names: that one stays, and its copy in the archive goes
/// back to the inbox.
#[tokio::test]
async fn the_first_page_after_a_move_of_the_other_copies_names_the_new_mailbox() {
    let world = inbox(QRESYNC, 200).await;
    {
        let mut s = world.imap.lock();
        s.add_mailbox("Copies", &[], 201);
        for uid in 1..=70 {
            s.copy("INBOX", uid, "Copies");
        }
    }
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 500).await;
    let actions: Vec<Action> = (1..=200).map(|uid| move_to("Archive", uid)).collect();
    bulk(&source, &actions).await;
    let (calls, cursor) = sync_all(&source, Some(cursor), 500).await;
    let ids = ids_of(&calls);
    let back = |add: &str, remove: &str| -> Vec<Action> {
        let ids = (1..=200).map(|uid| ids[&original(uid)].clone());
        ids.map(|remote_id| Action::Move {
            remote_id,
            add: vec![add.into()],
            remove: vec![remove.into()],
        })
        .collect()
    };
    assert_eq!(
        ids.values().filter(|id| id.starts_with("Copies")).count(),
        70
    );
    // The person changes their mind twice before the sync.
    for (add, remove) in [
        ("INBOX", "Archive"),
        ("Archive", "INBOX"),
        ("INBOX", "Archive"),
    ] {
        bulk(&source, &back(add, remove)).await;
    }
    let (calls, _) = sync_all(&source, Some(cursor), 50).await;
    assert!(calls.len() > 2, "{} pages", calls.len());
    let told: BTreeMap<_, _> = (calls[0].iter())
        .filter_map(|change| match change {
            Change::Folders { remote_id, folders } => Some((
                remote_id,
                BTreeSet::from_iter(folders.iter().map(String::as_str)),
            )),
            _ => None,
        })
        .collect();
    for uid in 1..=70 {
        let folders = &told[&ids[&original(uid)]];
        assert_eq!(folders, &BTreeSet::from(["Copies", "INBOX"]), "{uid}");
    }
}

/// The app refreshes the open list while the queue still works. That page reads one mailbox, so it
/// cannot tell where the moved copy is now, and it says nothing of it. The next sync names it.
#[tokio::test]
async fn a_page_of_the_open_folder_does_not_hide_a_moved_email() {
    for capabilities in [QRESYNC, PLAIN] {
        // The email has the id of the copy that moves. After a move, it has the id of the other one.
        for own in ["INBOX", "Copies"] {
            let world = inbox(capabilities, 120).await;
            {
                let mut s = world.imap.lock();
                s.add_mailbox("Copies", &[], 201);
                for uid in 1..=70 {
                    s.copy("INBOX", uid, "Copies");
                }
            }
            let source = world.source();
            let (calls, mut cursor) = sync_all(&source, None, 500).await;
            let mut ids = ids_of(&calls);
            let moves = |ids: &BTreeMap<String, String>, add: &str, remove: &str| -> Vec<Action> {
                let ids = (1..=70).map(|uid| ids[&original(uid)].clone());
                ids.map(|remote_id| Action::Move {
                    remote_id,
                    add: vec![add.into()],
                    remove: vec![remove.into()],
                })
                .collect()
            };
            if own == "Copies" {
                bulk(&source, &moves(&ids, "Archive", "INBOX")).await;
                let (calls, next) = sync_all(&source, Some(cursor), 500).await;
                ids.extend(ids_of(&calls));
                bulk(&source, &moves(&ids, "INBOX", "Archive")).await;
                (_, cursor) = sync_all(&source, Some(next), 500).await;
            }
            assert!(ids[&original(1)].starts_with(own));
            bulk(&source, &moves(&ids, "Archive", "INBOX")).await;

            let page = source.folder_page_cached("INBOX", None, 50, Some(&cursor), &AllStored);
            let (page, account) = page.await.unwrap();
            for uid in 1..=70 {
                let id = &ids[&original(uid)];
                let told = page.changes.iter().find(|change| match change {
                    Change::Deleted { remote_id } | Change::Folders { remote_id, .. } => {
                        remote_id == id
                    }
                    _ => false,
                });
                assert!(told.is_none(), "{own}: {told:?}");
            }

            let (calls, _) = sync_all(&source, account, 50).await;
            let mut places = BTreeMap::new();
            for change in calls.iter().flatten() {
                match change {
                    Change::Summary(mail) => {
                        places.insert(name(&mail.headers), mail.folders.clone());
                    }
                    Change::Folders { remote_id, folders } => {
                        for (name, _) in ids.iter().filter(|(_, id)| *id == remote_id) {
                            places.insert(name.clone(), folders.clone());
                        }
                    }
                    _ => {}
                }
            }
            for uid in 1..=70 {
                let folders =
                    BTreeSet::from_iter(places[&original(uid)].iter().map(String::as_str));
                assert_eq!(
                    folders,
                    BTreeSet::from(["Copies", "Archive"]),
                    "{own} {uid}"
                );
            }
        }
    }
}

/// The queue sends the first move alone and makes the groups larger when the server is fast.
#[tokio::test]
async fn one_move_opens_its_mailbox_once() {
    let world = inbox(QRESYNC, 1).await;
    let source = world.source();
    sync_all(&source, None, 50).await;
    world.imap.lock().log.clear();
    let results = bulk(&source, &[move_to("Archive", 1)]).await;
    assert_eq!(right_ids(&world, &results), 0);
    let selects = |line: &&String| line.contains("SELECT");
    assert_eq!(world.imap.lock().log.iter().filter(selects).count(), 1);
}

const FIRST: u64 = 1_800_000_000_000_000_000;

async fn gmail(count: u64) -> (FakeImap, ImapSource) {
    let tls = localhost();
    let imap = gmail_imap::start(&tls, &[]).await;
    for n in 0..count {
        let labels: &[&str] = if n % 10 == 0 { &[SPAM] } else { &[INBOX, WORK] };
        let raw = message(&format!("{n}@example.com"), "one");
        gmail_imap::add(&mut imap.lock(), FIRST + n, FIRST + n, &raw, &[], labels);
    }
    let settings = settings((imap.address, Mode::Tls), (closed_port(), Mode::Tls));
    let source = source(settings, password(PASSWORD), &tls).with_gmail_extensions();
    (imap, source)
}

#[tokio::test]
async fn gmail_moves_take_few_commands() {
    let id = |n| format!("gm:{}", FIRST + n);
    let (imap, source) = gmail(1000).await;
    let archive = |n| Action::Move {
        remote_id: id(n),
        add: vec![],
        remove: vec!["INBOX".into()],
    };
    let actions: Vec<Action> = (0..1000).map(archive).collect();
    let results = bulk(&source, &actions).await;
    assert!(
        results.iter().all(Result::is_ok),
        "{:?}",
        results.iter().find(|r| r.is_err())
    );
    {
        let mut s = imap.lock();
        println!("Gmail archive: {} commands", commands(&s).len());
        assert!(commands(&s).len() <= 45);
        s.log.clear();
    }
    let actions: Vec<Action> = (0..1000)
        .map(|n| Action::Trash { remote_id: id(n) })
        .collect();
    let results = bulk(&source, &actions).await;
    assert!(
        results.iter().all(Result::is_ok),
        "{:?}",
        results.iter().find(|r| r.is_err())
    );
    let mut s = imap.lock();
    println!("Gmail trash: {} commands", commands(&s).len());
    assert!(commands(&s).len() <= 60);
    // The fake keeps its mailboxes when a label changes.
    let trashed = |m: &hyperbox_conformance::imap::Message| {
        let labels = &m.gmail.as_ref().unwrap().labels;
        labels.contains("\\Trash") && !labels.contains("\\Inbox")
    };
    assert!(s.mailbox(ALL).messages.iter().all(trashed));
}
