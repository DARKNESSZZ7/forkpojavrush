//! `apply_all` with permanent deletes: few commands for many emails, the same answer for each email
//! as alone, and no email goes that the person did not choose.

use std::collections::BTreeSet;

use hyperbox_conformance::gmail_imap::{self, ALL, INBOX, SPAM, TRASH, WORK};
use hyperbox_conformance::imap::{FakeImap, PASSWORD, Server};
use hyperbox_conformance::servers::{Mode, closed_port, message, password, settings, source};
use hyperbox_conformance::tls::localhost;
use hyperbox_core::contract::source::{Action, Applied, MailSource};
use hyperbox_core::contract::{Error, Result};
use hyperbox_imap::ImapSource;

use crate::imap::{PLAIN, QRESYNC, World};
use crate::marks::{DAY1, bulk, commands, fill};

/// The most cuts in a row before a test gives up.
const TRIES: usize = 8;

fn forever(remote_id: impl Into<String>) -> Action {
    Action::Delete {
        remote_id: remote_id.into(),
    }
}

fn in_trash(uids: impl IntoIterator<Item = u32>) -> Vec<Action> {
    let uids = uids.into_iter();
    uids.map(|uid| forever(format!("Trash/104:{uid}")))
        .collect()
}

async fn world(capabilities: &[&str]) -> World {
    let world = World::new(capabilities).await;
    world.imap.lock().add_mailbox("Spam", &["\\Junk"], 105);
    world
}

/// Every message on the server, as `<mailbox>:<UID>`, with ` marked` when it waits for an expunge.
fn left(s: &Server) -> Vec<String> {
    let messages = s.mailboxes.iter().flat_map(|mailbox| {
        mailbox.messages.iter().map(|m| {
            let marked = if m.flags.contains("\\Deleted") {
                " marked"
            } else {
                ""
            };
            format!("{}:{}{marked}", mailbox.path, m.uid)
        })
    });
    messages.collect()
}

/// Deletes as the engine does: those that stopped go again.
async fn finish(source: &ImapSource, actions: &[Action]) -> Vec<Result<Applied>> {
    let stopped = |r: &Result<Applied>| matches!(r, Err(Error::Offline(_) | Error::Server { .. }));
    let mut results = bulk(source, actions).await;
    for _ in 0..TRIES {
        let open: Vec<usize> = (0..actions.len())
            .filter(|&i| stopped(&results[i]))
            .collect();
        if open.is_empty() {
            return results;
        }
        let again: Vec<Action> = open.iter().map(|&i| actions[i].clone()).collect();
        for (i, result) in open.into_iter().zip(bulk(source, &again).await) {
            results[i] = result;
        }
    }
    panic!("the deletes do not end");
}

#[tokio::test]
async fn five_thousand_deletes_take_few_commands() {
    // In a large trash, searches find the copies.
    for (count, step, most) in [(5000, 1, 50), (1000, 9, 80)] {
        let world = world(PLAIN).await;
        fill(&mut world.imap.lock(), "Trash", count * step);
        let chosen: Vec<u32> = (1..=count).map(|n| n * step).collect();
        let results = bulk(&world.source(), &in_trash(chosen)).await;
        assert!(results.iter().all(|r| *r == Ok(Applied::Gone)));
        let s = world.imap.lock();
        assert_eq!(left(&s).len(), (count * (step - 1)) as usize);
        let sent = commands(&s).len();
        println!("{count} deletes of {step} times as many: {sent} commands");
        assert!(sent <= most, "{sent} commands");
    }
}

/// A Trash with every kind of email, and the ids that the person chose.
fn mixed(s: &mut Server) -> Vec<Action> {
    fill(s, "Trash", 40);
    fill(s, "INBOX", 3);
    fill(s, "Spam", 3);
    // Copies in another folder, in Spam, and two in the trash.
    s.copy("Trash", 1, "INBOX");
    s.copy("Trash", 2, "Spam");
    s.copy("Trash", 3, "Trash");
    // Named by a copy in another folder.
    let named = s.copy("Trash", 4, "Archive");
    let only = s.append("Archive", &message("only@example.com", "only"), DAY1, &[]);
    // Without a Message-ID: two that are alike.
    let bare = "From: Omar <omar@example.com>\nSubject: one\n\none body\n";
    let bare = [
        s.append("Trash", bare, DAY1, &[]),
        s.append("Trash", bare, DAY1, &[]),
    ];
    // One left the trash, and one was deleted before.
    s.copy("Trash", 5, "INBOX");
    s.expunge("Trash", 5);
    s.expunge("Trash", 6);
    // Another app marked this one, which nobody chose.
    s.set_flags("Trash", 30, &["\\Deleted"]);
    // The server keeps this one.
    s.refused_uids = vec![(10, "NO not this one".into())];

    let mut chosen = in_trash((1..=12).filter(|uid| *uid != 4));
    chosen.extend(in_trash([bare[0]]));
    chosen.extend([
        forever(format!("Archive/102:{named}")),
        forever(format!("Archive/102:{only}")),
        forever("Spam/105:1"),
        forever("Spam/99:2"),
        forever("No such folder/1:2"),
        forever("nonsense"),
    ]);
    chosen
}

#[tokio::test]
async fn each_email_gets_the_answer_that_it_gets_alone() {
    for capabilities in [PLAIN, QRESYNC] {
        let alone = world(capabilities).await;
        let actions = mixed(&mut alone.imap.lock());
        let source = alone.source();
        let mut expected = Vec::new();
        for action in &actions {
            expected.push(source.apply(action).await);
        }

        let together = world(capabilities).await;
        mixed(&mut together.imap.lock());
        let results = bulk(&together.source(), &actions).await;
        assert_eq!(results, expected);
        assert_eq!(left(&together.imap.lock()), left(&alone.imap.lock()));

        let count = |wanted: &Result<Applied>| expected.iter().filter(|r| *r == wanted).count();
        assert_eq!(count(&Ok(Applied::Gone)), 10);
        assert_eq!(count(&Ok(Applied::Unchanged)), 2);
        assert_eq!(count(&Ok(Applied::Unknown)), 5);
        assert!(matches!(expected[8], Err(Error::Rejected(_))));
    }
}

#[tokio::test]
async fn a_cut_at_any_step_takes_only_the_chosen_emails() {
    const COUNT: u32 = 40;
    for step in [
        "LIST",
        "SELECT Trash",
        "SELECT Spam",
        "UID FETCH",
        "UID SEARCH",
        "UID STORE",
        "UID EXPUNGE",
    ] {
        for skip in 0..2 {
            // Before the command, in the middle of its answer, and after it ran without an answer.
            for cut in [None, Some(0), Some(30)] {
                let world = world(PLAIN).await;
                {
                    let mut s = world.imap.lock();
                    fill(&mut s, "Trash", COUNT);
                    for uid in 1..=COUNT {
                        s.copy("Trash", uid, if uid % 2 == 0 { "Spam" } else { "INBOX" });
                    }
                    match cut {
                        None => s.fail_after(step, skip, "* BYE"),
                        Some(_) if skip > 0 => continue,
                        Some(bytes) => s.cut_next(step, bytes),
                    }
                }
                let case = format!("{step} {skip} {cut:?}");
                let chosen = in_trash(1..=COUNT / 2);
                let results = finish(&world.source(), &chosen).await;
                // `Unknown`: it went and nobody heard it.
                assert!(
                    (results.iter()).all(|r| matches!(r, Ok(Applied::Gone | Applied::Unknown))),
                    "{case}"
                );
                let mut s = world.imap.lock();
                assert_eq!(
                    s.uids("Trash"),
                    (COUNT / 2 + 1..=COUNT).collect::<Vec<_>>(),
                    "{case}"
                );
                assert_eq!(s.uids("INBOX").len(), COUNT as usize / 2, "{case}");
                assert_eq!(s.uids("Spam").len(), COUNT as usize / 4, "{case}");
                assert!(!left(&s).iter().any(|m| m.ends_with("marked")), "{case}");
            }
        }
    }
}

#[tokio::test]
async fn a_server_that_is_busy_gets_the_rest_later() {
    for answer in ["NO [LIMIT] slow down", "NO [SERVERBUG] broken"] {
        for step in ["UID STORE", "UID EXPUNGE"] {
            // Two command lines, and the second one gets the answer.
            let world = world(PLAIN).await;
            fill(&mut world.imap.lock(), "Trash", 4000);
            let chosen: Vec<u32> = (1..=2000).map(|n| n * 2).collect();
            world.imap.lock().fail_after(step, 1, answer);
            let source = world.source();
            let results = bulk(&source, &in_trash(chosen.iter().copied())).await;
            let failed = results.iter().filter(|r| r.is_err()).count();
            assert!(
                (results.iter().flatten()).all(|applied| *applied == Applied::Gone),
                "{answer} {step}"
            );
            assert!((1..2000).contains(&failed), "{failed} {answer} {step}");
            {
                let s = world.imap.lock();
                let left = left(&s);
                assert_eq!(left.len(), 2000 + failed, "{answer} {step}");
                assert!(!left.iter().any(|m| m.ends_with("marked")));
            }
            let results = finish(&source, &in_trash(chosen)).await;
            assert!(results.iter().all(|r| r.is_ok()));
            assert_eq!(left(&world.imap.lock()).len(), 2000);
        }
    }
}

#[tokio::test]
async fn what_other_apps_do_meanwhile_stays() {
    // The copies of a few emails are searched, those of many are read.
    for (count, step) in [
        (30, "SELECT TRASH"),
        (30, "UID FETCH"),
        (15, "UID SEARCH"),
        (30, "SELECT SPAM"),
        (15, "UID STORE"),
        (30, "UID STORE"),
        (30, "UID EXPUNGE"),
    ] {
        let world = world(PLAIN).await;
        {
            let mut s = world.imap.lock();
            fill(&mut s, "Trash", count);
            s.before = Some((
                step.into(),
                Box::new(|s: &mut Server| {
                    // New mail in the trash, one email leaves it, and another one goes for good.
                    s.append("Trash", &message("new@example.com", "new"), DAY1, &[]);
                    s.copy("Trash", 7, "INBOX");
                    s.expunge("Trash", 7);
                    s.expunge("Trash", 8);
                }),
            ));
        }
        let results = bulk(&world.source(), &in_trash(1..=count)).await;
        assert!(world.imap.lock().before.is_none(), "{step}");
        for (uid, result) in (1..).zip(&results) {
            match uid {
                7 | 8 => assert!(
                    matches!(result, Ok(Applied::Gone | Applied::Unknown)),
                    "{step} {result:?}"
                ),
                _ => assert_eq!(*result, Ok(Applied::Gone), "{step} {uid}"),
            }
        }
        // The mark is on the email already: a copy that another app makes now has it too, as after
        // a single delete.
        let moved = match step {
            "UID EXPUNGE" => "INBOX:1 marked",
            _ => "INBOX:1",
        };
        assert_eq!(
            left(&world.imap.lock()),
            [moved, &format!("Trash:{}", count + 1)],
            "{step}"
        );
    }
}

/// Dovecot answers OK and does nothing when the person has no right to delete in the folder.
#[tokio::test]
async fn a_folder_that_keeps_its_mail_answers_after_a_few_commands() {
    for answer in ["NO [NOPERM] no", "OK nothing expunged"] {
        let world = world(PLAIN).await;
        {
            let mut s = world.imap.lock();
            fill(&mut s, "Trash", 1000);
            s.fail_next("UID EXPUNGE", answer);
        }
        let results = bulk(&world.source(), &in_trash(1..=1000)).await;
        assert!(
            (results.iter()).all(|r| matches!(r, Err(Error::Rejected(_)))),
            "{answer}"
        );
        let s = world.imap.lock();
        let left = left(&s);
        assert_eq!(left.len(), 1000);
        assert!(!left.iter().any(|m| m.ends_with("marked")), "{answer}");
        assert!(commands(&s).len() < 20, "{}", commands(&s).len());
    }
}

async fn gmail(hidden: &[&str]) -> (FakeImap, ImapSource) {
    let tls = localhost();
    let imap = gmail_imap::start(&tls, hidden).await;
    let settings = settings((imap.address, Mode::Tls), (closed_port(), Mode::Tls));
    let source = source(settings, password(PASSWORD), &tls).with_gmail_extensions();
    (imap, source)
}

fn add(s: &mut Server, id: u64, labels: &[&str]) {
    let raw = message(&format!("{id}@example.com"), "one");
    gmail_imap::add(s, id, id, &raw, &[], labels);
}

#[tokio::test]
async fn gmail_deletes_take_few_commands_and_only_mail_in_the_bins() {
    for hidden in [&[][..], &[ALL]] {
        let (imap, source) = gmail(hidden).await;
        let (trash, spam, out) = (1..=800, 801..=900, 901..=950);
        {
            let mut s = imap.lock();
            for id in trash.clone().chain(2001..=2010) {
                add(&mut s, id, &[TRASH]);
            }
            for id in spam.clone() {
                add(&mut s, id, &[SPAM]);
            }
            for id in out.clone() {
                add(&mut s, id, &[INBOX, WORK]);
            }
        }
        // The last ones are on no server.
        let chosen: Vec<u64> = (1..=1000).collect();
        let actions: Vec<Action> = chosen
            .iter()
            .map(|id| forever(format!("gm:{id}")))
            .collect();
        let results = bulk(&source, &actions).await;
        for (id, result) in chosen.iter().zip(&results) {
            // Without All Mail nobody can say that an email is gone.
            let expected = match out.contains(id) || (*id > 950 && !hidden.is_empty()) {
                true => Applied::Unchanged,
                false => Applied::Gone,
            };
            assert_eq!(*result, Ok(expected), "{id} {hidden:?}");
        }
        let s = imap.lock();
        let stay: BTreeSet<u64> = s
            .mailboxes
            .iter()
            .flat_map(|m| m.messages.iter().filter_map(|m| m.gmail.as_ref()))
            .map(|gmail| gmail.id)
            .collect();
        assert_eq!(stay, out.chain(2001..=2010).collect::<BTreeSet<_>>());
        let sent = commands(&s).len();
        println!("1000 deletes in Gmail without {hidden:?}: {sent} commands");
        if hidden.is_empty() {
            assert!(sent <= 70, "{sent} commands");
        }
    }
}
