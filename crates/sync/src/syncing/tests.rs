//! What one page and one sweep read of the queue file. The time of a query depends on the machine,
//! so the tests count the steps of SQLite's virtual machine.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hyperbox_conformance::engine::imap_account;
use hyperbox_conformance::mail::{imap_folders, inbox, new};
use hyperbox_core::contract::model::FlagChanges;
use hyperbox_store::SqliteStore;

use super::*;
use crate::jobs::{Job, Target};
use crate::queue::{Queue, json};

mod finished;

struct World {
    dir: tempfile::TempDir,
    s: State,
    account: AccountId,
    folders: HashMap<String, FolderId>,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let queue = Queue::open(&dir.path().join("q.sqlite3")).unwrap();
    let mut store = SqliteStore::in_memory().unwrap();
    let account = store.add_account(&imap_account()).unwrap();
    let folders = store.set_folders(account, &imap_folders()).unwrap();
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

/// Rows of other Messages than the ones of a page, `n` of each kind.
#[derive(Clone, Copy, Debug)]
enum Waiting {
    Changes,
    HeldMoves,
    Deletes,
    Rechecks,
    Finished,
}

impl World {
    fn fill(&self, kind: Waiting, n: u32) {
        let rows = |columns: &str, table: &str| {
            format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                 INSERT INTO {table} SELECT ?2, 'w' || i, {columns} FROM n"
            )
        };
        let star = Action::SetFlags {
            remote_id: "ID".into(),
            changes: FlagChanges {
                starred: Some(true),
                ..FlagChanges::default()
            },
        };
        let jobs = "actions (account, remote_id, header, job, state)";
        let job = |job: &Job, state: &str| {
            let columns = format!(
                "'w' || i || '@example.com', replace('{}', 'ID', 'w' || i), '{state}'",
                json(job).unwrap()
            );
            rows(&columns, jobs)
        };
        let delete = Action::Delete {
            remote_id: "ID".into(),
        };
        let moved = Job::Moved {
            folder: Some("Archive".into()),
            found: false,
        };
        let sql = match kind {
            Waiting::Changes => vec![job(&Job::Apply(star), "queued")],
            Waiting::HeldMoves => vec![job(&moved, "held")],
            Waiting::Deletes => vec![
                job(&Job::Apply(delete), "queued"),
                rows(
                    "'wait', 'w' || i || '@example.com', 'Trash', NULL",
                    "deletes",
                ),
            ],
            Waiting::Rechecks => vec![rows("'flags', 1", "action_reconcile")],
            Waiting::Finished => vec![rows(
                &format!("'{}', 0, '[1,2]'", json(&star).unwrap()),
                "finished (account, remote_id, action, gone, folders)",
            )],
        };
        let conn = &self.s.queue.conn;
        conn.execute_batch("BEGIN").unwrap();
        for sql in sql {
            conn.execute(&sql, rusqlite::params![n, self.account.0])
                .unwrap();
        }
        conn.execute_batch("COMMIT").unwrap();
    }

    fn save(&mut self, changes: Vec<Change>) -> Saved {
        let page = parse_page(self.account, changes, &self.folders, Read::Changes, 0);
        let asked = self.s.queue.asked().unwrap();
        save(&mut self.s, self.account, page, asked, None, false, true).unwrap()
    }
}

/// The steps that SQLite takes in the queue file while `f` runs.
fn steps(w: &mut World, f: impl FnOnce(&mut World)) -> u64 {
    const EACH: i32 = 10;
    let count = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&count);
    w.s.queue
        .conn
        .progress_handler(
            EACH,
            Some(move || {
                counter.fetch_add(EACH as u64, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    f(w);
    w.s.queue
        .conn
        .progress_handler(0, None::<fn() -> bool>)
        .unwrap();
    count.load(Ordering::Relaxed)
}

const MANY: u32 = 5_000;

/// How many more steps `f` takes for each waiting row, from 100 rows to `MANY`.
fn steps_per_row(kind: Waiting, f: impl Fn(&mut World)) -> f64 {
    const FEW: u32 = 100;
    let [few, many] = [FEW, MANY].map(|n| {
        let mut w = world();
        w.fill(kind, n);
        steps(&mut w, &f)
    });
    many.saturating_sub(few) as f64 / f64::from(MANY - FEW)
}

#[test]
fn a_page_does_not_read_the_waiting_changes_of_other_messages() {
    let page = |w: &mut World| {
        let page = (1..=50).map(inbox).collect();
        let page = parse_page(w.account, page, &w.folders, Read::Changes, 0);
        // All finished changes can go on top of it.
        let (after, more) = (0, true);
        let asked = Asked { after, more };
        save(&mut w.s, w.account, page, asked, None, false, true).unwrap();
    };
    for kind in [Waiting::Changes, Waiting::Rechecks, Waiting::Finished] {
        let each = steps_per_row(kind, page);
        assert!(each < 0.1, "{each} steps for each {kind:?}");
    }
    // No index has the Message-ID, so a look at each row stays. It is one comparison.
    for kind in [Waiting::HeldMoves, Waiting::Deletes] {
        let each = steps_per_row(kind, page);
        assert!(each < 15.0, "{each} steps for each {kind:?}");
    }
}

#[test]
fn a_sweep_does_not_read_the_waiting_changes_of_other_messages() {
    for kind in [Waiting::Changes, Waiting::Finished] {
        let each = steps_per_row(kind, |w| {
            let ids: Vec<String> = (0..500).map(|i| format!("x{i}")).collect();
            sweep_chunk(&mut w.s, w.account, &ids, &[], 0).unwrap();
        });
        assert!(each < 0.1, "{each} steps for each {kind:?}");
    }
}

#[test]
fn the_next_job_is_found_at_the_first_change_that_may_go() {
    let each = steps_per_row(Waiting::Changes, |w| {
        assert!(w.s.queue.next_job_due(w.account).is_ok());
    });
    assert!(each < 0.1, "{each} steps for each change");
}

impl World {
    fn job(&self, id: &str, action: Action, state: &str) {
        let target = Target {
            remote_id: id.into(),
            header: None,
            change: None,
        };
        let conn = &self.s.queue.conn;
        crate::jobs::insert(
            conn,
            self.account,
            Some(&target),
            &Job::Apply(action),
            &[],
            state,
        )
        .unwrap();
    }

    fn star(&self, id: &str, state: &str) {
        let changes = FlagChanges {
            starred: Some(true),
            ..FlagChanges::default()
        };
        let remote_id = id.into();
        self.job(id, Action::SetFlags { remote_id, changes }, state);
    }

    fn archive(&self, id: &str, state: &str) {
        let action = Action::Move {
            remote_id: id.into(),
            add: vec!["Archive".into()],
            remove: vec!["INBOX".into()],
        };
        self.job(id, action, state);
    }

    /// The star and the Folders of a stored Message.
    fn shown(&self, id: &str) -> Option<(bool, Vec<&str>)> {
        let (flags, folders) = self.s.store.message_state(self.account, id).unwrap()?;
        let mut names: Vec<&str> = self
            .folders
            .iter()
            .filter(|(_, id)| folders.contains(id))
            .map(|(name, _)| name.as_str())
            .collect();
        names.sort();
        Some((flags.starred, names))
    }
}

#[test]
fn a_page_puts_each_waiting_change_on_top_of_its_message() {
    let mut w = world();
    w.fill(Waiting::Changes, 100);
    for (id, state) in [
        ("m1", "queued"),
        ("m2", "held"),
        ("m3", "sending"),
        ("m4", "failed"),
    ] {
        w.star(id, state);
    }
    w.star("m5", "queued");
    w.archive("m5", "queued");
    w.save((1..=6).map(inbox).collect());
    for id in ["m1", "m2", "m3", "m4"] {
        assert_eq!(w.shown(id), Some((true, vec!["INBOX"])), "{id}");
    }
    assert_eq!(w.shown("m5"), Some((true, vec!["Archive"])));
    assert_eq!(w.shown("m6"), Some((false, vec!["INBOX"])));

    // The server's own words about them, without the email.
    let id = |n: u32| format!("m{n}");
    let mut words: Vec<Change> = (1..=6)
        .map(|n| Change::Flags {
            remote_id: id(n),
            flags: Flags::default(),
        })
        .collect();
    words.extend((1..=6).map(|n| Change::Folders {
        remote_id: id(n),
        folders: vec!["INBOX".into()],
    }));
    w.save(words);
    assert_eq!(w.shown("m4"), Some((true, vec!["INBOX"])));
    assert_eq!(w.shown("m5"), Some((true, vec!["Archive"])));
    assert_eq!(w.shown("m6"), Some((false, vec!["INBOX"])));
}

/// A page has the moved Message under its new id: its row takes the id and the page saves on it.
#[test]
fn a_held_move_takes_its_new_id_from_the_page() {
    let mut w = world();
    w.fill(Waiting::HeldMoves, 100);
    w.save(vec![inbox(1)]);
    let row = |w: &World, id| {
        crate::local::by_remote_id(w.s.store.as_ref(), w.account, id)
            .unwrap()
            .map(|m| m.id)
    };
    let before = row(&w, "m1");
    w.archive("m1", "sending");
    w.star("m1", "queued");
    let header = "msg-1@mail.example.com";
    w.s.queue
        .hold(w.account, "m1", Some(header), Some("Archive".into()))
        .unwrap();

    let mut moved = new(1, &["Archive"], Flags::default(), None);
    if let Change::New(m) = &mut moved {
        m.remote_id = "u9".into();
    }
    w.save(vec![moved, inbox(2)]);
    assert_eq!(w.shown("m1"), None);
    assert_eq!(
        w.shown("u9"),
        Some((true, vec!["Archive"])),
        "the page puts the star that waits on top"
    );
    assert!(before.is_some());
    assert_eq!(row(&w, "u9"), before);
}

#[test]
fn a_full_sync_keeps_a_message_with_a_waiting_change_and_forgets_the_others() {
    let mut w = world();
    w.fill(Waiting::Changes, 100);
    w.save((1..=5).map(inbox).collect());
    for (id, state) in [
        ("m1", "queued"),
        ("m2", "held"),
        ("m3", "sending"),
        ("m4", "failed"),
    ] {
        w.star(id, state);
    }
    let ask = "INSERT INTO action_reconcile VALUES (?1, 'm1', 'flags', 1), (?1, 'm5', 'flags', 1)";
    w.s.queue.conn.execute(ask, [w.account.0]).unwrap();
    let ids: Vec<String> = (1..=5).map(|n| format!("m{n}")).collect();
    assert!(sweep_chunk(&mut w.s, w.account, &ids, &[], 0).unwrap());
    assert_eq!(
        w.s.store.remote_ids(w.account).unwrap(),
        ["m1", "m2", "m3", "m4"]
    );
    // Nobody can answer for m5 any more: without this each later sync asks for it.
    assert_eq!(w.s.queue.rechecks(w.account).unwrap(), ["m1"]);
}
