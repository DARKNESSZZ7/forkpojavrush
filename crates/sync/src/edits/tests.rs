//! Changes of many Messages against the same changes one by one, and the journal between them.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use hyperbox_conformance::engine::imap_account;
use hyperbox_conformance::mail::{imap_folders, raw};
use hyperbox_core::contract::model::{FlagChanges, MessageBody, MessageId};
use hyperbox_store::SqliteStore;

use super::*;
use crate::db::State;
use crate::local::{self, Mark};

/// `count` Messages `m1`… in the Inbox of an Account, each in its own Thread.
struct World {
    dir: tempfile::TempDir,
    s: State,
    account: AccountId,
    messages: Vec<MessageMeta>,
}

fn queue_file(dir: &Path) -> std::path::PathBuf {
    dir.join("q.sqlite3")
}

fn world(count: u32) -> World {
    let dir = tempfile::tempdir().unwrap();
    let queue = Queue::open(&queue_file(dir.path())).unwrap();
    let mut store = SqliteStore::in_memory().unwrap();
    let account = store.add_account(&imap_account()).unwrap();
    let folders = store.set_folders(account, &imap_folders()).unwrap();
    let inbox = folders.iter().find(|f| f.remote_id == "INBOX").unwrap().id;
    let new = |n: u32| {
        let id = format!("m{n}");
        let (mut meta, _) = hyperbox_mime::parse(&raw(n), account, &id, Some(1)).unwrap();
        meta.folders = vec![inbox];
        let body = MessageBody {
            text: Some("Hello".into()),
            html: None,
            missing: false,
        };
        (meta, body)
    };
    let mail: Vec<_> = (1..=count).map(new).collect();
    let ids = store.upsert_messages(&mail).unwrap();
    let messages = ids
        .into_iter()
        .map(|id| store.message(id).unwrap().1)
        .collect();
    World {
        dir,
        s: State {
            store: Box::new(store),
            queue,
        },
        account,
        messages,
    }
}

fn seen(on: bool) -> FlagChanges {
    FlagChanges {
        seen: Some(on),
        ..FlagChanges::default()
    }
}

fn starred(on: bool) -> FlagChanges {
    FlagChanges {
        starred: Some(on),
        ..FlagChanges::default()
    }
}

impl World {
    fn marks(&self, changes: FlagChanges) -> Vec<Mark> {
        let messages = self.messages.iter().cloned();
        messages.map(|m| Mark::new(m, changes)).collect()
    }

    fn mark(&mut self, changes: FlagChanges) -> Vec<MessageId> {
        let marks = self.marks(changes);
        let (_, marked) = local::mark(&mut self.s, marks).unwrap();
        assert!(marked.error.is_none());
        marked.messages
    }

    /// Hyperbox stops and starts again. The mail store is in memory, so it stays.
    fn restart(&mut self) {
        self.s.queue = Queue::open(&queue_file(self.dir.path())).unwrap();
        self.s.queue.recover_edit(self.s.store.as_mut()).unwrap();
    }

    fn flags(&self, message: &MessageMeta) -> Flags {
        let state = self.s.store.message_state(self.account, &message.remote_id);
        state.unwrap().unwrap().0
    }

    /// Every row and column of a table of the queue.
    fn table(&self, name: &str) -> Vec<String> {
        let mut stmt = self
            .s
            .queue
            .conn
            .prepare(&format!("SELECT * FROM {name} ORDER BY 1, 2"))
            .unwrap();
        let columns = stmt.column_count();
        let row = |r: &rusqlite::Row| {
            let values = (0..columns).map(|i| r.get::<_, rusqlite::types::Value>(i));
            Ok(format!(
                "{:?}",
                values.collect::<rusqlite::Result<Vec<_>>>()?
            ))
        };
        let rows = stmt.query_map([], row).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    /// Jobs of every kind and state before the change, the same for one `seed`.
    fn random_jobs(&mut self, seed: u64) {
        let mut rng = fastrand::Rng::with_seed(seed);
        for _ in 0..rng.usize(0..40) {
            let meta = &self.messages[rng.usize(..self.messages.len())];
            let remote_id = meta.remote_id.clone();
            let target = Target {
                remote_id: remote_id.clone(),
                header: meta.message_id.clone(),
                change: None,
            };
            let conn = &self.s.queue.conn;
            let action = match rng.u8(0..8) {
                0..=2 => Action::SetFlags {
                    remote_id,
                    changes: [seen(true), starred(true), starred(false)][rng.usize(..3)],
                },
                3 | 4 => Action::Move {
                    remote_id,
                    add: vec!["Travel".into()],
                    remove: vec!["INBOX".into()],
                },
                5 => Action::Trash { remote_id },
                6 => {
                    // A move whose new id the server did not say.
                    let folder = Some("Travel".into());
                    jobs::hold_jobs(conn, self.account, &remote_id, None, folder).unwrap();
                    continue;
                }
                _ => {
                    let state = ["sending", "failed"][rng.usize(..2)];
                    conn.execute(
                        "UPDATE actions SET state = ?, attempts = 3
                         WHERE id = (SELECT min(id) FROM actions WHERE remote_id = ?
                             AND state = 'queued')",
                        params![state, remote_id],
                    )
                    .unwrap();
                    continue;
                }
            };
            jobs::add_action(conn, self.account, &target, action).unwrap();
        }
    }
}

/// The loop of single changes is the reference: the same jobs, in the same rows and the same
/// order, with the same server values under them.
#[test]
fn a_large_change_queues_the_jobs_of_the_single_changes() {
    for seed in 0..40 {
        let (mut many, mut single) = (world(12), world(12));
        many.random_jobs(seed);
        single.random_jobs(seed);
        let restarts = seed % 2 == 0;
        if restarts {
            // A start queues the jobs on their way again, in both.
            many.restart();
            single.restart();
        }
        for changes in [seen(true), starred(true), seen(false)] {
            assert_eq!(many.mark(changes).len(), 12);
            // In slices, with a restart in the middle.
            assert!(many.s.queue.publish_edits(5).unwrap());
            if restarts {
                many.restart();
            }
            while many.s.queue.publish_edits(5).unwrap() {}
            for message in single.messages.clone() {
                local::set_flags(&mut single.s, message.id, changes).unwrap();
            }
            for table in ["actions", "action_bases", "action_edits"] {
                assert_eq!(many.table(table), single.table(table), "{seed}: {table}");
            }
            for (a, b) in many.messages.iter().zip(&single.messages) {
                assert_eq!(many.flags(a), single.flags(b), "{seed}");
            }
        }
    }
}

/// One write for the journal, then one for each slice of jobs.
#[test]
fn the_writes_of_the_queue_do_not_grow_with_the_messages() {
    for (count, slices) in [(3, 1), (500, 1), (2500, 3)] {
        let mut w = world(count);
        w.restart();
        let commits = Arc::new(AtomicUsize::new(0));
        let seen_commits = Arc::clone(&commits);
        let hook = move || {
            seen_commits.fetch_add(1, Ordering::Relaxed);
            false
        };
        w.s.queue.conn.commit_hook(Some(hook)).unwrap();
        assert_eq!(w.mark(seen(true)).len(), count as usize);
        while w.s.queue.publish_edits(1000).unwrap() {}
        assert_eq!(commits.load(Ordering::Relaxed), 1 + slices, "{count}");
        assert_eq!(w.table("actions").len(), count as usize);
    }
}

#[test]
fn a_mark_that_is_there_already_changes_nothing() {
    let mut w = world(3);
    let mut first = w.marks(starred(true));
    first.truncate(1);
    local::mark(&mut w.s, first).unwrap();
    w.s.queue.recover_edit(w.s.store.as_mut()).unwrap();

    // The caller read the Messages before: `messages` says that none has a star.
    let changed = w.mark(starred(true));
    assert_eq!(changed, [w.messages[1].id, w.messages[2].id]);
    w.s.queue.recover_edit(w.s.store.as_mut()).unwrap();
    assert_eq!(w.table("actions").len(), 3);
    assert_eq!(w.mark(starred(true)), []);
}

#[test]
fn the_same_message_twice_gets_both_changes() {
    let mut w = world(1);
    let marks = [seen(true), starred(true)].map(|c| w.marks(c)).concat();
    let (_, marked) = local::mark(&mut w.s, marks).unwrap();
    assert_eq!(marked.messages, [w.messages[0].id]);
    w.s.queue.recover_edit(w.s.store.as_mut()).unwrap();
    let flags = w.flags(&w.messages[0]);
    assert!(flags.seen && flags.starred);
    assert_eq!(w.table("actions").len(), 1, "one job with both");
}

/// Between the read and the write a move can give a Message a new id, or it can go.
#[test]
fn a_message_with_a_new_id_changes_and_a_gone_one_is_left_out() {
    let mut w = world(3);
    w.s.store.rename_message(w.account, "m1", "u9").unwrap();
    w.s.store.delete_message(w.account, "m2").unwrap();
    let changed = w.mark(seen(true));
    assert_eq!(changed, [w.messages[0].id, w.messages[2].id]);
    w.s.queue.recover_edit(w.s.store.as_mut()).unwrap();
    let jobs = w.table("actions").concat();
    assert!(jobs.contains("u9") && jobs.contains("m3") && !jobs.contains("m2"));

    let gone = vec![w.marks(seen(false)).remove(1)];
    let none = local::mark(&mut w.s, gone);
    assert!(matches!(none, Err(Error::NotFound(_))));
}

/// The one open row of a version 17 file, as that version wrote it.
#[test]
fn an_open_row_of_the_old_journal_survives_the_update() {
    let mut w = world(2);
    let edit = r#"{"projection":{"Flags":{"seen":false,"starred":true,"answered":false,"draft":false}},
        "submit":{"header":"h@example.com",
            "action":{"SetFlags":{"remote_id":"m1","changes":{"seen":null,"starred":true,"answered":null}}},
            "flags":{"seen":false,"starred":false,"answered":false,"draft":false},"folders":[1]},
        "after_send":false}"#;
    let conn = &w.s.queue.conn;
    conn.execute_batch(
        "DROP TABLE no_folder_in_trash; DROP TABLE folder_removals; DROP TABLE label_deletes; DROP TABLE label_delete_emails; DROP TABLE folder_moves; DROP TABLE folder_renames; DROP INDEX actions_by_change; ALTER TABLE actions DROP COLUMN change; DROP TABLE hidden_changes; DROP TABLE folder_changes; DROP TABLE folder_change_items; DROP TABLE finished;
         DROP TABLE action_edits;
         CREATE TABLE action_edits (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             account INTEGER NOT NULL, remote_id TEXT NOT NULL, edit TEXT NOT NULL
         );
         DROP TABLE gmail_copies;
         ALTER TABLE moves DROP COLUMN gmail;
         ALTER TABLE move_plan DROP COLUMN thread;
         PRAGMA user_version = 17;",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO action_edits VALUES (1, ?, 'm1', ?)",
        params![w.account.0, edit],
    )
    .unwrap();

    w.restart();
    assert!(w.flags(&w.messages[0]).starred);
    assert_eq!(w.table("action_edits"), Vec::<String>::new());
    let jobs = w.table("actions");
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].contains("m1"), "{jobs:?}");
    // And many rows fit now.
    assert_eq!(w.mark(seen(true)).len(), 2);
}

/// A row whose Message is gone does not stop the others, nor its own job.
#[test]
fn the_recovery_leaves_out_a_message_that_is_gone() {
    let mut w = world(3);
    let marks = w.marks(seen(true));
    for (mark, message) in marks.iter().zip(&w.messages) {
        let action = Action::SetFlags {
            remote_id: mark.remote_id.clone(),
            changes: mark.changes,
        };
        let to = Projection::Flags(delta::with_changes(message.flags, mark.changes));
        let intent = Intent::new(message, action, to);
        intent
            .prepare(&w.s.queue.conn, w.account, &mark.remote_id)
            .unwrap();
    }
    w.s.store.delete_message(w.account, "m2").unwrap();
    w.restart();
    assert!(w.flags(&w.messages[0]).seen && w.flags(&w.messages[2]).seen);
    assert_eq!(w.table("actions").len(), 3);
    assert_eq!(w.table("action_edits"), Vec::<String>::new());
}

/// Between the plan of a large change and its write another client reads one Message, moves one
/// and deletes one. Each keeps that, and the rest changes.
#[test]
fn a_change_since_the_plan_counts() {
    let mut w = world(4);
    let store = &mut w.s.store;
    let threads: Vec<_> = (w.messages.iter())
        .map(|m| store.message(m.id).unwrap().0)
        .collect();
    let changes: Vec<_> = threads.into_iter().map(local::Change::Archive).collect();
    let plans = local::plan_all(store.as_ref(), &changes);

    let folders = store.folders(w.account).unwrap();
    let named = |name: &str| folders.iter().find(|f| f.remote_id == name).unwrap().id;
    let read = Flags {
        seen: true,
        ..Flags::default()
    };
    store.set_flags(w.account, "m1", read).unwrap();
    let travel = [named("Travel")];
    store.set_message_folders(w.account, "m2", &travel).unwrap();
    store.delete_message(w.account, "m3").unwrap();

    let (_, done) = local::write_all(&mut w.s, &changes, plans).unwrap();
    let moved = |i: usize| local::Moved {
        message: w.messages[i].id,
        left: vec![named("INBOX")],
        got: vec![named("Archive")],
    };
    assert_eq!(done[0], Ok(vec![moved(0)]));
    assert_eq!(done[1], Ok(Vec::new()));
    assert!(matches!(done[2], Err(Error::NotFound(_))));
    assert_eq!(done[3], Ok(vec![moved(3)]));
    let state = |id| w.s.store.message_state(w.account, id).unwrap();
    assert_eq!(state("m1"), Some((read, vec![named("Archive")])));
    assert_eq!(state("m2"), Some((Flags::default(), travel.to_vec())));
    assert_eq!(state("m3"), None);

    // What a refusal by the server gives back: the flags of now, not of the plan.
    w.s.queue.recover_edit(w.s.store.as_mut()).unwrap();
    assert_eq!(w.table("actions").len(), 2);
    let base = w.table("action_bases").remove(0);
    assert!(base.contains(r#"\"seen\":true"#), "{base}");
}
