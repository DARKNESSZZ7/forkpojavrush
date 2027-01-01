//! `apply_all` with flag changes: few commands for many emails, the same result for each email as
//! one `apply`, and a mark on each own copy.

use std::time::Instant;

use hyperbox_conformance::gmail_imap::{self, ALL, INBOX, SPAM, TRASH, WORK};
use hyperbox_conformance::imap::{FakeImap, PASSWORD, Server};
use hyperbox_conformance::servers::{Mode, closed_port, message, password, settings, source};
use hyperbox_conformance::tls::localhost;
use hyperbox_core::contract::model::FlagChanges;
use hyperbox_core::contract::source::{Action, Applied, Change, MailSource, Priority};
use hyperbox_core::contract::{Error, Result};
use hyperbox_imap::ImapSource;

use crate::imap::{CONDSTORE, PLAIN, World, sync_all};

pub(crate) const DAY1: &str = "01-Nov-2026 10:00:00 +0000";
const TEAM: &str = "Shared/Team";
/// The longest command: RFC 7162 §4 asks for less than 8192 bytes with its end.
const LONGEST: usize = 8190;

const READ: FlagChanges = FlagChanges {
    seen: Some(true),
    starred: None,
    answered: None,
};
const UNREAD: FlagChanges = FlagChanges {
    seen: Some(false),
    ..READ
};
const STAR: FlagChanges = FlagChanges {
    seen: None,
    starred: Some(true),
    answered: None,
};

fn set(remote_id: impl Into<String>, changes: FlagChanges) -> Action {
    Action::SetFlags {
        remote_id: remote_id.into(),
        changes,
    }
}

fn read(path: &str, uidvalidity: u32, uids: impl IntoIterator<Item = u32>) -> Vec<Action> {
    let id = |uid| format!("{path}/{uidvalidity}:{uid}");
    uids.into_iter().map(|uid| set(id(uid), READ)).collect()
}

/// Puts `count` emails in `path`.
pub(crate) fn fill(s: &mut Server, path: &str, count: u32) {
    for n in 1..=count {
        let raw = message(&format!("{n}.{path}@example.com"), "one");
        s.append(path, &raw, DAY1, &[]);
    }
}

fn seen(s: &mut Server, path: &str) -> Vec<u32> {
    let uids = s.uids(path);
    let has = |uid: &u32| s.flags_of(path, *uid).iter().any(|f| f == "\\Seen");
    uids.into_iter().filter(has).collect()
}

fn all_fine(results: &[Result<Applied>]) {
    let bad = results.iter().find(|r| **r != Ok(Applied::Unchanged));
    assert_eq!(bad, None);
}

pub(crate) async fn bulk(source: &ImapSource, actions: &[Action]) -> Vec<Result<Applied>> {
    let results = source.apply_all(actions, Priority::Bulk).await;
    assert_eq!(results.len(), actions.len());
    results
}

/// The commands after the sign-in. None of them is too long.
pub(crate) fn commands(s: &Server) -> Vec<String> {
    let work = ["SELECT", "EXAMINE", "UID", "LIST", "NAMESPACE"];
    let log = s.log.iter();
    let log = log.filter(|line| work.iter().any(|verb| line.starts_with(verb)));
    log.inspect(|line| assert!(line.len() + "a00001 \r\n".len() <= LONGEST))
        .cloned()
        .collect()
}

#[tokio::test]
async fn five_thousand_marks_take_few_commands() {
    let paths: Vec<String> = (0..20).map(|n| format!("Folder {n}")).collect();
    // The mailboxes, the emails in each, the step of the UIDs, and the most commands. A hold of
    // the connection takes 1,000 marks.
    for (mailboxes, each, step, most) in [(1, 5000, 1, 10), (1, 5000, 2, 10), (20, 250, 1, 48)] {
        let world = World::new(CONDSTORE).await;
        let mut actions = Vec::new();
        for (n, path) in (0..).zip(&paths[..mailboxes]) {
            let mut s = world.imap.lock();
            s.add_mailbox(path, &[], 200 + n);
            fill(&mut s, path, each * step);
            actions.extend(read(path, 200 + n, (1..=each).map(|uid| uid * step)));
        }
        let started = Instant::now();
        all_fine(&bulk(&world.source(), &actions).await);
        let took = started.elapsed();
        let mut s = world.imap.lock();
        let sent = commands(&s).len();
        println!("{mailboxes} mailboxes, step {step}: {sent} commands, {took:?}");
        assert!(sent <= most, "{sent} commands");
        for path in &paths[..mailboxes] {
            let marked: Vec<u32> = (1..=each).map(|uid| uid * step).collect();
            assert_eq!(seen(&mut s, path), marked);
        }
    }
}

#[tokio::test]
async fn a_long_set_goes_in_commands_that_fit() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        s.mailbox("INBOX").uidnext = 4_000_000_000;
        fill(&mut s, "INBOX", 2000);
    }
    let uids: Vec<u32> = (0..1000).map(|n| 4_000_000_000 + n * 2).collect();
    let actions = read("INBOX", 101, uids.iter().copied());
    all_fine(&bulk(&world.source(), &actions).await);
    let mut s = world.imap.lock();
    assert_eq!(commands(&s).len(), 3, "a SELECT and two parts");
    assert_eq!(seen(&mut s, "INBOX"), uids);
}

#[tokio::test]
async fn another_uidvalidity_changes_nothing_in_this_mailbox_only() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        for path in ["INBOX", "Archive", "Sent"] {
            fill(&mut s, path, 3);
        }
        s.mailbox("Archive").uidvalidity = 999;
    }
    let actions = [
        read("INBOX", 101, 1..=3),
        read("Archive", 102, 1..=3),
        read("Sent", 103, 1..=3),
    ]
    .concat();
    let source = world.source();
    let results = bulk(&source, &actions).await;
    all_fine(&[&results[..3], &results[6..]].concat());
    let alone = source.apply(&actions[3]).await;
    assert!(matches!(alone, Err(Error::NotFound(_))));
    assert_eq!(results[3..6], [alone.clone(), alone.clone(), alone]);
    let mut s = world.imap.lock();
    assert_eq!(seen(&mut s, "INBOX"), [1, 2, 3]);
    assert_eq!(seen(&mut s, "Archive"), [0; 0]);
    assert_eq!(seen(&mut s, "Sent"), [1, 2, 3]);
}

#[tokio::test]
async fn a_uid_and_a_mailbox_that_are_gone_answer_as_one_apply_does() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        fill(&mut s, "INBOX", 5);
        s.expunge("INBOX", 3);
    }
    let mut actions = read("INBOX", 101, 1..=5);
    actions.extend(read("Gone", 105, 1..=2));
    actions.push(set("no id", READ));
    let source = world.source();
    let results = bulk(&source, &actions).await;
    for (action, result) in actions.iter().zip(&results) {
        assert_eq!(source.apply(action).await, *result);
    }
    all_fine(&results[..5]);
    assert!(matches!(results[5], Err(Error::NotFound(_))));
    assert_eq!(seen(&mut world.imap.lock(), "INBOX"), [1, 2, 4, 5]);
}

#[tokio::test]
async fn a_mailbox_that_is_read_only_refuses_once() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        fill(&mut s, "Archive", 100);
        fill(&mut s, "Sent", 1);
        s.read_only.push("Archive".into());
    }
    let actions = [read("Archive", 102, 1..=100), read("Sent", 103, 1..=1)].concat();
    let results = bulk(&world.source(), &actions).await;
    let refused = |r: &Result<Applied>| matches!(r, Err(Error::Rejected(_)));
    assert!(results[..100].iter().all(refused));
    all_fine(&results[100..]);
    assert_eq!(commands(&world.imap.lock()).len(), 4);
}

/// Refuses each set that has this UID, as a server that cannot change one email.
fn refuse_uid(s: &mut Server, uid: u32, answer: &str) {
    s.refused_uids.push((uid, answer.into()));
}

#[tokio::test]
async fn one_refused_email_does_not_stop_the_others() {
    for answer in ["NO cannot change it", "BAD cannot change it"] {
        let world = World::new(PLAIN).await;
        {
            let mut s = world.imap.lock();
            fill(&mut s, "INBOX", 1000);
            refuse_uid(&mut s, 700, answer);
        }
        let source = world.source();
        let actions = read("INBOX", 101, 1..=1000);
        let results = bulk(&source, &actions).await;
        assert!(matches!(results[699], Err(Error::Rejected(_))));
        assert_eq!(results[699], source.apply(&actions[699]).await);
        all_fine(&[&results[..699], &results[700..]].concat());
        let mut s = world.imap.lock();
        assert_eq!(seen(&mut s, "INBOX").len(), 999);
        assert!(s.logged("UID STORE").len() <= 22);
    }
}

#[tokio::test]
async fn a_busy_mailbox_waits_and_the_others_go_on() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        for path in ["Archive", "INBOX", "Sent"] {
            fill(&mut s, path, 2);
        }
        s.refuse_mail("Archive", "STORE", "NO [UNAVAILABLE] later");
        s.refuse("INBOX", "NO [INUSE] later");
    }
    let actions = [
        read("Archive", 102, 1..=2),
        read("INBOX", 101, 1..=2),
        read("Sent", 103, 1..=2),
    ]
    .concat();
    let source = world.source();
    let results = bulk(&source, &actions).await;
    let busy = |r: &Result<Applied>| {
        let retry_after = None;
        matches!(r, Err(Error::Server { retry_after: r, .. }) if *r == retry_after)
    };
    assert!(results[..4].iter().all(busy), "{results:?}");
    all_fine(&results[4..]);

    {
        let mut s = world.imap.lock();
        assert_eq!(
            s.logged("UID STORE").len(),
            2,
            "a busy server gets no halves"
        );
        s.give_mail("Archive");
        s.open_again("INBOX");
    }
    all_fine(&bulk(&source, &actions).await);
}

/// The answers that end the work: the first mailbox keeps its marks, and the second try ends it.
#[tokio::test]
async fn a_cut_after_the_first_command_keeps_the_first_answers() {
    for answer in ["* BYE the server stops", "NO [THROTTLED] wait"] {
        let world = World::new(PLAIN).await;
        {
            let mut s = world.imap.lock();
            for path in ["Archive", "INBOX", "Sent"] {
                fill(&mut s, path, 3);
            }
            s.fail_after("UID STORE", 1, answer);
        }
        let actions = [
            read("Sent", 103, 1..=3),
            read("Archive", 102, 1..=3),
            read("INBOX", 101, 1..=3),
        ]
        .concat();
        let source = world.source();
        let results = bulk(&source, &actions).await;
        all_fine(&results[3..6]);
        let stopped = |r: &Result<Applied>| {
            matches!(
                r,
                Err(Error::Offline(_)
                    | Error::Server {
                        retry_after: Some(_),
                        ..
                    })
            )
        };
        assert!([&results[..3], &results[6..]].concat().iter().all(stopped));
        assert_eq!(world.imap.lock().logged("UID STORE").len(), 2);
        assert_eq!(seen(&mut world.imap.lock(), "Archive"), [1, 2, 3]);

        if answer.starts_with("NO") {
            // The next command waits a minute, as the server asked.
            continue;
        }
        let left = [&actions[..3], &actions[6..]].concat();
        all_fine(&bulk(&source, &left).await);
        for path in ["Archive", "INBOX", "Sent"] {
            assert_eq!(seen(&mut world.imap.lock(), path), [1, 2, 3]);
        }
    }
}

/// After the account's error nothing more goes out, also not for the next 1,000 marks or for an
/// action of another kind.
#[tokio::test]
async fn an_error_of_the_account_ends_every_part() {
    let world = World::new(PLAIN).await;
    {
        let mut s = world.imap.lock();
        fill(&mut s, "INBOX", 2500);
        s.fail_after("UID STORE", 1, "NO [THROTTLED] wait");
    }
    let mut actions = vec![Action::Trash {
        remote_id: "INBOX/101:1".into(),
    }];
    actions.extend(read("INBOX", 101, 1..=2500));
    let results = bulk(&world.source(), &actions).await;
    assert!(results[0].is_err());
    all_fine(&results[1..=1000]);
    assert!(results[1001..].iter().all(|r| *r == results[0]));
    let mut s = world.imap.lock();
    assert_eq!(s.logged("UID STORE").len(), 2);
    assert_eq!(s.uids("INBOX").len(), 2500);
}

#[tokio::test]
async fn a_flag_of_another_program_stays() {
    let world = World::new(CONDSTORE).await;
    fill(&mut world.imap.lock(), "INBOX", 3);
    let (release, wait) = tokio::sync::oneshot::channel();
    world.imap.lock().pause = Some(("UID STORE".into(), wait));
    let source = world.source();
    let actions = read("INBOX", 101, 1..=3);
    let other = async {
        while world.imap.lock().pause.is_some() {
            tokio::task::yield_now().await;
        }
        world.imap.lock().set_flags("INBOX", 2, &["\\Flagged"]);
        release.send(()).unwrap();
    };
    let (results, ()) = tokio::join!(bulk(&source, &actions), other);
    all_fine(&results);
    let flags = world.imap.lock().flags_of("INBOX", 2);
    assert_eq!(flags, ["\\Flagged", "\\Seen"]);
}

/// INBOX, Projects and a folder of a team, each with a copy of `count` emails, after a sync.
async fn copies(count: u32) -> (World, Vec<String>) {
    let world = World::new(CONDSTORE).await;
    let mut s = world.imap.lock();
    s.capabilities.push("NAMESPACE".into());
    s.namespace = r#"(("" "/")) NIL (("Shared/" "/"))"#.into();
    s.add_mailbox("Projects", &[], 105);
    s.add_mailbox(TEAM, &[], 106);
    // The UIDs of a copy are not those of the email.
    fill(&mut s, "Projects", 7);
    fill(&mut s, "INBOX", count);
    for uid in 1..=count {
        s.copy("INBOX", uid, "Projects");
        s.copy("INBOX", uid, TEAM);
    }
    drop(s);
    let ids = (1..=count).map(|uid| format!("INBOX/101:{uid}")).collect();
    (world, ids)
}

#[tokio::test]
async fn a_mark_goes_to_each_own_copy() {
    let (world, ids) = copies(300).await;
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 5000).await;
    world.imap.lock().log.clear();
    let actions: Vec<Action> = ids.iter().map(|id| set(id, READ)).collect();
    all_fine(&bulk(&source, &actions).await);
    {
        let mut s = world.imap.lock();
        assert_eq!(seen(&mut s, "INBOX").len(), 300);
        assert_eq!(seen(&mut s, "Projects"), (8..=307).collect::<Vec<_>>());
        assert_eq!(seen(&mut s, TEAM), [0; 0]);
        let sent = commands(&s);
        assert_eq!(sent.len(), 6, "no search: {sent:?}");
    }

    // The next sync says the same as the marks.
    let (calls, _) = sync_all(&source, Some(cursor), 5000).await;
    let flags = calls.concat();
    assert_eq!(flags.len(), 300);
    let read = |c: &Change| matches!(c, Change::Flags { flags, .. } if flags.seen);
    assert!(flags.iter().all(read), "{flags:?}");

    // One email alone, and back.
    let unread = set(&ids[4], UNREAD);
    assert_eq!(source.apply(&unread).await, Ok(Applied::Unchanged));
    let mut s = world.imap.lock();
    assert!(!seen(&mut s, "INBOX").contains(&5));
    assert!(!seen(&mut s, "Projects").contains(&12));
}

/// A copy in the other folder can be the one with the name of the email.
#[tokio::test]
async fn a_shared_copy_that_names_the_email_and_the_own_one_get_the_mark() {
    let (world, _) = copies(0).await;
    let source = world.source();
    let raw = message("team@example.com", "team");
    world.imap.lock().append(TEAM, &raw, DAY1, &[]);
    let (_, cursor) = sync_all(&source, None, 50).await;
    world.imap.lock().copy(TEAM, 1, "INBOX");
    sync_all(&source, Some(cursor), 50).await;
    all_fine(&bulk(&source, &read(TEAM, 106, 1..=1)).await);
    let mut s = world.imap.lock();
    assert_eq!(seen(&mut s, TEAM), [1]);
    assert_eq!(seen(&mut s, "INBOX"), [1]);
}

#[tokio::test]
async fn a_copy_that_refuses_does_not_make_the_mark_fail() {
    for refuse in [
        (|s| s.refuse("Projects", "NO [NOPERM] closed")) as fn(&mut Server),
        |s| s.refuse_mail("Projects", "STORE", "NO [NOPERM] no right"),
        |s| s.refuse_mail("Projects", "STORE", "NO [UNAVAILABLE] later"),
        |s| s.read_only.push("Projects".into()),
        |s| s.mailbox("Projects").uidvalidity = 999,
    ] {
        let (world, ids) = copies(4).await;
        let source = world.source();
        sync_all(&source, None, 50).await;
        refuse(&mut world.imap.lock());
        let actions: Vec<Action> = ids.iter().map(|id| set(id, READ)).collect();
        all_fine(&bulk(&source, &actions).await);
        let mut s = world.imap.lock();
        assert_eq!(seen(&mut s, "INBOX").len(), 4);
        assert_eq!(seen(&mut s, "Projects"), [0; 0]);
    }
}

/// The connection ends between an email and its copy: the queue has to send the mark again.
#[tokio::test]
async fn a_cut_before_the_copies_is_no_success() {
    // The marks go to Archive, INBOX, Sent, and then to the copies in Projects.
    for (cut, sent) in [(2, false), (3, true)] {
        let (world, ids) = copies(4).await;
        let source = world.source();
        sync_all(&source, None, 50).await;
        {
            let mut s = world.imap.lock();
            fill(&mut s, "Archive", 1);
            fill(&mut s, "Sent", 1);
            s.fail_after("UID STORE", cut, "* BYE stop");
        }
        let mut actions: Vec<Action> = ids.iter().map(|id| set(id, READ)).collect();
        actions.extend(read("Archive", 102, 1..=1));
        actions.extend(read("Sent", 103, 1..=1));
        let results = bulk(&source, &actions).await;
        let stopped = |r: &Result<Applied>| matches!(r, Err(Error::Offline(_)));
        assert!(results[..4].iter().all(stopped), "{results:?}");
        all_fine(&results[4..5]);
        assert_eq!(results[5].is_ok(), sent);
        all_fine(&bulk(&source, &actions).await);
        assert_eq!(seen(&mut world.imap.lock(), "Projects"), [8, 9, 10, 11]);
    }
}

/// The first marks after a start go out before a sync knows the copies.
#[tokio::test]
async fn a_mark_before_the_first_sync_reaches_the_copies_with_it() {
    let (world, ids) = copies(20).await;
    let (_, cursor) = sync_all(&world.source(), None, 50).await;

    let source = world.source();
    world.imap.lock().log.clear();
    let read: Vec<Action> = ids.iter().map(|id| set(id, READ)).collect();
    all_fine(&bulk(&source, &read).await);
    all_fine(&bulk(&source, &[set(&ids[0], STAR), set(&ids[1], UNREAD)]).await);
    assert_eq!(seen(&mut world.imap.lock(), "Projects"), [0; 0]);

    // The sync works although the connection ends at the copies, and the next one marks them.
    world.imap.lock().fail_next("UID STORE", "* BYE stop");
    let (_, cursor) = sync_all(&source, Some(cursor), 50).await;
    assert_eq!(seen(&mut world.imap.lock(), "Projects"), [0; 0]);
    // This mark comes after the ones that wait.
    all_fine(&bulk(&source, &[set(&ids[2], UNREAD)]).await);
    sync_all(&source, Some(cursor), 50).await;
    {
        let mut s = world.imap.lock();
        let copies: Vec<u32> = [8].into_iter().chain(11..=27).collect();
        assert_eq!(seen(&mut s, "Projects"), copies);
        assert_eq!(s.flags_of("Projects", 8), ["\\Flagged", "\\Seen"]);
        assert_eq!(seen(&mut s, TEAM), [0; 0]);
    }
    all_fine(&bulk(&source, &[set(&ids[2], READ)]).await);
    assert!(seen(&mut world.imap.lock(), "Projects").contains(&10));
}

/// After a large move and the next sync, a mark reaches the copies at their new places.
#[tokio::test]
async fn a_mark_after_a_large_move_reaches_each_copy() {
    let (world, ids) = copies(300).await;
    let extra = ["UIDPLUS", "MOVE"].map(String::from);
    world.imap.lock().capabilities.extend(extra);
    let source = world.source();
    let (_, cursor) = sync_all(&source, None, 5000).await;
    let archive = |id: &String| Action::Move {
        remote_id: id.clone(),
        add: vec!["Archive".into()],
        remove: vec!["INBOX".into()],
    };
    let moved = bulk(&source, &ids.iter().map(archive).collect::<Vec<_>>()).await;
    assert!(moved.iter().all(Result::is_ok), "{moved:?}");
    sync_all(&source, Some(cursor), 5000).await;
    // The Message has the name of the copy that did not move.
    all_fine(&bulk(&source, &read("Projects", 105, 8..=307)).await);
    let mut s = world.imap.lock();
    assert!(s.uids("INBOX").is_empty());
    assert_eq!(seen(&mut s, "Archive").len(), 300);
    assert_eq!(seen(&mut s, "Projects"), (8..=307).collect::<Vec<_>>());
    assert_eq!(seen(&mut s, TEAM), [0; 0]);
}

/// Emails that only an opened folder brought: its answer has the copies too.
#[tokio::test]
async fn a_folder_page_knows_the_copies() {
    let (world, _) = copies(5).await;
    let source = world.source().with_window(1);
    let (_, account) = sync_all(&source, None, 50).await;
    let mut account = Some(account);
    for path in ["INBOX", "Projects"] {
        let page = source.folder_page_with_state(path, None, 50, account.as_ref());
        account = page.await.unwrap().1;
    }
    all_fine(&bulk(&source, &read("INBOX", 101, 1..=5)).await);
    let mut s = world.imap.lock();
    assert_eq!(seen(&mut s, "Projects"), [8, 9, 10, 11, 12]);
}

const FIRST: u64 = 1_800_000_000_000_000_000;

/// Gmail with `count` emails: each 10th in Spam, each 10th in Trash, the others with labels.
async fn gmail(count: u64, hidden: &[&str]) -> (FakeImap, ImapSource) {
    let tls = localhost();
    let imap = gmail_imap::start(&tls, hidden).await;
    for n in 0..count {
        let labels: &[&str] = match n % 10 {
            0 => &[SPAM],
            1 => &[TRASH],
            _ => &[INBOX, WORK],
        };
        let raw = message(&format!("{n}@example.com"), "one");
        gmail_imap::add(&mut imap.lock(), FIRST + n, FIRST + n, &raw, &[], labels);
    }
    let settings = settings((imap.address, Mode::Tls), (closed_port(), Mode::Tls));
    let source = source(settings, password(PASSWORD), &tls).with_gmail_extensions();
    (imap, source)
}

fn gmail_marks(count: u64) -> Vec<Action> {
    let id = |n| format!("gm:{}", FIRST + n);
    (0..count).map(|n| set(id(n), READ)).collect()
}

#[tokio::test]
async fn gmail_marks_go_to_all_mail_spam_and_trash() {
    let (imap, source) = gmail(1000, &[]).await;
    let started = Instant::now();
    all_fine(&bulk(&source, &gmail_marks(1000)).await);
    let took = started.elapsed();
    let mut s = imap.lock();
    let sent = commands(&s).len();
    println!("Gmail: {sent} commands, {took:?}");
    assert!(sent <= 36, "{sent} commands");
    assert_eq!(s.logged("UID STORE").len(), 3);
    for (path, count) in [(ALL, 800), (SPAM, 100), (TRASH, 100)] {
        assert_eq!(seen(&mut s, path).len(), count, "{path}");
    }
}

#[tokio::test]
async fn gmail_answers_for_an_email_that_is_not_found() {
    let marks = gmail_marks(21);
    // The last one is not at the server.
    let (_imap, source) = gmail(20, &[]).await;
    let results = bulk(&source, &marks).await;
    all_fine(&results[..20]);
    assert!(matches!(results[20], Err(Error::NotFound(_))));
    assert_eq!(source.apply(&marks[20]).await, results[20]);

    // Spam does not open: these emails can be there.
    let (imap, source) = gmail(20, &[]).await;
    imap.lock().refuse(SPAM, "NO closed");
    let results = bulk(&source, &marks).await;
    for (n, result) in results.iter().enumerate() {
        let lost = matches!(
            result,
            Err(Error::Server {
                retry_after: None,
                ..
            })
        );
        assert_eq!(lost, n % 10 == 0, "{n}: {result:?}");
        assert_eq!(source.apply(&marks[n]).await, *result);
    }

    // All Mail is hidden from IMAP: the labels have the emails.
    let (imap, source) = gmail(20, &[ALL]).await;
    all_fine(&bulk(&source, &marks[..20]).await);
    assert_eq!(seen(&mut imap.lock(), INBOX).len(), 16);
}

/// The flags of every message.
fn state(world: &World) -> Vec<(String, u32, Vec<String>)> {
    let s = world.imap.lock();
    let of = |m: &hyperbox_conformance::imap::Mailbox| {
        let flags = |uid, flags: &std::collections::BTreeSet<String>| {
            (m.path.clone(), uid, flags.iter().cloned().collect())
        };
        let messages = m.messages.iter().map(|m| flags(m.uid, &m.flags));
        messages.collect::<Vec<_>>()
    };
    s.mailboxes.iter().flat_map(of).collect()
}

#[tokio::test]
async fn many_random_marks_end_as_one_after_the_other() {
    let mut random = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = |below: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % below
    };
    for _ in 0..10 {
        let (one, ids) = copies(40).await;
        let (many, _) = copies(40).await;
        let mut lost = Vec::new();
        for _ in 0..next(4) {
            lost.push(1 + next(40) as u32);
        }
        let sources = [one.source(), many.source()];
        for (world, source) in [&one, &many].into_iter().zip(&sources) {
            sync_all(source, None, 500).await;
            let mut s = world.imap.lock();
            for uid in &lost {
                if s.uids("INBOX").contains(uid) {
                    s.expunge("INBOX", *uid);
                }
            }
            refuse_uid(&mut s, 17, "NO not this one");
        }
        let mut flag = || [None, Some(true), Some(false)][next(3) as usize];
        let actions: Vec<Action> = (ids.iter())
            .map(|id| {
                let (seen, starred, answered) = (flag(), flag(), flag());
                let changes = FlagChanges {
                    seen,
                    starred,
                    answered,
                };
                set(id, changes)
            })
            .collect();
        let mut alone = Vec::new();
        for action in &actions {
            alone.push(sources[0].apply(action).await);
        }
        assert_eq!(bulk(&sources[1], &actions).await, alone);
        assert_eq!(state(&one), state(&many));
    }
}
