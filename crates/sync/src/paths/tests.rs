//! Every table of the queue file gets the new ids, and two rows can exchange theirs.

use hyperbox_conformance::engine::imap_account;
use hyperbox_conformance::mail::raw;
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_store::SqliteStore;
use rusqlite::types::Value;

use super::*;

/// Ids as IMAP has them, `<path>/<number>`. The cursor is the list of the paths.
struct Paths;

fn at<'a>(path: &str, folders: &'a [Pair]) -> Option<&'a str> {
    let found = folders.iter().find(|(old, _)| old == path);
    found.map(|(_, new)| new.as_str())
}

impl FolderPaths for Paths {
    fn moved<'a>(
        &'a self,
        _: &'a [String],
        _: &'a str,
        _: Change<'a>,
    ) -> BoxFuture<'a, Result<Vec<Pair>>> {
        unreachable!("the plan asks no server")
    }
    fn messages(&self, messages: &[String], folders: &[Pair]) -> Vec<Pair> {
        let new = |id: &String| {
            let (path, number) = id.rsplit_once('/')?;
            Some((id.clone(), format!("{}/{number}", at(path, folders)?)))
        };
        messages.iter().filter_map(new).collect()
    }
    fn cursor(&self, cursor: SyncCursor, folders: &[Pair]) -> SyncCursor {
        let paths = cursor.0.split(' ');
        let paths: Vec<_> = paths.map(|p| at(p, folders).unwrap_or(p)).collect();
        SyncCursor(paths.join(" "))
    }
    fn saved<'a>(&'a self, _: &'a [Pair]) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn pairs(all: &[(&str, &str)]) -> Vec<Pair> {
    let pair = |(old, new): &(&str, &str)| ((*old).to_owned(), (*new).to_owned());
    all.iter().map(pair).collect()
}

/// The whole rename.
fn all(moved: Vec<Pair>) -> Progress {
    Progress {
        moved,
        ends: true,
        ..Progress::default()
    }
}

/// `Work` with `Work/A` inside, and `Work2`. One Message is in each, and the row of a rename to
/// `Home` stands.
fn world() -> (State, AccountId, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let queue = Queue::open(&dir.path().join("q.sqlite3")).unwrap();
    let mut store = SqliteStore::in_memory().unwrap();
    let account = store.add_account(&imap_account()).unwrap();
    let paths = ["INBOX", "Work", "Work/A", "Work2"];
    let list = paths.map(|path| RemoteFolder::new(path, path, None));
    let folders = store.set_folders(account, &list).unwrap();
    for (n, folder) in folders.iter().enumerate() {
        let id = format!("{}/1", folder.remote_id);
        let (mut meta, body) =
            hyperbox_mime::parse(&raw(n as u32 + 1), account, &id, Some(1)).unwrap();
        meta.folders = vec![folder.id];
        store.upsert_message(&meta, &body).unwrap();
    }
    let cursor = SyncCursor("INBOX Work Work/A Work2".into());
    store.set_cursor(account, &cursor).unwrap();
    let row = "INSERT INTO folder_renames (account, remote_id, name) VALUES (?, 'Work', 'Home')";
    queue.conn.execute(row, [account.0]).unwrap();
    let store = Box::new(store);
    (State { store, queue }, account, dir)
}

/// The text of a column, one row after the other.
fn column(s: &State, table: &str, column: &str) -> Vec<String> {
    let sql = format!("SELECT {column} FROM {table} ORDER BY {column}");
    let mut read = s.queue.conn.prepare(&sql).unwrap();
    let rows = read.query_map([], |r| r.get(0)).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

/// Fills the other columns of a row, whatever they are.
fn insert(s: &State, table: &str, values: &[(&str, &str)]) {
    let conn = &s.queue.conn;
    let columns: Vec<(String, String, bool, bool)> = conn
        .prepare(&format!("SELECT name, type, \"notnull\" AND dflt_value IS NULL, pk FROM pragma_table_info('{table}')"))
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let mut names = Vec::new();
    let mut given: Vec<Value> = Vec::new();
    for (name, kind, needed, _) in columns {
        let value = match values.iter().find(|(column, _)| *column == name) {
            Some((_, value)) => Value::Text((*value).to_owned()),
            None if name == "account" => Value::Integer(1),
            None if !needed => continue,
            None if kind == "INTEGER" => Value::Integer(1),
            None if kind == "BLOB" => Value::Blob(Vec::new()),
            None => Value::Text("x".into()),
        };
        names.push(name);
        given.push(value);
    }
    let marks = vec!["?"; names.len()].join(",");
    let sql = format!("INSERT INTO {table} ({}) VALUES ({marks})", names.join(","));
    conn.execute(&sql, rusqlite::params_from_iter(given))
        .unwrap();
}

#[test]
fn each_table_has_the_new_ids_and_no_other_folder_changes() {
    let (mut s, account, _dir) = world();
    assert_eq!(account.0, 1);
    let conn = &s.queue.conn;
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    for (table, name, _) in MESSAGES {
        for (n, id) in ["Work/1", "Work/A/1", "Work2/1", "Old/Work/1"]
            .iter()
            .enumerate()
        {
            let key = format!("{n}");
            let mut row = vec![(name, *id)];
            match table {
                "actions" => row.extend([("job", "{}"), ("state", "queued")]),
                "draft_mirrors" | "draft_locations" => row.push(("key", &key)),
                _ => {}
            }
            insert(&s, table, &row);
        }
    }
    for (table, name, _) in FOLDERS {
        for (n, id) in ["Work", "Work/A", "Work2"].iter().enumerate() {
            let mut row = vec![(name, *id)];
            let key = format!("{name}{n}");
            if table == "deletes" || name != "remote_id" {
                row.push(("remote_id", &key));
            }
            insert(&s, table, &row);
        }
    }
    let conn = &s.queue.conn;
    for mail in ["remote:Work/1", "remote:Work2/1", "a@example.com"] {
        insert(&s, "invitation_mails", &[("mail", mail)]);
    }
    conn.execute("INSERT INTO full_sync VALUES (1, 4, 'Work Work2')", [])
        .unwrap();

    let moved = pairs(&[("Work", "Home"), ("Work/A", "Home/A")]);
    plan(&mut s, account, &Paths, all(moved)).unwrap();

    for (table, name, _) in MESSAGES {
        let mut ids = column(&s, table, name);
        ids.retain(|id| id.ends_with("/1"));
        let all = ["Home/1", "Home/A/1", "Old/Work/1", "Work2/1"];
        assert_eq!(ids, all, "{table}.{name}");
    }
    for (table, name, _) in FOLDERS {
        let which = format!(
            "(SELECT {name} FROM {table} WHERE {name} IN ('Work', 'Work/A', 'Work2', 'Home', 'Home/A'))"
        );
        assert_eq!(
            column(&s, &which, name),
            ["Home", "Home/A", "Work2"],
            "{table}.{name}"
        );
    }
    let mails = ["a@example.com", "remote:Home/1", "remote:Work2/1"];
    assert_eq!(column(&s, "invitation_mails", "mail"), mails);
    assert_eq!(column(&s, "full_sync", "cursor"), ["Home Work2"]);

    let plans = s.queue.rename_plans().unwrap();
    let (_, plan) = &plans[0];
    assert_eq!(
        plan.folder_ids(),
        pairs(&[("Work", "Home"), ("Work/A", "Home/A")])
    );
    assert_eq!(
        plan.messages,
        pairs(&[("Work/1", "Home/1"), ("Work/A/1", "Home/A/1")])
    );
    assert_eq!(plan.cursor.as_ref().unwrap().0, "INBOX Home Home/A Work2");
    assert!(!plan.is_done(&s.store.folders(account).unwrap()));
}

/// A column of a later version that holds an id must come into [`MESSAGES`] or [`FOLDERS`].
#[test]
fn no_column_with_an_id_is_forgotten() {
    let (s, _, _dir) = world();
    let mut found = Vec::new();
    for table in column(
        &s,
        "sqlite_master",
        "CASE type WHEN 'table' THEN name ELSE '' END",
    ) {
        for name in column(&s, &format!("pragma_table_info('{table}')"), "name") {
            let id = [
                "remote_id",
                "remote",
                "location",
                "place",
                "copy",
                "parent",
                "old_parent",
                "back",
                "label",
            ];
            let known = MESSAGES.iter().chain(&FOLDERS);
            if id.contains(&name.as_str())
                && !known
                    .into_iter()
                    .any(|(t, c, _)| (*t, *c) == (&*table, &*name))
            {
                found.push(format!("{table}.{name}"));
            }
        }
    }
    // The `back` of an Undo has the ids of the store.
    let undo = found.iter().position(|c| c == "folder_change_items.back");
    found.remove(undo.unwrap());
    // `plan` empties the journal `action_edits` first. The old id says which rename it is, and
    // `move_keys` has the ids of Microsoft Graph.
    let others = ["action_edits", "folder_renames", "move_keys"];
    assert_eq!(found, others.map(|table| format!("{table}.remote_id")));
}

#[test]
fn the_jobs_and_what_is_finished_name_the_new_ids() {
    let (mut s, account, _dir) = world();
    let moves = |id: &str| Action::Move {
        remote_id: id.into(),
        add: vec!["Work/A".into(), "Work2".into()],
        remove: vec!["Work".into()],
    };
    let jobs = [
        Job::Apply(moves("Work2/1")),
        Job::Apply(Action::Delete {
            remote_id: "Work/1".into(),
        }),
        Job::Append {
            folder: "Work/A".into(),
            flags: Default::default(),
        },
        Job::Moved {
            folder: Some("Work".into()),
            found: false,
        },
    ];
    for job in &jobs {
        insert(
            &s,
            "actions",
            &[("job", &json(job).unwrap()), ("state", "held")],
        );
    }
    let action = json(&moves("Work/1")).unwrap();
    insert(
        &s,
        "finished",
        &[("remote_id", "Work/1"), ("action", &action)],
    );
    let meta = s
        .store
        .threads_for_remote(account, &["Work/1".into()])
        .unwrap()[0];
    let kept = s.store.thread(meta).unwrap().remove(0);
    insert(
        &s,
        "deletes",
        &[
            ("remote_id", "Work/1"),
            ("state", "wait"),
            ("message", &json(&kept).unwrap()),
        ],
    );
    let label = |id: &str, parent: &str| Label {
        folder: RemoteFolder {
            parent: Some(parent.into()),
            ..RemoteFolder::new(id, "A", None)
        },
        id: FolderId(1),
    };
    let labels = json(&[label("Work/A", "Work"), label("Work2/A", "Work2")]).unwrap();
    insert(&s, "label_deletes", &[("labels", &labels)]);
    let removal = json(&["Work", "Work/A", "Work2"]).unwrap();
    insert(&s, "folder_removals", &[("folders", &removal)]);

    plan(
        &mut s,
        account,
        &Paths,
        all(pairs(&[("Work", "Home"), ("Work/A", "Home/A")])),
    )
    .unwrap();

    let moved = |id: &str| Action::Move {
        remote_id: id.into(),
        add: vec!["Home/A".into(), "Work2".into()],
        remove: vec!["Home".into()],
    };
    let wanted = [
        Job::Apply(moved("Work2/1")),
        Job::Apply(Action::Delete {
            remote_id: "Home/1".into(),
        }),
        Job::Append {
            folder: "Home/A".into(),
            flags: Default::default(),
        },
        Job::Moved {
            folder: Some("Home".into()),
            found: false,
        },
    ];
    let mut wanted: Vec<String> = wanted.iter().map(|job| json(job).unwrap()).collect();
    wanted.sort();
    assert_eq!(column(&s, "actions", "job"), wanted);
    assert_eq!(
        column(&s, "finished", "action"),
        [json(&moved("Home/1")).unwrap()]
    );
    let kept: (MessageMeta, MessageBody) = parse(&column(&s, "deletes", "message")[0]).unwrap();
    assert_eq!(kept.0.remote_id, "Home/1");
    let labels = json(&[label("Home/A", "Home"), label("Work2/A", "Work2")]).unwrap();
    assert_eq!(column(&s, "label_deletes", "labels"), [labels]);
    let removal = json(&["Home", "Home/A", "Work2"]).unwrap();
    assert_eq!(column(&s, "folder_removals", "folders"), [removal]);
}

/// The store knows a Folder `Work2` from before, which is gone on the server.
#[test]
fn a_taken_path_exchanges_its_ids() {
    let (mut s, account, _dir) = world();
    for id in ["Work/1", "Work2/1"] {
        insert(&s, "action_bases", &[("remote_id", id), ("flags", id)]);
        insert(&s, "draft_mirrors", &[("location", id), ("key", id)]);
    }
    let before = s.store.folders(account).unwrap();
    plan(&mut s, account, &Paths, all(pairs(&[("Work", "Work2")]))).unwrap();
    let bases = column(&s, "action_bases", "remote_id || ' ' || flags");
    assert_eq!(bases, ["Work/1 Work2/1", "Work2/1 Work/1"]);
    let drafts = column(&s, "draft_mirrors", "location || ' ' || key");
    assert_eq!(drafts, ["Work/1 Work2/1", "Work2/1 Work/1"]);

    let (_, plan) = s.queue.rename_plans().unwrap().remove(0);
    let id = |path: &str| before.iter().find(|f| f.remote_id == path).unwrap().id;
    assert_eq!(
        plan.folders,
        [
            (id("Work"), "Work".to_owned(), "Work2".to_owned()),
            (id("Work2"), "Work2".to_owned(), "Work".to_owned()),
        ]
    );
    assert_eq!(
        plan.messages,
        pairs(&[("Work/1", "Work2/1"), ("Work2/1", "Work/1")])
    );
    assert_eq!(plan.cursor.unwrap().0, "INBOX Work2 Work/A Work");
}

/// A full disk, or a stop, before the plan is saved: the whole file has the old ids.
#[test]
fn the_ids_change_only_with_the_plan() {
    let (mut s, account, _dir) = world();
    insert(&s, "seen", &[("remote_id", "Work/1")]);
    let job = json(&Job::Apply(Action::Delete {
        remote_id: "Work/1".into(),
    }));
    insert(&s, "actions", &[("job", &job.unwrap()), ("state", "held")]);
    let jobs = column(&s, "actions", "job");
    let stop = "CREATE TRIGGER stop BEFORE UPDATE ON folder_renames
                BEGIN SELECT RAISE(ABORT, 'full'); END;";
    s.queue.conn.execute_batch(stop).unwrap();
    let moved = || pairs(&[("Work", "Home"), ("Work/A", "Home/A")]);
    assert!(plan(&mut s, account, &Paths, all(moved())).is_err());
    assert_eq!(column(&s, "seen", "remote_id"), ["Work/1"]);
    assert_eq!(column(&s, "actions", "job"), jobs);
    assert_eq!(s.queue.rename_plans().unwrap(), []);

    s.queue.conn.execute_batch("DROP TRIGGER stop").unwrap();
    plan(&mut s, account, &Paths, all(moved())).unwrap();
    assert_eq!(column(&s, "seen", "remote_id"), ["Home/1"]);
    assert_eq!(s.queue.rename_plans().unwrap().len(), 1);
}

#[test]
fn a_waiting_rename_of_an_older_version_stays() {
    let (s, _, dir) = world();
    let old = "DROP TABLE no_folder_in_trash; DROP TABLE folder_removals;
               ALTER TABLE folder_renames DROP COLUMN plan; PRAGMA user_version = 26;";
    s.queue.conn.execute_batch(old).unwrap();
    drop(s);
    let queue = Queue::open(&dir.path().join("q.sqlite3")).unwrap();
    let row = "SELECT remote_id || ' ' || name || ' ' || (plan IS NULL) FROM folder_renames";
    let row: String = queue.conn.query_row(row, [], |r| r.get(0)).unwrap();
    assert_eq!(row, "Work Home 1");
}

/// The path of each Folder in the store, by its id.
fn stored(s: &State, account: AccountId) -> Vec<(FolderId, String, String)> {
    let folders = s.store.folders(account).unwrap().into_iter();
    folders.map(|f| (f.id, f.remote_id, f.name)).collect()
}

/// A stop after the plan and before the store, and one after the store and before the row goes.
#[test]
fn a_stop_between_the_two_files_exchanges_the_ids_once() {
    let (mut s, account, dir) = world();
    let before = stored(&s, account);
    let root = before.iter().find(|f| f.1 == "Work").unwrap().0;
    let old = before.iter().find(|f| f.1 == "Work2").unwrap().0;
    let progress = Progress {
        moved: pairs(&[("Work", "Work2")]),
        named: Some((root, "Work2".into())),
        ends: true,
        ..Progress::default()
    };
    plan(&mut s, account, &Paths, progress).unwrap();
    assert_eq!(stored(&s, account), before);

    let reopen = || Queue::open(&dir.path().join("q.sqlite3")).unwrap();
    s.queue = reopen();
    let stop = "CREATE TRIGGER stop BEFORE DELETE ON folder_renames
                BEGIN SELECT RAISE(ABORT, 'full'); END;";
    s.queue.conn.execute_batch(stop).unwrap();
    assert!(s.queue.recover_renames(s.store.as_mut()).is_err());
    assert!(s.queue.renames_pending);
    let after = stored(&s, account);
    assert!(after.contains(&(root, "Work2".into(), "Work2".into())));
    assert!(after.contains(&(old, "Work".into(), "Work2".into())));
    assert_eq!(
        s.store.cursor(account).unwrap().unwrap().0,
        "INBOX Work2 Work/A Work"
    );

    s.queue = reopen();
    assert!(s.queue.recover_renames(s.store.as_mut()).is_err());
    assert_eq!(stored(&s, account), after);
    s.queue.conn.execute_batch("DROP TRIGGER stop").unwrap();
    let events = s.queue.recover_renames(s.store.as_mut()).unwrap();
    assert_eq!(events, [Event::ThreadsChanged { account }]);
    assert_eq!(stored(&s, account), after);
    assert_eq!(s.queue.folder_rename(account).unwrap(), None);
    assert!(!s.queue.renames_pending);

    s.queue = reopen();
    assert_eq!(s.queue.recover_renames(s.store.as_mut()).unwrap(), []);
    assert_eq!(stored(&s, account), after);
}

#[test]
fn a_cut_off_rename_keeps_its_row() {
    let (mut s, account, _dir) = world();
    let progress = Progress {
        moved: pairs(&[("Work/A", "Home/A")]),
        ends: false,
        ..Progress::default()
    };
    plan(&mut s, account, &Paths, progress).unwrap();
    s.queue.recover_renames(s.store.as_mut()).unwrap();
    let wanted = ("Work".to_owned(), "Home".to_owned());
    assert_eq!(s.queue.folder_rename(account).unwrap(), Some(wanted));
    assert_eq!(s.queue.rename_plans().unwrap(), []);
    let paths: Vec<String> = stored(&s, account).into_iter().map(|f| f.1).collect();
    assert_eq!(paths, ["INBOX", "Work", "Home/A", "Work2"]);
}

#[test]
fn the_folder_for_archive_stays_the_chosen_one() {
    let (mut s, account, _dir) = world();
    let choose = |s: &mut State, id: &str| {
        let mut record = crate::local::account(s.store.as_ref(), account).unwrap();
        let chosen = Choice {
            id: id.into(),
            name: id.into(),
        };
        record.settings = with_choice(&record.settings, Some(&chosen));
        s.store.update_account(&record).unwrap();
    };
    let chosen = |s: &State| {
        let record = crate::local::account(s.store.as_ref(), account).unwrap();
        choice(&record.settings).unwrap()
    };
    choose(&mut s, "Work/A");
    let moved = || pairs(&[("Work", "Home"), ("Work/A", "Home/A")]);
    plan(&mut s, account, &Paths, all(moved())).unwrap();
    let events = s.queue.recover_renames(s.store.as_mut()).unwrap();
    assert!(events.contains(&Event::AccountChanged { account }));
    assert_eq!(chosen(&s).id, "Home/A");

    choose(&mut s, "INBOX");
    let back = pairs(&[("Home", "Work"), ("Home/A", "Work/A")]);
    let row = "INSERT INTO folder_renames (account, remote_id, name) VALUES (?, 'Home', 'Work')";
    s.queue.conn.execute(row, [account.0]).unwrap();
    plan(&mut s, account, &Paths, all(back)).unwrap();
    let events = s.queue.recover_renames(s.store.as_mut()).unwrap();
    assert_eq!(events, [Event::ThreadsChanged { account }]);
    assert_eq!(chosen(&s).id, "INBOX");
}

/// `folder` goes into `parent`, as the person asks for it.
fn move_to(s: &mut State, account: AccountId, folder: &str, parent: Option<&str>) {
    let all = s.store.folders(account).unwrap();
    let id = |path: &str| all.iter().find(|f| f.remote_id == path).unwrap().id;
    folder_moves::start(s, account, id(folder), parent.map(id)).unwrap();
}

/// The moves that wait: the folder, its place on the server, and the one that it goes to.
fn moves(s: &State) -> Vec<(String, Option<String>, Option<String>, bool)> {
    let sql = "SELECT remote_id, old_parent, parent, sent FROM folder_moves ORDER BY id";
    let mut read = s.queue.conn.prepare(sql).unwrap();
    let row = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
    let rows = read.query_map([], row).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

/// `Work` went out to `Work2`, and the server has it there when `arrives`.
fn sent_move(s: &mut State, account: AccountId, later: Option<Option<&str>>, arrives: bool) {
    let conn = &s.queue.conn;
    conn.execute("DELETE FROM folder_renames", []).unwrap();
    move_to(s, account, "Work", Some("Work2"));
    let conn = &s.queue.conn;
    conn.execute("UPDATE folder_moves SET sent = 1", [])
        .unwrap();
    move_to(s, account, "Work/A", Some("INBOX"));
    if let Some(later) = later {
        move_to(s, account, "Work", later);
    }
    let sent = folder_moves::sent_by_path(s, account).unwrap();
    let inside = ("Work/A", "Work2/Work/A");
    let (moved, arrived) = if arrives {
        (pairs(&[("Work", "Work2/Work"), inside]), sent)
    } else {
        (pairs(&[inside]), None)
    };
    let progress = Progress {
        moved,
        ends: true,
        arrived,
        ..Progress::default()
    };
    plan(s, account, &Paths, progress).unwrap();
    s.queue.recover_renames(s.store.as_mut()).unwrap();
}

fn row(
    path: &str,
    old: Option<&str>,
    new: Option<&str>,
    sent: bool,
) -> (String, Option<String>, Option<String>, bool) {
    let text = |id: Option<&str>| id.map(str::to_owned);
    (path.to_owned(), text(old), text(new), sent)
}

#[test]
fn a_move_that_arrived_ends_and_the_others_name_the_new_ids() {
    let (mut s, account, _dir) = world();
    let before = s.store.folders(account).unwrap();
    sent_move(&mut s, account, None, true);
    assert_eq!(moves(&s), [row("Work2/Work/A", None, Some("INBOX"), false)]);
    let after = s.store.folders(account).unwrap();
    for (old, new) in [
        ("Work", "Work2/Work"),
        ("Work/A", "Work2/Work/A"),
        ("Work2", "Work2"),
    ] {
        let id = |all: &[Folder], path: &str| all.iter().find(|f| f.remote_id == path).unwrap().id;
        assert_eq!(id(&after, new), id(&before, old), "{old}");
    }
    assert!(s.queue.folder_rename(account).unwrap().is_none());
}

#[test]
fn a_later_place_is_a_new_move_from_the_place_that_went_out() {
    for later in [None, Some("INBOX")] {
        let (mut s, account, _dir) = world();
        sent_move(&mut s, account, Some(later), true);
        assert_eq!(moves(&s)[0], row("Work2/Work", Some("Work2"), later, false));
        let all = s.store.folders(account).unwrap();
        let work = all.iter().find(|f| f.remote_id == "Work2/Work").unwrap();
        let place = all.iter().find(|f| Some(f.id) == work.parent);
        assert_eq!(place.map(|f| &*f.remote_id), later);
    }
}

#[test]
fn half_of_a_move_keeps_its_row() {
    let (mut s, account, _dir) = world();
    sent_move(&mut s, account, None, false);
    assert_eq!(
        moves(&s),
        [
            row("Work", None, Some("Work2"), true),
            row("Work2/Work/A", None, Some("INBOX"), false)
        ]
    );
    assert!(s.queue.folder_rename(account).unwrap().is_none());
}
