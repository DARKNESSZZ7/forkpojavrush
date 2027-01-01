//! Answers that come after a change was done, with the state from before it. One lock lets no read
//! and no change run together today, so these tests work below the engine.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use hyperbox_conformance::engine::{fastmail_account, gmail_account, outlook_account};
use hyperbox_conformance::mail::{Ids, Script, gmail_folders, target};
use hyperbox_core::contract::model::Account;
use hyperbox_core::contract::source::{Applied, RemoteFolder};

use super::*;
use crate::edits::{AfterMove, Projection, Resolution};
use crate::jobs::Queued;

const NOW: i64 = i64::MAX / 2;

fn on(account: &Account, folders: &[RemoteFolder]) -> World {
    let dir = tempfile::tempdir().unwrap();
    let queue = Queue::open(&dir.path().join("q.sqlite3")).unwrap();
    let mut store = SqliteStore::in_memory().unwrap();
    let account = store.add_account(account).unwrap();
    let folders = store.set_folders(account, folders).unwrap();
    World {
        dir,
        s: State {
            store: Box::new(store),
            queue,
        },
        account,
        folders: folders.into_iter().map(|f| (f.remote_id, f.id)).collect(),
    }
}

fn outlook() -> World {
    on(&outlook_account(), &imap_folders())
}

fn star(id: &str, on: bool) -> Action {
    Action::SetFlags {
        remote_id: id.into(),
        changes: FlagChanges {
            starred: Some(on),
            ..FlagChanges::default()
        },
    }
}

fn read(id: &str) -> Action {
    Action::SetFlags {
        remote_id: id.into(),
        changes: FlagChanges {
            seen: Some(true),
            ..FlagChanges::default()
        },
    }
}

fn mv(id: &str, add: &[&str], remove: &[&str]) -> Action {
    let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
    Action::Move {
        remote_id: id.into(),
        add: names(add),
        remove: names(remove),
    }
}

fn starred() -> Flags {
    Flags {
        starred: true,
        ..Flags::default()
    }
}

fn copy(id: &str, n: u32, folders: &[&str], flags: Flags) -> Change {
    let mut change = new(n, folders, flags, None);
    if let Change::New(m) = &mut change {
        m.remote_id = id.into();
    }
    change
}

impl World {
    /// The person changes a stored Message.
    fn change(&mut self, action: Action) {
        let id = target(&action).to_owned();
        let store = self.s.store.as_mut();
        let meta = crate::local::by_remote_id(store, self.account, &id)
            .unwrap()
            .unwrap();
        let one = std::slice::from_ref(&action);
        let projection = match action {
            Action::SetFlags { .. } => Projection::Flags(delta::flags_after(meta.flags, one)),
            _ => {
                let places = delta::Places::new(&store.folders(self.account).unwrap(), false);
                let on = delta::folders_after(meta.folders.clone(), one, &places);
                Projection::Folders(on)
            }
        };
        self.s.queue.edit(store, &meta, action, projection).unwrap();
    }

    fn claim(&mut self) -> Option<Queued> {
        let mut jobs = self.s.queue.claim_group(self.account, NOW, 1).unwrap();
        jobs.pop()
    }

    fn settle(&mut self, job: &Queued, resolution: Resolution) {
        let store = self.s.store.as_mut();
        (self.s.queue)
            .settle_action(store, self.account, job, resolution)
            .unwrap();
    }

    /// The server does the next job in place.
    fn done(&mut self) {
        let job = self.claim().unwrap();
        self.settle(&job, Resolution::Accepted(None));
    }

    /// The person deletes a Message in the trash for good.
    fn delete(&mut self, id: &str) {
        let meta = crate::local::by_remote_id(self.s.store.as_ref(), self.account, id);
        let id = meta.unwrap().unwrap().id;
        let State { store, queue } = &mut self.s;
        let deleted = queue
            .delete_forever(store.as_mut(), &[id], &[], None)
            .unwrap();
        assert!(deleted.error.is_none());
    }

    fn asked(&self) -> Asked {
        self.s.queue.asked().unwrap()
    }

    fn start(&self) -> i64 {
        self.s.queue.last_finished().unwrap()
    }

    /// An answer to a request of now.
    fn save_now(&mut self, changes: Vec<Change>) {
        let asked = self.asked();
        self.save_asked(changes, asked);
    }

    fn save_asked(&mut self, changes: Vec<Change>, asked: Asked) {
        let page = parse_page(self.account, changes, &self.folders, Read::Head, 0);
        save(&mut self.s, self.account, page, asked, None, false, false).unwrap();
    }

    fn restart(&mut self) {
        self.s.queue = Queue::open(&self.dir.path().join("q.sqlite3")).unwrap();
        self.recover();
    }

    fn recover(&mut self) {
        let State { store, queue } = &mut self.s;
        queue.recover_edit(store.as_mut()).unwrap();
        queue.recover_deletes(store.as_mut()).unwrap();
    }

    fn forget(&self, until: i64, unopened: &[FolderId]) {
        let mut from = Some(0);
        while let Some(id) = from {
            let next = (self.s.queue).forget_finished(self.account, id, until, unopened);
            from = next.unwrap();
        }
    }

    fn kept(&self) -> i64 {
        let count = "SELECT count(*) FROM finished";
        (self.s.queue.conn)
            .query_row(count, [], |r| r.get(0))
            .unwrap()
    }

    fn asks(&self) -> Vec<String> {
        self.s.queue.rechecks(self.account).unwrap()
    }
}

/// The two forms in which an answer gives the state of a Message.
fn forms(id: &str, n: u32, folders: &[&str], flags: Flags) -> [Vec<Change>; 2] {
    let remote_id = || id.to_owned();
    [
        vec![copy(id, n, folders, flags)],
        vec![
            Change::Flags {
                remote_id: remote_id(),
                flags,
            },
            Change::Folders {
                remote_id: remote_id(),
                folders: folders.iter().map(|f| f.to_string()).collect(),
            },
        ],
    ]
}

#[test]
fn an_answer_from_before_the_change_does_not_undo_it() {
    let cases = [
        (star("m1", true), (true, vec!["INBOX"])),
        (mv("m1", &["Archive"], &["INBOX"]), (false, vec!["Archive"])),
        (
            Action::Trash {
                remote_id: "m1".into(),
            },
            (false, vec!["Trash"]),
        ),
    ];
    for (change, after) in cases {
        for (form, restart, account) in [
            (0, false, outlook_account()),
            (1, false, outlook_account()),
            (0, true, outlook_account()),
            (1, true, outlook_account()),
            (0, true, fastmail_account()),
            (1, false, fastmail_account()),
        ] {
            let mut w = on(&account, &imap_folders());
            w.save(vec![inbox(1)]);
            let asked = w.asked();
            w.change(change.clone());
            w.done();
            if restart {
                w.restart();
            }
            let [email, words] = forms("m1", 1, &["INBOX"], Flags::default());
            w.save_asked(if form == 0 { email } else { words }, asked);
            assert_eq!(w.shown("m1"), Some(after.clone()), "{change:?} {form}");
            assert_eq!(w.asks(), ["m1"]);
        }
    }

    let mut w = outlook();
    w.save(vec![inbox(1)]);
    let asked = w.asked();
    w.change(read("m1"));
    w.done();
    w.save_asked(vec![inbox(1)], asked);
    let state = w.s.store.message_state(w.account, "m1").unwrap().unwrap();
    assert!(state.0.seen);
}

/// The app stops after the server did the change and before the queue noted it: the job runs again.
#[test]
fn a_stop_between_the_server_and_the_queue_shows_no_old_state() {
    let mut w = outlook();
    w.save(vec![inbox(1)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    let asked = w.asked();
    assert!(w.claim().is_some());
    w.restart();
    w.save_asked(vec![inbox(1)], asked);
    assert_eq!(w.shown("m1"), Some((false, vec!["Archive"])));
    w.done();
    w.save_asked(vec![inbox(1)], asked);
    assert_eq!(w.shown("m1"), Some((false, vec!["Archive"])));
}

/// The server did the move, another device moved the email back, and the queue does not know the
/// end of the move yet: only the server can tell what is right.
#[test]
fn an_answer_that_a_change_on_its_way_covers_is_asked_for_again() {
    for changes in forms("m1", 1, &["INBOX"], Flags::default()) {
        for change in [mv("m1", &["Archive"], &["INBOX"]), star("m1", true)] {
            let mut w = outlook();
            w.save(vec![inbox(1)]);
            w.change(change);
            w.save_now(changes.clone());
            assert!(w.asks().is_empty(), "the change still waits");
            let job = w.claim().unwrap();
            w.save_now(changes.clone());
            w.settle(&job, Resolution::Accepted(None));
            assert_eq!(w.asks(), ["m1"]);
            w.save_now(changes.clone());
            assert_eq!(w.shown("m1"), Some((false, vec!["INBOX"])));
            assert!(w.asks().is_empty());
        }
    }
}

#[test]
fn an_answer_from_after_the_change_wins() {
    let mut w = outlook();
    w.save(vec![inbox(1)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    w.done();
    let asked = w.asked();
    w.save_asked(vec![copy("m1", 1, &["INBOX"], starred())], asked);
    assert_eq!(w.shown("m1"), Some((true, vec!["INBOX"])));
    assert!(w.asks().is_empty());
}

#[test]
fn another_change_of_another_device_shows_beside_the_finished_one() {
    let mut w = on(&gmail_account(), &gmail_folders());
    w.save(vec![inbox(1)]);
    let asked = w.asked();
    w.change(mv("m1", &[], &["INBOX"]));
    w.done();
    w.save_asked(vec![copy("m1", 1, &["INBOX", "Label_1"], starred())], asked);
    assert_eq!(w.shown("m1"), Some((true, vec!["Label_1"])));
}

#[test]
fn a_waiting_change_goes_over_a_finished_one() {
    let mut w = outlook();
    w.save(vec![inbox(1)]);
    let asked = w.asked();
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    w.change(star("m1", true));
    w.done();
    w.done();
    // The Undo waits, then it is done.
    w.change(mv("m1", &["INBOX"], &["Archive"]));
    w.change(star("m1", false));
    for done in [false, true] {
        if done {
            w.done();
            w.done();
        }
        w.save_asked(vec![copy("m1", 1, &["INBOX"], starred())], asked);
        assert_eq!(w.shown("m1"), Some((false, vec!["INBOX"])), "{done}");
    }
}

#[test]
fn a_refused_change_leaves_nothing_and_keeps_the_finished_one_before_it() {
    let mut w = outlook();
    w.save(vec![inbox(1)]);
    let asked = w.asked();
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    w.done();
    w.change(star("m1", true));
    let job = w.claim().unwrap();
    // The old answer comes while the star is on its way.
    w.save_asked(vec![inbox(1)], asked);
    w.settle(&job, Resolution::Rejected { gone: false });
    assert_eq!(w.shown("m1"), Some((false, vec!["Archive"])));
    assert_eq!(w.kept(), 1);
}

#[test]
fn a_finished_permanent_delete_does_not_come_back() {
    for restart in [false, true] {
        let mut w = outlook();
        w.save(vec![copy("m1", 1, &["Trash"], Flags::default())]);
        let asked = w.asked();
        w.delete("m1");
        w.recover();
        let job = w.claim().unwrap();
        w.settle(&job, Resolution::Accepted(Some(AfterMove::Gone)));
        w.recover();
        assert_eq!(w.shown("m1"), None);
        if restart {
            w.restart();
        }
        w.save_asked(vec![copy("m1", 1, &["Trash"], Flags::default())], asked);
        assert_eq!(w.shown("m1"), None);
        // What the server names after it is there.
        let asked = w.asked();
        w.save_asked(vec![copy("m1", 1, &["Trash"], Flags::default())], asked);
        assert_eq!(w.shown("m1"), Some((false, vec!["Trash"])));
    }
}

/// Gmail keeps the id, so the queue only knows that the server did the delete.
#[test]
fn a_finished_permanent_delete_does_not_come_back_in_an_old_page() {
    let mut w = on(&gmail_account(), &gmail_folders());
    w.save(vec![copy("m1", 1, &["TRASH"], Flags::default())]);
    w.delete("m1");
    w.recover();
    w.done();
    w.recover();
    let mut asked = w.asked();
    asked.more = true;
    for changes in forms("m1", 1, &["TRASH"], Flags::default()) {
        w.save_asked(changes, asked);
        assert_eq!(w.shown("m1"), None);
    }
}

/// An Outlook email is in one Folder, so a finished move also takes it out of the Folder where
/// another device put it before.
#[test]
fn a_finished_move_gives_an_outlook_email_one_folder() {
    let mut w = outlook();
    w.save(vec![inbox(1)]);
    let asked = w.asked();
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    w.done();
    for changes in forms("m1", 1, &["Travel"], Flags::default()) {
        w.save_asked(changes, asked);
        assert_eq!(w.shown("m1"), Some((false, vec!["Archive"])));
    }
}

/// Folder after folder: the Message was not in the Archive yet, and not in the Inbox any more.
#[test]
fn a_look_that_missed_the_moving_message_does_not_delete_it() {
    let mut w = outlook();
    w.save(vec![inbox(1)]);
    let asked = w.asked();
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    w.done();
    let gone = || Change::Deleted {
        remote_id: "m1".into(),
    };
    w.save_asked(vec![gone()], asked);
    assert_eq!(w.shown("m1"), Some((false, vec!["Archive"])));
    assert!(w.s.queue.needs_reconciliation(w.account).unwrap());
    w.save_now(vec![gone()]);
    assert_eq!(w.shown("m1"), None);
}

#[test]
fn a_move_with_a_new_id_leaves_only_the_new_one() {
    let mut w = world();
    // Two copies of one email: the other one stays.
    w.save(vec![inbox(1), copy("t1", 1, &["Travel"], Flags::default())]);
    let asked = w.asked();
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    let job = w.claim().unwrap();
    let moved = AfterMove::Rename {
        new: "u1".into(),
        target: None,
    };
    w.settle(&job, Resolution::Accepted(Some(moved)));
    for changes in forms("m1", 1, &["INBOX"], Flags::default()) {
        w.save_asked(changes, asked);
        assert_eq!(w.shown("m1"), None);
    }
    w.save_asked(
        vec![
            copy("u1", 1, &["Archive"], starred()),
            copy("t1", 1, &["Travel"], Flags::default()),
        ],
        asked,
    );
    assert_eq!(w.shown("u1"), Some((true, vec!["Archive"])));
    assert_eq!(w.shown("t1"), Some((false, vec!["Travel"])));
}

#[test]
fn a_held_move_stays_with_and_without_its_new_id() {
    let mut w = world();
    w.save(vec![inbox(1)]);
    let asked = w.asked();
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    hold(&mut w, "Archive");
    w.change(star("m1", true));
    w.save_asked(vec![inbox(1)], asked);
    assert_eq!(w.shown("m1"), Some((true, vec!["Archive"])));
    // The person opens the Archive, and another device marked the email there.
    let markers = w.s.queue.markers(w.account).unwrap();
    w.save_now(vec![copy("u1", 1, &["Archive"], Flags::default())]);
    w.save_asked(vec![inbox(1)], asked);
    assert_eq!(w.shown("m1"), None);
    assert_eq!(w.shown("u1"), Some((true, vec!["Archive"])));
    assert!(w.claim().is_none(), "the end of the sync decides");
    // The run began before the person opened the Folder, and names no such email.
    let decided = decide_held(&mut w.s, w.account, &markers, &[], &[]).unwrap();
    assert_eq!(decided, (true, 0));
    let job = w.claim().unwrap();
    assert_eq!(job.job, Job::Apply(star("u1", true)));
}

/// The server gives no new id for the next move of the email.
fn hold(w: &mut World, folder: &str) {
    let job = w.claim().unwrap();
    let hold = AfterMove::Hold {
        header: job.header.clone(),
        folder: Some(folder.into()),
    };
    w.settle(&job, Resolution::Accepted(Some(hold)));
}

#[test]
fn a_page_that_names_a_moved_email_twice_gives_its_new_id() {
    let mut w = world();
    w.save(vec![inbox(1)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    hold(&mut w, "Archive");
    w.change(star("m1", true));
    let there = || copy("u1", 1, &["Archive"], Flags::default());
    w.save_now(vec![there(), there()]);
    assert_eq!(w.shown("m1"), None);
    assert_eq!(w.shown("u1"), Some((true, vec!["Archive"])));
}

/// After a move of a whole Folder that was cut off, thousands of emails wait for their new id. A
/// write to the disk for each of them keeps the store closed for the person.
#[test]
fn the_new_ids_of_held_emails_are_one_write_to_the_queue() {
    let writes = |emails: u32| {
        let mut w = world();
        w.save((1..=emails).map(inbox).collect());
        for n in 1..=emails {
            w.change(mv(&format!("m{n}"), &["Archive"], &["INBOX"]));
            hold(&mut w, "Archive");
            w.change(star(&format!("m{n}"), true));
        }
        let markers = w.s.queue.markers(w.account).unwrap();
        let commits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&commits);
        let hook = move || {
            counter.fetch_add(1, Ordering::Relaxed);
            false
        };
        w.s.queue.conn.commit_hook(Some(hook)).unwrap();
        let there = |n| copy(&format!("u{n}"), n, &["Archive"], Flags::default());
        w.save_now((1..=emails).map(there).collect());
        let decided = decide_held(&mut w.s, w.account, &markers, &[], &[]).unwrap();
        assert_eq!(decided, (true, 0));
        for n in 1..=emails {
            assert_eq!(w.shown(&format!("u{n}")), Some((true, vec!["Archive"])));
        }
        commits.load(Ordering::Relaxed)
    };
    // The page itself notes the server state and the Message-ID of each email.
    assert_eq!(writes(20) - 2 * 20, writes(2) - 2 * 2);
}

/// Another device moved the email away while its first move was held, and the person moved it
/// again. The changes that wait for the first id are not for the new one.
#[test]
fn only_the_email_in_the_list_takes_the_new_id() {
    let mut w = world();
    w.save(vec![inbox(1)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    hold(&mut w, "Archive");
    w.change(mv("m1", &["INBOX"], &["Archive"]));
    w.save_now(vec![
        Change::Deleted {
            remote_id: "m1".into(),
        },
        copy("u1", 1, &["Travel"], Flags::default()),
    ]);
    w.change(mv("u1", &["Archive"], &["Travel"]));
    hold(&mut w, "Archive");
    let markers = w.s.queue.markers(w.account).unwrap();
    let page = vec![copy("u2", 1, &["Archive"], Flags::default())];
    let found = w.save(page).found;
    assert_eq!(w.shown("u1"), None);
    assert_eq!(w.shown("u2"), Some((false, vec!["Archive"])));
    let decided = decide_held(&mut w.s, w.account, &markers, &found, &[]).unwrap();
    assert_eq!(decided, (true, 1), "the person hears of the first one");
    assert_eq!(w.shown("u2"), Some((false, vec!["Archive"])));
}

/// The first page reads the Folder of the other copy, the second one the Archive. The person takes
/// the archive back between them.
#[test]
fn an_undo_between_two_pages_keeps_an_email_with_a_copy_in_the_inbox() {
    let mut w = world();
    w.save(vec![copy("m1", 1, &["INBOX", "Travel"], Flags::default())]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    hold(&mut w, "Archive");
    w.change(star("m1", true));
    let markers = w.s.queue.markers(w.account).unwrap();
    let mut asked = w.asked();
    asked.more = true;
    let gone = Change::Deleted {
        remote_id: "m1".into(),
    };
    let first = vec![gone, copy("t1", 1, &["Travel"], Flags::default())];
    w.save_asked(first, asked);
    assert_eq!(w.shown("m1"), None);
    assert_eq!(w.shown("t1"), Some((true, vec!["Archive", "Travel"])));

    w.change(mv("t1", &["INBOX"], &["Archive"]));
    let second = || Change::Folders {
        remote_id: "t1".into(),
        folders: vec!["Archive".into(), "Travel".into()],
    };
    w.save_now(vec![second()]);
    assert!(w.asks().is_empty(), "the second page told");
    let back = Some((true, vec!["INBOX", "Travel"]));
    assert_eq!(w.shown("t1"), back);
    let decided = decide_held(&mut w.s, w.account, &markers, &[], &[]).unwrap();
    assert_eq!(decided, (true, 0));
    let star = w.claim().unwrap();
    assert_eq!(star.job, Job::Apply(self::star("t1", true)));
    w.settle(&star, Resolution::Accepted(None));
    let job = w.claim().unwrap();
    assert_eq!(job.job, Job::Apply(mv("t1", &["INBOX"], &["Archive"])));
    w.settle(&job, Resolution::Accepted(None));
    w.forget(w.start(), &[]);
    w.save_now(Vec::new());
    assert_eq!(w.shown("t1"), back);
}

/// The person changed the email after the page that names it, and the change is done. The end of
/// the sync does not put the state of the page back.
#[test]
fn the_end_of_the_sync_keeps_what_changed_after_the_page() {
    for finished in [false, true] {
        let mut w = world();
        w.save(vec![copy("m1", 1, &["INBOX", "Travel"], Flags::default())]);
        w.change(mv("m1", &["Archive"], &["INBOX"]));
        hold(&mut w, "Archive");
        w.change(star("m1", true));
        let markers = w.s.queue.markers(w.account).unwrap();
        // The row goes one page before its other copy comes.
        w.save_now(vec![Change::Deleted {
            remote_id: "m1".into(),
        }]);
        w.save_now(vec![copy("t1", 1, &["Travel"], Flags::default())]);
        let page = vec![copy("t1", 1, &["Archive", "Travel"], Flags::default())];
        let found = w.save(page).found;
        w.change(mv("t1", &["INBOX"], &["Archive"]));
        if finished {
            w.done();
        }
        let decided = decide_held(&mut w.s, w.account, &markers, &found, &[]).unwrap();
        assert_eq!(decided, (true, 0));
        let back = Some((true, vec!["INBOX", "Travel"]));
        assert_eq!(w.shown("t1"), back, "finished {finished}");
        // The stored state under the changes is right too.
        while let Some(job) = w.claim() {
            w.settle(&job, Resolution::Accepted(None));
        }
        w.forget(w.start(), &[]);
        w.save_now(Vec::new());
        assert_eq!(w.shown("t1"), back, "finished {finished}");
    }
}

/// With a second new copy nobody knows which one moved: the star goes, also in the list.
#[test]
fn a_second_copy_drops_the_held_star_of_the_first() {
    let mut w = world();
    w.save(vec![inbox(1)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    hold(&mut w, "Archive");
    w.change(star("m1", true));
    let markers = w.s.queue.markers(w.account).unwrap();
    let asked = w.asked();
    w.save_asked(vec![copy("u1", 1, &["Archive"], Flags::default())], asked);
    let other = copy("u2", 1, &["Archive"], Flags::default());
    let found = w.save(vec![other]).found;
    let decided = decide_held(&mut w.s, w.account, &markers, &found, &[]).unwrap();
    assert_eq!(decided, (false, 1));
    assert_eq!(w.shown("u1"), Some((false, vec!["Archive"])));
}

#[test]
fn two_new_copies_on_one_page_leave_the_email_as_it_is() {
    let mut w = world();
    w.save(vec![inbox(1)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    hold(&mut w, "Archive");
    w.change(star("m1", true));
    let there = |id| copy(id, 1, &["Archive"], Flags::default());
    w.save_now(vec![there("u1"), there("u2")]);
    assert_eq!(w.shown("m1"), Some((true, vec!["Archive"])));
    assert_eq!(w.shown("u1"), Some((false, vec!["Archive"])));
}

/// Another device copied the email before the page that names it only by that copy.
#[test]
fn a_copy_of_another_device_gives_the_new_id() {
    let mut w = world();
    w.save(vec![inbox(1)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    hold(&mut w, "Archive");
    // These cancel out, and the state under them stays.
    w.change(mv("m1", &["INBOX"], &["Archive"]));
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    w.save_now(vec![Change::Folders {
        remote_id: "m1".into(),
        folders: vec!["Archive".into(), "Travel".into()],
    }]);
    let gone = Change::Deleted {
        remote_id: "m1".into(),
    };
    w.save_now(vec![gone, copy("t1", 1, &["Travel"], Flags::default())]);
    assert_eq!(w.shown("t1"), Some((false, vec!["Archive", "Travel"])));
}

/// Another device moved the email after it got its new id, and no change of the person waits.
/// The end of the sync keeps the last state, also when a second copy came.
#[test]
fn the_end_of_the_sync_keeps_what_a_later_page_told() {
    for second in [false, true] {
        let mut w = world();
        w.save(vec![inbox(1)]);
        w.change(mv("m1", &["Archive"], &["INBOX"]));
        hold(&mut w, "Archive");
        let markers = w.s.queue.markers(w.account).unwrap();
        let there = |id| copy(id, 1, &["Archive"], Flags::default());
        let mut found = w.save(vec![there("u1")]).found;
        // These cancel out, and the state under them stays.
        w.change(mv("u1", &["INBOX"], &["Archive"]));
        w.change(mv("u1", &["Archive"], &["INBOX"]));
        w.save_now(vec![Change::Folders {
            remote_id: "u1".into(),
            folders: vec!["Travel".into()],
        }]);
        if second {
            found.extend(w.save(vec![there("u2")]).found);
        }
        let decided = decide_held(&mut w.s, w.account, &markers, &found, &[]).unwrap();
        assert_eq!(decided, (!second, 0));
        let told = Some((false, vec!["Travel"]));
        assert_eq!(w.shown("u1"), told, "second {second}");
    }
}

/// Each page of a sync has the finished changes on top. A page that agrees with them answers what
/// the sync had to ask, but only when its request was later than the change.
#[test]
fn a_later_page_that_agrees_answers_what_was_asked() {
    for (change, on, flags) in [
        (star("m1", true), "INBOX", starred()),
        (
            mv("m1", &["Archive"], &["INBOX"]),
            "Archive",
            Flags::default(),
        ),
    ] {
        for form in 0..2 {
            let mut w = world();
            w.save(vec![inbox(1)]);
            let old = w.asked();
            w.change(change.clone());
            w.done();
            w.save_asked(vec![inbox(1)], old);
            assert_eq!(w.asks(), ["m1"]);
            let page = || forms("m1", 1, &[on], flags)[form].clone();
            w.save_asked(page(), old);
            assert_eq!(w.asks(), ["m1"], "from before the change");
            let mut asked = w.asked();
            asked.more = true;
            w.save_asked(page(), asked);
            assert!(w.asks().is_empty(), "form {form}, {on}");
        }
    }
}

/// The list of the sweep was made before the change ended.
#[test]
fn a_sweep_keeps_what_a_finished_move_put_into_a_folder() {
    let mut w = outlook();
    w.save(vec![inbox(1), inbox(2)]);
    let listed = w.start();
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    w.done();
    let ids = ["m1".to_owned(), "m2".to_owned()];
    sweep_chunk(&mut w.s, w.account, &ids, &[], listed).unwrap();
    assert_eq!(w.shown("m1"), Some((false, vec!["Archive"])));
    assert_eq!(w.shown("m2"), None);
    let listed = w.start();
    sweep_chunk(&mut w.s, w.account, &ids, &[], listed).unwrap();
    assert_eq!(w.shown("m1"), None);
}

#[test]
fn only_a_later_sync_that_opened_the_folder_forgets_a_change() {
    let mut w = outlook();
    w.save(vec![inbox(1), inbox(2), inbox(3)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    w.done();
    let old = w.asked();
    w.change(star("m2", true));
    w.done();
    let began = w.start();
    w.save_asked(vec![inbox(2)], old);
    assert_eq!(w.asks(), ["m2"]);
    w.change(star("m3", true));
    w.done();
    w.forget(began, &[w.folders["Archive"]]);
    assert_eq!(w.kept(), 3, "closed, still to ask for, too new");
    w.forget(began, &[]);
    assert_eq!(w.kept(), 2);
    w.save_now(vec![copy("m2", 2, &["INBOX"], starred())]);
    w.forget(w.start(), &[]);
    assert_eq!(w.kept(), 0);
    // The numbers go on, also after a restart.
    w.restart();
    assert_eq!(w.start(), 3);
}

/// All Accounts wait for one step.
#[test]
fn finished_changes_go_in_steps() {
    let w = world();
    w.fill(Waiting::Finished, 2500);
    let step = |w: &World, from| {
        let next = (w.s.queue).forget_finished(w.account, from, 2400, &[]);
        next.unwrap()
    };
    assert_eq!((step(&w, 0), w.kept()), (Some(1000), 1500));
    assert_eq!((step(&w, 1000), w.kept()), (Some(2000), 500));
    assert_eq!((step(&w, 2000), w.kept()), (Some(2400), 100));
    assert_eq!(step(&w, 2400), None);
}

#[test]
fn the_oldest_finished_changes_go_at_the_limit() {
    let mut w = outlook();
    w.save(vec![inbox(1)]);
    w.change(star("m1", true));
    w.done();
    (w.s.queue.conn)
        .execute(
            "UPDATE sqlite_sequence SET seq = 100000 WHERE name = 'finished'",
            [],
        )
        .unwrap();
    w.change(star("m1", false));
    w.done();
    assert_eq!(w.kept(), 1);
}

/// A queue file from before the finished changes, with a held email and a waiting change.
#[test]
fn an_older_queue_file_keeps_its_changes_and_notes_the_next_ones() {
    let mut w = world();
    w.save(vec![inbox(1), inbox(2)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    hold(&mut w, "Archive");
    w.change(star("m2", true));
    let conn = &w.s.queue.conn;
    conn.execute_batch("DROP TABLE no_folder_in_trash; DROP TABLE folder_removals; DROP TABLE label_deletes; DROP TABLE label_delete_emails; DROP TABLE folder_moves; DROP TABLE folder_renames; DROP INDEX actions_by_change; ALTER TABLE actions DROP COLUMN change; DROP TABLE hidden_changes; DROP TABLE folder_changes; DROP TABLE folder_change_items; DROP TABLE finished; PRAGMA user_version = 19;")
        .unwrap();
    let old = "UPDATE actions SET job = replace(job, ',\"found\":false', '')";
    conn.execute(old, []).unwrap();
    let jobs = "SELECT count(*) FROM actions WHERE job LIKE '%found%'";
    let named: i64 = conn.query_row(jobs, [], |r| r.get(0)).unwrap();
    assert_eq!(named, 0);
    w.restart();
    assert_eq!(w.s.queue.markers(w.account).unwrap().len(), 1);
    assert_eq!((w.start(), w.kept()), (0, 0));
    let asked = w.asked();
    w.done();
    w.save_asked(vec![inbox(2)], asked);
    assert_eq!(w.shown("m2"), Some((true, vec!["INBOX"])));
    assert_eq!((w.start(), w.kept()), (1, 1));
}

/// A queue file from before the hidden folders, with two changes that wait.
#[test]
fn a_queue_file_without_the_hidden_folders_keeps_what_waits() {
    let mut w = world();
    w.save(vec![inbox(1), inbox(2)]);
    w.change(mv("m1", &["Archive"], &["INBOX"]));
    w.change(star("m2", true));
    let jobs = |w: &World| -> Vec<(i64, String, String)> {
        let conn = &w.s.queue.conn;
        let mut rows = conn
            .prepare("SELECT id, job, state FROM actions ORDER BY id")
            .unwrap();
        rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    let before = jobs(&w);
    assert_eq!(before.len(), 2);
    let conn = &w.s.queue.conn;
    conn.execute_batch("DROP TABLE no_folder_in_trash; DROP TABLE folder_removals; DROP TABLE label_deletes; DROP TABLE label_delete_emails; DROP TABLE folder_moves; DROP TABLE folder_renames; DROP INDEX actions_by_change; ALTER TABLE actions DROP COLUMN change; DROP TABLE hidden_changes; PRAGMA user_version = 21;")
        .unwrap();
    w.restart();
    assert_eq!(jobs(&w), before);
    let conn = &w.s.queue.conn;
    let hides: i64 = conn
        .query_row("SELECT count(*) FROM hidden_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(hides, 0);
}

/// How the fake server of the random run answers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Labels, and the history gives them as they were at each event (Gmail).
    Labels,
    /// One Folder, ids that stay (Outlook).
    Stable,
    /// IMAP with COPYUID, and without.
    Copyuid,
    Unknown,
    /// No COPYUID, and each email has a copy in another Folder. The page that names its new id
    /// first does not know the Folder of the move yet.
    Copies,
}

/// One state of a Message on the server.
type Remote = (Flags, Vec<String>);

/// A request of a sync on its way, or one of a Folder that the person opened.
struct Reading {
    asked: Asked,
    /// `None`: the server did not look yet.
    changes: Option<Vec<Change>>,
    until: usize,
    more: bool,
}

struct Run {
    began: i64,
    full: bool,
    markers: Vec<Marker>,
    known: HashSet<String>,
    found: Vec<Found>,
    page: Option<Reading>,
    /// The ids that a page named without all their Folders.
    half: HashSet<String>,
}

/// The person, another device, the server and one Account of Hyperbox, in a random order.
struct Model {
    w: World,
    kind: Kind,
    rng: fastrand::Rng,
    server: Script,
    /// Every change on the server: the id, the state then (`None`: the id is gone), the email.
    log: Vec<(String, Option<Remote>, u32)>,
    /// The place in `log` of the saved cursor.
    cursor: usize,
    full: bool,
    /// The job on its way, and the answer once the server did it.
    job: Option<(Queued, Option<Applied>)>,
    run: Option<Run>,
    opened: Option<Reading>,
    /// What the person wants of each email and attribute, until another device changes it later.
    wanted: HashMap<(u32, String), bool>,
    /// The emails that another device gave a new id that the store does not have (IMAP). What the
    /// person does with the old id is lost.
    elsewhere: HashSet<u32>,
    trace: Vec<String>,
}

const EMAILS: u32 = 3;

impl Model {
    fn new(kind: Kind, seed: u64) -> Self {
        let (w, folders) = match kind {
            Kind::Labels => (on(&gmail_account(), &gmail_folders()), gmail_folders()),
            Kind::Stable => (outlook(), imap_folders()),
            _ => (world(), imap_folders()),
        };
        let mut server = Script::default();
        server.folders = folders;
        server.ids = match kind {
            Kind::Copyuid => Ids::Copyuid,
            Kind::Unknown | Kind::Copies => Ids::Unknown,
            _ => Ids::Stable,
        };
        for n in 1..=EMAILS {
            server.server.insert(
                format!("m{n}"),
                hyperbox_conformance::mail::Remote {
                    raw: hyperbox_conformance::mail::raw(n),
                    flags: Flags::default(),
                    folders: match kind {
                        Kind::Copies => vec!["INBOX".into(), "Travel".into()],
                        _ => vec!["INBOX".into()],
                    },
                    thread: None,
                },
            );
        }
        let mut model = Self {
            w,
            kind,
            rng: fastrand::Rng::with_seed(seed),
            server,
            log: Vec::new(),
            cursor: 0,
            full: false,
            job: None,
            run: None,
            opened: None,
            wanted: HashMap::new(),
            elsewhere: HashSet::new(),
            trace: Vec::new(),
        };
        let all = model.server.server.iter();
        let all = all.map(|(id, m)| {
            let state = (m.flags, m.folders.clone());
            Self::given(id, Self::email(&m.raw), &state)
        });
        let all = all.collect();
        model.w.save(all);
        model
    }

    fn email(raw: &[u8]) -> u32 {
        let text = String::from_utf8_lossy(raw);
        let from = text.find("<msg-").unwrap() + 5;
        text[from..].split('@').next().unwrap().parse().unwrap()
    }

    fn places(&self) -> &'static [&'static str] {
        match self.kind {
            Kind::Labels => &["INBOX", "Label_1"],
            _ => &["INBOX", "Archive", "Travel"],
        }
    }

    /// Every email in the store: its id, its number, and its attributes.
    fn stored(&self) -> Vec<(String, u32, HashMap<String, bool>)> {
        let store = self.w.s.store.as_ref();
        // In one order, so a seed gives the same run again.
        let mut ids = store.remote_ids(self.w.account).unwrap();
        ids.sort_unstable();
        ids.into_iter()
            .map(|id| {
                let meta = crate::local::by_remote_id(store, self.w.account, &id)
                    .unwrap()
                    .unwrap();
                let header = meta.message_id.unwrap();
                let n = header[4..].split('@').next().unwrap().parse().unwrap();
                let names = self.w.folders.iter();
                let on = names
                    .filter(|(_, f)| meta.folders.contains(f))
                    .map(|(name, _)| name.clone())
                    .collect();
                (id, n, self.attributes(&(meta.flags, on)))
            })
            .collect()
    }

    fn attributes(&self, (flags, on): &Remote) -> HashMap<String, bool> {
        let mut all: HashMap<String, bool> = [
            ("seen".to_owned(), flags.seen),
            ("star".to_owned(), flags.starred),
        ]
        .into();
        for folder in self.places().iter().chain(&["Trash", "TRASH"]) {
            all.insert(folder.to_string(), on.iter().any(|f| f == folder));
        }
        all
    }

    /// A random change of a Message in these Folders. Never one that leaves it as it is.
    fn action(&mut self, id: &str, state: &Remote) -> Action {
        let (flags, on) = state;
        let places = self.places();
        match self.rng.u8(0..5) {
            0 => star(id, !flags.starred),
            1 => Action::SetFlags {
                remote_id: id.into(),
                changes: FlagChanges {
                    seen: Some(!flags.seen),
                    ..FlagChanges::default()
                },
            },
            _ if self.kind == Kind::Labels => {
                let label = places[self.rng.usize(..places.len())];
                if on.iter().any(|f| f == label) {
                    mv(id, &[], &[label])
                } else {
                    mv(id, &[label], &[])
                }
            }
            _ => {
                let others: Vec<&str> = places
                    .iter()
                    .copied()
                    .filter(|p| !on.iter().any(|f| f == p))
                    .collect();
                if others.is_empty() {
                    return star(id, !flags.starred);
                }
                let to = others[self.rng.usize(..others.len())];
                let mut from: Vec<&str> = on.iter().map(String::as_str).collect();
                if self.kind == Kind::Copies {
                    // The other copy stays.
                    from = vec![from[self.rng.usize(..from.len())]];
                }
                mv(id, &[to], &from)
            }
        }
    }

    /// The attributes that a change sets.
    fn sets(&self, action: &Action) -> Vec<(String, bool)> {
        match action {
            Action::SetFlags { changes, .. } => [("seen", changes.seen), ("star", changes.starred)]
                .into_iter()
                .filter_map(|(name, on)| Some((name.to_owned(), on?)))
                .collect(),
            Action::Move { add, remove, .. } => {
                let add = add.iter().map(|f| (f.clone(), true));
                add.chain(remove.iter().map(|f| (f.clone(), false)))
                    .collect()
            }
            _ => unreachable!(),
        }
    }

    /// Does a change on the server and writes the log.
    fn act(&mut self, action: &Action) -> Applied {
        let id = target(action).to_owned();
        let n = self.server.server.get(&id).map(|m| Self::email(&m.raw));
        let applied = self.server.act(action).unwrap();
        let Some(n) = n else {
            return applied;
        };
        let renamed = std::mem::take(&mut self.server.renames);
        let now = renamed.first().map_or(&id, |(_, new)| new).clone();
        if now != id {
            self.log.push((id, None, n));
        }
        let m = &self.server.server[&now];
        self.log.push((now, Some((m.flags, m.folders.clone())), n));
        applied
    }

    fn given(id: &str, n: u32, state: &Remote) -> Change {
        let on: Vec<&str> = state.1.iter().map(String::as_str).collect();
        copy(id, n, &on, state.0)
    }

    /// The email whose move the server did under a new id that the job did not bring back yet.
    /// Until then nothing links the two ids, so what waits for the old one does not show on the
    /// new one.
    fn unlinked(&self) -> Option<u32> {
        let (job, applied) = self.job.as_ref()?;
        if matches!(applied, None | Some(Applied::Unchanged)) {
            return None;
        }
        Self::header(job)
    }

    /// The server has the Message in a Folder that no page gave yet. When the person moves it now,
    /// nothing links its next id to the row.
    fn unknown_copy(&self, id: &str) -> bool {
        let Some(m) = self.server.server.get(id) else {
            return false;
        };
        let base = self.w.s.queue.base_folders(self.w.account, id).unwrap();
        let known = base.unwrap_or_else(|| {
            let row = self.w.s.store.message_state(self.w.account, id);
            row.unwrap().unwrap().1
        });
        self.kind == Kind::Copies && !m.folders.iter().all(|f| known.contains(&self.w.folders[f]))
    }

    fn header(job: &Queued) -> Option<u32> {
        job.header.as_ref()?[4..].split('@').next()?.parse().ok()
    }

    /// The server makes the answer of a sync page or of an open Folder.
    fn look(&mut self, folder: bool) {
        if matches!(self.kind, Kind::Unknown | Kind::Copies) && self.unlinked().is_some() {
            // Without the new id, an answer from before the end of the job would show the email
            // twice. The page gate prevents it.
            self.trace.push("job ends".into());
            self.end_job();
        }
        if let Some(n) = self.unlinked() {
            self.wanted.retain(|(email, _), _| *email != n);
        }
        let live = |server: &Script| -> Vec<Change> {
            let all = server.server.iter();
            all.map(|(id, m)| Self::given(id, Self::email(&m.raw), &(m.flags, m.folders.clone())))
                .collect()
        };
        if folder {
            // It names the lost ids too, else the email of another device's move is there twice.
            let mut changes: Vec<Change> = self
                .log
                .iter()
                .filter(|(id, state, _)| state.is_none() && !self.server.server.contains_key(id))
                .map(|(id, ..)| Change::Deleted {
                    remote_id: id.clone(),
                })
                .collect();
            changes.extend(live(&self.server));
            self.opened.as_mut().unwrap().changes = Some(changes);
            return;
        }
        let run = self.run.as_mut().unwrap();
        let read = run.page.as_mut().unwrap();
        if run.full {
            read.changes = Some(live(&self.server));
            read.until = self.log.len();
            return;
        }
        let mut end = self.log.len().min(self.cursor + self.rng.usize(1..5));
        // One look at all Folders sees the old copy go and the new one come.
        while self.log[self.cursor..end].iter().any(|(id, _, n)| {
            let here = &self.log[self.cursor..end];
            !self.server.server.contains_key(id)
                && !here
                    .iter()
                    .any(|(id, _, m)| m == n && self.server.server.contains_key(id))
        }) {
            end += 1;
        }
        let mut changes = Vec::new();
        for (id, state, n) in &self.log[self.cursor..end] {
            let state = match (self.kind, state) {
                (Kind::Labels, state) => state.clone(),
                // The others tell what is there now.
                (_, _) => (self.server.server.get(id)).map(|m| (m.flags, m.folders.clone())),
            };
            changes.push(match state {
                Some(state) => Self::given(id, *n, &state),
                None => Change::Deleted {
                    remote_id: id.clone(),
                },
            });
        }
        read.until = end;
        read.more = end < self.log.len();
        if self.kind == Kind::Copies {
            // This page names the new ids by their first copies, and the next one has the rest.
            let known = self.w.s.store.remote_ids(self.w.account).unwrap();
            for change in &mut changes {
                if let Change::New(m) = change
                    && m.folders.len() > 1
                    && !known.contains(&m.remote_id)
                    && run.half.insert(m.remote_id.clone())
                {
                    m.folders.pop();
                    (read.until, read.more) = (self.cursor, true);
                }
            }
        }
        read.changes = Some(changes);
    }

    fn asked(&self) -> Option<Reading> {
        Some(Reading {
            asked: self.w.asked(),
            changes: None,
            until: 0,
            more: false,
        })
    }

    fn begin(&mut self) {
        let (account, s) = (self.w.account, &mut self.w.s);
        if s.queue.needs_reconciliation(account).unwrap() {
            self.recheck();
        }
        let s = &mut self.w.s;
        s.queue.start_reconciliation(account).unwrap();
        self.full |= s.queue.full_sync(account).unwrap().is_some();
        if self.full && s.queue.full_sync(account).unwrap().is_none() {
            s.queue.begin_full_sync(account).unwrap();
        }
        let known = s.store.remote_ids(account).unwrap();
        self.run = Some(Run {
            began: s.queue.last_finished().unwrap(),
            full: self.full,
            markers: s.queue.markers(account).unwrap(),
            known: known.into_iter().collect(),
            found: Vec::new(),
            page: None,
            half: HashSet::new(),
        });
    }

    fn recheck(&mut self) {
        let asked = self.w.asked();
        let mut changes = Vec::new();
        for id in self.w.asks() {
            match self.server.server.get(&id) {
                Some(m) => {
                    changes.push(Change::Flags {
                        remote_id: id.clone(),
                        flags: m.flags,
                    });
                    changes.push(Change::Folders {
                        remote_id: id,
                        folders: m.folders.clone(),
                    });
                }
                None if matches!(self.kind, Kind::Labels | Kind::Stable) => {
                    changes.push(Change::Deleted { remote_id: id });
                }
                None => {}
            }
        }
        self.w.save_asked(changes, asked);
    }

    fn save_page(&mut self) {
        let mut run = self.run.take().unwrap();
        let read = run.page.take().unwrap();
        let w = &mut self.w;
        let mut asked = read.asked;
        asked.more = read.more;
        let page = parse_page(
            w.account,
            read.changes.unwrap(),
            &w.folders,
            Read::Changes,
            0,
        );
        let cursor = SyncCursor(read.until.to_string());
        let saved = save(
            &mut w.s,
            w.account,
            page,
            asked,
            Some(&cursor),
            run.full,
            true,
        );
        let found = saved.unwrap().found.into_iter();
        (run.found).extend(found.filter(|f| !run.known.contains(&f.remote_id)));
        self.cursor = read.until;
        if read.more {
            self.run = Some(run);
            return;
        }
        let (_, dropped) = decide_held(&mut w.s, w.account, &run.markers, &run.found, &[]).unwrap();
        if dropped > 0 {
            // Reported to the person.
            self.trace.push("dropped".into());
            self.wanted.clear();
        }
        if run.full {
            let listed = w.start();
            let seen = w.s.queue.seen(w.account).unwrap();
            let mut ids = w.s.store.remote_ids(w.account).unwrap();
            ids.retain(|id| !seen.contains(id));
            sweep_chunk(&mut w.s, w.account, &ids, &[], listed).unwrap();
            w.s.queue.end_full_sync(w.account).unwrap();
            self.full = false;
        }
        self.recheck();
        self.w.forget(run.began, &[]);
    }

    fn end_job(&mut self) {
        let Some((job, Some(applied))) = self.job.take() else {
            unreachable!()
        };
        let Job::Apply(action) = &job.job else {
            unreachable!()
        };
        let after = match (action, applied) {
            (Action::SetFlags { .. }, _) | (_, Applied::Unchanged) => None,
            (_, Applied::Renamed(new)) => Some(AfterMove::Rename { new, target: None }),
            (Action::Move { add, .. }, _) => Some(AfterMove::Hold {
                header: job.header.clone(),
                folder: add.first().cloned(),
            }),
            _ => unreachable!(),
        };
        self.w.settle(&job, Resolution::Accepted(after));
    }

    /// The server does the claimed job. `false`: the Message left under another id, so the job
    /// ends as refused.
    fn do_job(&mut self) {
        let (job, _) = self.job.take().unwrap();
        let Job::Apply(action) = job.job.clone() else {
            unreachable!()
        };
        if self.server.server.contains_key(target(&action))
            || (matches!(self.kind, Kind::Copyuid | Kind::Unknown | Kind::Copies)
                && matches!(action, Action::Move { .. }))
        {
            let applied = self.act(&action);
            self.job = Some((job, Some(applied)));
        } else {
            self.wanted.clear();
            self.w.settle(&job, Resolution::Rejected { gone: false });
        }
    }

    fn step(&mut self) {
        let what = self.rng.u8(0..100);
        match what {
            0..=17 => {
                let all = self.stored();
                if all.is_empty() {
                    return;
                }
                let (id, n, _) = &all[self.rng.usize(..all.len())];
                let state = (self.w.s.store.message_state(self.w.account, id))
                    .unwrap()
                    .unwrap();
                let on = self.w.folders.iter();
                let mut on: Vec<String> = on
                    .filter(|(_, f)| state.1.contains(f))
                    .map(|(name, _)| name.clone())
                    .collect();
                on.sort_unstable();
                let action = self.action(id, &(state.0, on));
                // Two opposite moves that wait cancel out, although another device made the first
                // one too: the queue does not know that the server needs the second one.
                let account = self.w.account;
                let waiting = self.w.s.queue.pending_actions(account, &[id]).unwrap();
                let waiting = waiting.get(id).map_or(&[][..], Vec::as_slice);
                let waiting: Vec<_> = waiting.iter().flat_map(|a| self.sets(a)).collect();
                if let Some(m) = self.server.server.get(id) {
                    let server = self.attributes(&(m.flags, m.folders.clone()));
                    if matches!(action, Action::Move { .. })
                        && self.sets(&action).iter().any(|(name, on)| {
                            server[name] != *on && waiting.contains(&(name.clone(), !on))
                        })
                    {
                        return;
                    }
                }
                self.trace.push(format!("person {n} {action:?}"));
                let rows = all.iter().filter(|(_, email, _)| email == n).count();
                // An older answer can still bring the lost id back.
                let page = self.run.as_ref().and_then(|run| run.page.as_ref());
                let quiet = self.opened.is_none() && page.is_none();
                if self.unknown_copy(id) {
                    self.elsewhere.insert(*n);
                    self.wanted.retain(|(email, _), _| email != n);
                } else if rows == 1 && quiet && self.server.server.contains_key(id) {
                    self.elsewhere.remove(n);
                }
                if self.unlinked() == Some(*n) {
                    self.wanted.retain(|(email, _), _| email != n);
                } else if !self.elsewhere.contains(n) {
                    for (name, on) in self.sets(&action) {
                        self.wanted.insert((*n, name), on);
                    }
                }
                self.w.change(action.clone());
                // A change that cancels one that waits is no change: the server's state stays.
                let waiting = self.w.s.queue.pending_actions(account, &[id]).unwrap();
                let waiting = waiting.get(id).map_or(&[][..], Vec::as_slice);
                let sent: Vec<_> = waiting.iter().flat_map(|a| self.sets(a)).collect();
                for set in self.sets(&action) {
                    if !sent.contains(&set) {
                        self.wanted.remove(&(*n, set.0));
                    }
                }
            }
            18..=27 => {
                let ids: Vec<String> = self.server.server.keys().cloned().collect();
                let id = ids[self.rng.usize(..ids.len())].clone();
                let m = &self.server.server[&id];
                let (n, state) = (Self::email(&m.raw), (m.flags, m.folders.clone()));
                let action = self.action(&id, &state);
                self.trace.push(format!("other {n} {action:?}"));
                // Who comes last decides, and a job on its way or waiting can still win: both
                // states are right until the last sync.
                if matches!(action, Action::Move { .. }) && self.kind != Kind::Labels {
                    self.wanted
                        .retain(|(email, name), _| *email != n || name == "seen" || name == "star");
                    if self.kind != Kind::Stable {
                        // Its id goes: what waits for the old one can be lost.
                        self.wanted.retain(|(email, _), _| *email != n);
                        self.elsewhere.insert(n);
                    }
                }
                for (name, _) in self.sets(&action) {
                    self.wanted.remove(&(n, name));
                }
                self.act(&action);
            }
            28..=52 => match &self.job {
                None => {
                    self.job = self.w.claim().map(|job| (job, None));
                    self.trace.push(format!("claim {}", self.job.is_some()));
                }
                Some((_, None)) => {
                    self.trace.push("server does the job".into());
                    self.do_job();
                }
                Some(_) => {
                    self.trace.push("job ends".into());
                    self.end_job();
                }
            },
            53..=80 => match self.run.as_ref().map(|r| r.page.as_ref()) {
                None if self.opened.is_some() => {}
                None => {
                    self.trace.push("sync begins".into());
                    self.begin();
                }
                Some(None) if self.opened.is_some() => {}
                Some(None) => {
                    let asked = self.asked();
                    self.trace.push("page asked".into());
                    self.run.as_mut().unwrap().page = asked;
                }
                Some(Some(page)) if page.changes.is_none() => {
                    self.look(false);
                    self.trace.push("server makes the page".into());
                }
                Some(_) => {
                    self.trace.push("page saved".into());
                    self.save_page();
                }
            },
            // One read at a time.
            81..=93 => match &self.opened {
                None if self.run.as_ref().is_some_and(|run| run.page.is_some()) => {}
                None => {
                    self.trace.push("folder asked".into());
                    self.opened = self.asked();
                }
                Some(read) if read.changes.is_none() => {
                    self.trace.push("server makes the folder".into());
                    self.look(true);
                }
                Some(_) => {
                    self.trace.push("folder saved".into());
                    let read = self.opened.take().unwrap();
                    self.w.save_asked(read.changes.unwrap(), read.asked);
                }
            },
            94..=95 => {
                self.trace.push("the sync fails".into());
                self.run = None;
            }
            96 => {
                self.trace.push("the cursor expired".into());
                self.run = None;
                self.full = true;
                self.w.s.queue.begin_full_sync(self.w.account).unwrap();
            }
            _ => {
                self.trace.push("restart".into());
                // The answer with the new id is lost, so the job looks for the email again.
                if let Some((job, Some(applied))) = &self.job
                    && *applied != Applied::Unchanged
                {
                    let n = Self::header(job).unwrap();
                    self.wanted.retain(|(email, _), _| *email != n);
                    self.elsewhere.insert(n);
                }
                (self.run, self.opened, self.job) = (None, None, None);
                self.w.restart();
            }
        }
    }

    fn check(&self) {
        let stored = self.stored();
        let mut emails = BTreeSet::new();
        for (id, n, now) in &stored {
            let first = emails.insert(*n);
            assert!(
                first || self.elsewhere.contains(n) || self.unlinked() == Some(*n),
                "{id} is a second row of {n}"
            );
            for (name, on) in now {
                if let Some(wanted) = self.wanted.get(&(*n, name.clone())) {
                    assert_eq!(on, wanted, "{name} of email {n}");
                }
            }
        }
        assert_eq!(emails.len(), EMAILS as usize, "an email is not there");
    }

    /// All jobs go out, and a last sync runs.
    fn finish(&mut self) {
        self.opened = None;
        self.run = None;
        // The row of a lost id stays until a full sync, as a waiting change kept it from the last.
        let mut lost = !self.elsewhere.is_empty();
        for _ in 0..50 {
            loop {
                match &self.job {
                    None => match self.w.claim() {
                        Some(job) => self.job = Some((job, None)),
                        None => break,
                    },
                    Some((_, None)) => self.do_job(),
                    Some(_) => self.end_job(),
                }
            }
            self.begin();
            while self.run.is_some() {
                self.run.as_mut().unwrap().page = self.asked();
                self.look(false);
                self.save_page();
            }
            if self
                .w
                .s
                .queue
                .next_job_due(self.w.account)
                .unwrap()
                .is_none()
                && self.w.s.queue.markers(self.w.account).unwrap().is_empty()
                && !(self.w.s.queue.needs_reconciliation(self.w.account)).unwrap()
                // A page that gave a new id can have noted the move again.
                && (lost || self.w.kept() == 0)
            {
                if std::mem::take(&mut lost) {
                    self.full = true;
                    continue;
                }
                break;
            }
        }
        let row = |id: &str, n: u32, on: &HashMap<String, bool>| {
            let on = on.iter().filter(|(_, on)| **on).map(|(name, _)| name);
            format!("{id} {n} {:?}", on.collect::<BTreeSet<_>>())
        };
        let mut shown: Vec<String> = self
            .stored()
            .iter()
            .map(|(id, n, on)| row(id, *n, on))
            .collect();
        shown.sort();
        let server: Vec<String> = self
            .server
            .server
            .iter()
            .map(|(id, m)| {
                let state = (m.flags, m.folders.clone());
                row(id, Self::email(&m.raw), &self.attributes(&state))
            })
            .collect();
        assert_eq!(shown, server, "the store is not as the server");
        assert_eq!(self.w.asks(), Vec::<String>::new(), "a question is left");
        assert_eq!(self.w.kept(), 0, "a finished change is left");
    }
}

/// `HYPERBOX_SEEDS` sets the number of runs of each kind.
#[test]
fn a_random_run_never_shows_a_state_that_nobody_made() {
    let seeds: u64 = std::env::var("HYPERBOX_SEEDS").map_or(60, |n| n.parse().unwrap());
    for kind in [
        Kind::Labels,
        Kind::Stable,
        Kind::Copyuid,
        Kind::Unknown,
        Kind::Copies,
    ] {
        for seed in 0..seeds {
            let mut model = Model::new(kind, seed);
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for _ in 0..80 {
                    model.step();
                    model.check();
                }
                model.finish();
            }));
            if run.is_err() {
                for line in &model.trace {
                    eprintln!("  {line}");
                }
                panic!("{kind:?}, seed {seed}");
            }
        }
    }
}
