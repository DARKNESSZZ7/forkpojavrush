//! Delete a folder on a server that takes no folder into Trash: its emails go to Trash in groups,
//! and then the empty folders go. No email may be lost, wherever the work stops.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::model::{Account, AccountId, Flags, FolderRole};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Change, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, DeletedFolder, Engine, Event};

/// "Work" with "2026" with "May" inside. Beside it "Clients" and "Travel".
const TREE: [&str; 3] = ["Work", "2026", "May"];

fn folders(trash_takes_folders: bool) -> Vec<RemoteFolder> {
    let mut list = imap_folders();
    for f in &mut list {
        if f.role == Some(FolderRole::Trash) {
            f.rights.add_folder = trash_takes_folders;
        }
    }
    list.push(folder("Work", "Work", None));
    list.push(inside("2026", "2026", "Work"));
    list.push(inside("May", "May", "2026"));
    list.push(folder("Clients", "Clients", None));
    list
}

fn inside(id: &str, name: &str, parent: &str) -> RemoteFolder {
    RemoteFolder {
        parent: Some(parent.into()),
        ..folder(id, name, None)
    }
}

/// One in the Inbox and one in "Clients", which stay, then the emails 10 to `last` in the tree, in
/// turn. The store has the ones below 50, and one of them is a draft.
fn mail(last: u32) -> (Vec<Change>, Vec<Change>) {
    let tree = |n: u32| {
        let flags = Flags {
            draft: n == 11,
            ..Flags::default()
        };
        new(n, &[TREE[n as usize % 3]], flags, None)
    };
    let mut here = vec![inbox(1), new(2, &["Clients"], Flags::default(), None)];
    here.extend((10..=last.min(49)).map(tree));
    (here, (50..=last).map(tree).collect())
}

fn server(trash_takes_folders: bool, last: u32) -> Arc<Fake> {
    let fake = Fake::new(folders(trash_takes_folders));
    let (here, others) = mail(last);
    fake.page(here, "c1", false);
    fake.seed(&others);
    fake.script().groups = true;
    fake
}

async fn synced_on(account: Account, fake: Arc<Fake>) -> Setup {
    let t = setup(account, fake).await;
    t.start();
    run_for(1).await;
    t
}

/// Trash takes no folder, and the server says so.
async fn synced() -> Setup {
    synced_on(imap_account(), server(false, 60)).await
}

async fn delete(t: &Setup, id: &str) -> DeletedFolder {
    let folder = t.folder_id(id).await;
    t.engine.delete_folder(t.account, folder).await.unwrap()
}

async fn undo(t: &Setup, deleted: &DeletedFolder) -> Result<()> {
    let ids = t.engine.restore_folder(t.account, deleted).await?;
    assert!(ids.is_empty(), "the ids stay");
    Ok(())
}

/// The toast with Undo is gone.
async fn end_undo(t: &Setup, deleted: &DeletedFolder) {
    let over = t.engine.end_folder_undo(t.account, deleted);
    over.await.unwrap();
}

async fn delete_for_good(t: &Setup, id: &str) {
    let deleted = delete(t, id).await;
    end_undo(t, &deleted).await;
}

/// The name and the place that the app shows, as "place/name".
async fn shown(engine: &Engine, account: AccountId, id: &str) -> String {
    let all = engine.read(move |s| s.folders(account)).await.unwrap();
    let Some(row) = all.iter().find(|f| f.remote_id == id) else {
        return "gone".into();
    };
    match all.iter().find(|f| Some(f.id) == row.parent) {
        Some(parent) => format!("{}/{}", parent.remote_id, row.name),
        None => row.name.clone(),
    }
}

async fn shows(t: &Setup, id: &str) -> String {
    shown(&t.engine, t.account, id).await
}

/// The folders of the tree that the server has.
fn on_server(fake: &Fake) -> Vec<String> {
    let script = fake.script();
    let ids = script.folders.iter().map(|f| f.remote_id.clone());
    ids.filter(|id| TREE.contains(&&**id)).collect()
}

/// How many emails the server has in one of these folders.
fn count(s: &Script, folders: &[&str]) -> usize {
    let is_in = |m: &&Remote| m.folders.iter().any(|f| folders.contains(&f.as_str()));
    s.server.values().filter(is_in).count()
}

/// Every email is on the server, and each one of the tree is in Trash and nowhere else.
fn assert_all_in_trash(fake: &Fake, last: u32) {
    let script = fake.script();
    for n in 10..=last {
        let email = script.server.get(&format!("m{n}"));
        let email = email.unwrap_or_else(|| panic!("m{n} is lost"));
        assert_eq!(email.folders, ["Trash"], "m{n}");
    }
    assert_eq!(script.server["m1"].folders, ["INBOX"]);
    assert_eq!(script.server["m2"].folders, ["Clients"]);
}

/// The store says the same as the server.
async fn assert_here_as_there(t: &Setup) {
    let there = t.fake.listing();
    for row in stored(&t.engine, t.account).await {
        assert!(there.contains(&row), "only here: {row}");
    }
}

fn waiting(dir: &tempfile::TempDir) -> i64 {
    let queue = rusqlite::Connection::open(dir.path().join("queue.sqlite3")).unwrap();
    queue
        .query_row("SELECT count(*) FROM folder_moves", [], |r| r.get(0))
        .unwrap()
}

/// The names of the folders whose delete the server refused.
fn refused(events: &[Event]) -> Vec<String> {
    let name = |e: &Event| match e {
        Event::FolderDeleteRefused { name, .. } => Some(name.clone()),
        _ => None,
    };
    events.iter().filter_map(name).collect()
}

/// What no delete asks the server while the person can undo it.
fn asked(fake: &Fake) -> Vec<&'static str> {
    let changes = [
        "apply",
        "apply_all",
        "delete_folder",
        "trash_folder",
        "move_folder",
    ];
    let script = fake.script();
    let calls = script.calls.iter().map(|(name, _)| *name);
    calls.filter(|name| changes.contains(name)).collect()
}

/// Until this is true at the server.
async fn until(fake: &Fake, what: &str, is: impl Fn(&Script) -> bool) {
    for _ in 0..50_000 {
        if is(&fake.script()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

fn empty(s: &Script) -> bool {
    count(s, &TREE) == 0
}

fn change_folder(s: &mut Script, id: &str, change: impl Fn(&mut RemoteFolder)) {
    change(s.folders.iter_mut().find(|f| f.remote_id == id).unwrap());
}

fn arrives(s: &mut Script, n: u32, folder: &str) {
    let email = Remote {
        raw: raw(n),
        flags: Flags::default(),
        folders: vec![folder.into()],
        thread: None,
    };
    s.server.insert(format!("m{n}"), email);
}

/// Another device does this right before the next call of this name.
fn before(fake: &Fake, call: &'static str, change: impl FnOnce(&mut Script) + Send + 'static) {
    fake.script().before = Some(Before {
        call,
        change: Box::new(change),
    });
}

#[tokio::test(start_paused = true)]
async fn the_emails_go_to_trash_and_then_the_empty_folders() {
    let mut t = synced_on(imap_account(), server(false, 300)).await;
    let deleted = delete(&t, "Work").await;
    assert!(deleted.groups.is_some() && deleted.labels.is_none());
    assert_eq!(shows(&t, "Work").await, "Trash/Work", "at once");
    assert_eq!(shows(&t, "May").await, "2026/May");
    run_for(60).await;
    t.engine.wake(t.account);
    run_for(1).await;
    assert_eq!(shows(&t, "Work").await, "Trash/Work", "a list keeps it");
    assert!(asked(&t.fake).is_empty(), "Undo is still there");

    t.events();
    end_undo(&t, &deleted).await;
    run_for(60).await;
    assert!(on_server(&t.fake).is_empty());
    assert_all_in_trash(&t.fake, 300);
    assert_here_as_there(&t).await;
    let removals = t.fake.script().removals.clone();
    assert!(
        removals.ends_with(
            &TREE
                .map(str::to_owned)
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
        )
    );
    for id in TREE {
        assert_eq!(shows(&t, id).await, "gone");
    }
    assert_eq!(waiting(&t.dir), 0);
    let events = t.events();
    assert!(refused(&events).is_empty() && !action_failed(&events));
    assert!(t.engine.large_changes().await.unwrap().is_empty());
    assert!(
        t.fake.script().trashed.is_empty(),
        "it asks for no folder in Trash"
    );
}

#[tokio::test(start_paused = true)]
async fn an_inner_folder_goes_alone_and_an_empty_one_moves_nothing() {
    let t = synced().await;
    delete_for_good(&t, "2026").await;
    run_for(60).await;
    assert_eq!(on_server(&t.fake), ["Work"]);
    assert_eq!(count(&t.fake.script(), &["Work"]), 17);
    t.fake.script().calls.clear();
    delete_for_good(&t, "Travel").await;
    run_for(60).await;
    assert_eq!(shows(&t, "Travel").await, "gone");
    assert_eq!(asked(&t.fake), ["delete_folder"]);
}

#[tokio::test(start_paused = true)]
async fn undo_asks_the_server_nothing() {
    for id in ["Work", "2026"] {
        let t = synced().await;
        let (place, there) = (shows(&t, id).await, t.fake.listing());
        let deleted = delete(&t, id).await;
        run_for(60).await;
        undo(&t, &deleted).await.unwrap();
        // The app says it all the same when the toast goes.
        end_undo(&t, &deleted).await;
        assert_eq!(shows(&t, id).await, place);
        run_for(900).await;
        assert!(asked(&t.fake).is_empty());
        assert_eq!((t.fake.listing(), waiting(&t.dir)), (there, 0));
        assert_eq!(shows(&t, id).await, place);
    }
}

#[tokio::test(start_paused = true)]
async fn there_is_no_undo_once_the_emails_go() {
    let t = synced().await;
    t.fake.script().apply_delay = Some(Duration::from_secs(3));
    let deleted = delete(&t, "Work").await;
    end_undo(&t, &deleted).await;
    run_for(1).await;
    let answer = undo(&t, &deleted).await;
    assert!(matches!(answer, Err(Error::Rejected(_))), "{answer:?}");
    let (work, clients) = (t.folder_id("Work").await, t.folder_id("Clients").await);
    let moved = t.engine.move_folder(t.account, work, Some(clients)).await;
    assert!(matches!(moved, Err(Error::Rejected(_))), "{moved:?}");
    // One email in each request, as the server is so slow.
    run_for(300).await;
    assert!(on_server(&t.fake).is_empty());
    assert_all_in_trash(&t.fake, 60);
}

/// The person drags the folder out of Trash while the delete waits.
#[tokio::test(start_paused = true)]
async fn a_move_takes_the_place_of_the_delete() {
    let t = synced().await;
    let deleted = delete(&t, "Work").await;
    let (work, clients) = (t.folder_id("Work").await, t.folder_id("Clients").await);
    let moved = t.engine.move_folder(t.account, work, Some(clients)).await;
    moved.unwrap();
    end_undo(&t, &deleted).await;
    run_for(900).await;
    assert_eq!(asked(&t.fake), ["move_folder"]);
    assert_eq!(shows(&t, "Work").await, "Clients/Work");
    assert_eq!(count(&t.fake.script(), &TREE), 51);
    assert_eq!(waiting(&t.dir), 0);
}

#[tokio::test(start_paused = true)]
async fn the_delete_goes_out_when_the_app_never_says_that_undo_is_over() {
    let t = synced().await;
    delete(&t, "Work").await;
    run_for(200).await;
    assert!(asked(&t.fake).is_empty());
    run_for(200).await;
    assert!(on_server(&t.fake).is_empty());
    assert_all_in_trash(&t.fake, 60);
}

/// A stop after each kind of step: the delete waits, some emails went, all went, a folder went.
#[tokio::test(start_paused = true)]
async fn a_restart_goes_on_from_each_step() {
    type Step = (&'static str, fn(&Script) -> bool);
    let steps: [Step; 5] = [
        ("it waits for its undo", |_| true),
        ("the first emails", |s| count(s, &["Trash"]) > 0),
        ("most emails", |s| count(s, &TREE) < 500),
        ("all emails", empty),
        ("the first folder", |s| {
            s.folders.iter().all(|f| f.remote_id != "May")
        }),
    ];
    for (n, (step, is)) in steps.into_iter().enumerate() {
        let fake = server(false, 1500);
        fake.script().imap = true;
        fake.script().apply_delay = Some(Duration::from_secs(1));
        let dir = tempfile::tempdir().unwrap();
        let open = async || {
            let queue = dir.path().join("queue.sqlite3");
            Engine::open(file_store(&dir), queue, DEFAULT_UNDO_WINDOW)
                .await
                .unwrap()
        };
        let engine = open().await;
        let account = engine.add_account(imap_account()).await.unwrap();
        let start = |engine: &Engine| {
            let session = Session::single(Arc::clone(&fake) as _);
            engine.start(account, session, DEFAULT_POLL).unwrap();
        };
        start(&engine);
        run_for(1).await;
        let all = engine.read(move |s| s.folders(account)).await.unwrap();
        let work = all.iter().find(|f| f.remote_id == "Work").unwrap().id;
        let deleted = engine.delete_folder(account, work).await.unwrap();
        if n > 0 {
            engine.end_folder_undo(account, &deleted).await.unwrap();
        }
        until(&fake, step, is).await;
        assert!(on_server(&fake).contains(&"Work".to_owned()), "{step}");
        assert_eq!(fake.script().server.len(), 1493, "{step}");
        engine.shutdown().await;

        let engine = open().await;
        assert_eq!(
            shown(&engine, account, "Work").await,
            "Trash/Work",
            "{step}"
        );
        start(&engine);
        run_for(300).await;
        assert!(on_server(&fake).is_empty(), "{step}");
        assert_all_in_trash(&fake, 1500);
        assert_eq!(waiting(&dir), 0, "{step}");
        assert_eq!(shown(&engine, account, "Work").await, "gone", "{step}");
        engine.shutdown().await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_connection_goes_in_the_middle() {
    type Step = (&'static str, fn(&Script) -> bool);
    let steps: [Step; 3] = [
        ("at the start", |_| true),
        ("some emails", |s| count(s, &["Trash"]) > 0),
        ("all emails", empty),
    ];
    for (step, is) in steps {
        let mut t = synced_on(imap_account(), server(false, 1500)).await;
        t.fake.script().apply_delay = Some(Duration::from_secs(1));
        let deleted = delete(&t, "Work").await;
        if step == "at the start" {
            t.fake.script().down = Some(Error::Offline("no network".into()));
        }
        end_undo(&t, &deleted).await;
        until(&t.fake, step, is).await;
        t.fake.script().down = Some(Error::Offline("no network".into()));
        run_for(3600).await;
        assert!(on_server(&t.fake).contains(&"Work".to_owned()), "{step}");
        t.fake.script().down = None;
        t.engine.wake(t.account);
        run_for(600).await;
        assert!(on_server(&t.fake).is_empty(), "{step}");
        assert_all_in_trash(&t.fake, 1500);
        assert!(refused(&t.events()).is_empty(), "{step}");
        assert_eq!(waiting(&t.dir), 0, "{step}");
    }
}

/// The server did it, and nobody heard the answer: of a group, and of a deleted folder.
#[tokio::test(start_paused = true)]
async fn a_lost_answer_changes_nothing_at_the_end() {
    for folder in [false, true] {
        let mut t = synced().await;
        if !folder {
            t.fake.script().lose_next_answer = true;
        }
        delete_for_good(&t, "Work").await;
        if folder {
            until(&t.fake, "no emails", empty).await;
            t.fake.script().lose_next_answer = true;
        }
        run_for(900).await;
        assert!(!t.fake.script().lose_next_answer);
        assert!(on_server(&t.fake).is_empty(), "{folder}");
        assert_all_in_trash(&t.fake, 60);
        assert!(refused(&t.events()).is_empty());
        assert_eq!(waiting(&t.dir), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn a_busy_server_is_asked_again() {
    let mut t = synced().await;
    delete_for_good(&t, "Work").await;
    until(&t.fake, "no emails", empty).await;
    let busy = Error::Server {
        message: "503".into(),
        retry_after: Some(20),
    };
    t.fake.script().removal_answers = [Err(busy.clone()), Ok(()), Err(busy)].into();
    run_for(600).await;
    assert!(on_server(&t.fake).is_empty());
    assert_all_in_trash(&t.fake, 60);
    assert!(refused(&t.events()).is_empty());
}

/// An email comes into a folder that is empty, right before the server deletes it.
#[tokio::test(start_paused = true)]
async fn a_new_email_goes_to_trash_too() {
    for folder in ["May", "Work"] {
        let t = synced().await;
        delete_for_good(&t, "Work").await;
        until(&t.fake, "no emails", empty).await;
        before(&t.fake, "delete_folder", move |s| arrives(s, 900, folder));
        run_for(120).await;
        assert!(on_server(&t.fake).is_empty(), "{folder}");
        assert_all_in_trash(&t.fake, 60);
        assert_eq!(
            t.fake.script().server["m900"].folders,
            ["Trash"],
            "{folder}"
        );
        assert_here_as_there(&t).await;
    }
}

/// Another device makes a folder inside while the emails go.
#[tokio::test(start_paused = true)]
async fn a_new_folder_inside_goes_with_its_emails() {
    let t = synced().await;
    delete_for_good(&t, "Work").await;
    until(&t.fake, "no emails", empty).await;
    before(&t.fake, "folders", |s| {
        s.folders.push(inside("June", "June", "2026"));
        arrives(s, 900, "June");
    });
    run_for(120).await;
    assert!(on_server(&t.fake).is_empty());
    assert!(
        t.fake
            .script()
            .folders
            .iter()
            .all(|f| f.remote_id != "June")
    );
    assert_all_in_trash(&t.fake, 60);
    assert_eq!(t.fake.script().server["m900"].folders, ["Trash"]);
}

/// Another device takes an inner folder out: it is not in the deleted folder any more.
#[tokio::test(start_paused = true)]
async fn a_folder_that_left_it_stays_with_its_emails() {
    for late in [false, true] {
        let t = synced().await;
        let deleted = delete(&t, "Work").await;
        let leaves = |s: &mut Script| change_folder(s, "2026", |f| f.parent = None);
        if late {
            before(&t.fake, "folders", leaves);
        } else {
            leaves(&mut t.fake.script());
        }
        end_undo(&t, &deleted).await;
        run_for(120).await;
        assert_eq!(on_server(&t.fake), ["2026", "May"], "{late}");
        assert_eq!(count(&t.fake.script(), &["2026", "May"]), 34);
        t.engine.wake(t.account);
        run_for(1).await;
        assert_eq!(shows(&t, "2026").await, "2026");
        assert_eq!(shows(&t, "Work").await, "gone");
    }
}

/// The person took the inner folder out before the delete, and the server did not do it yet.
#[tokio::test(start_paused = true)]
async fn a_move_out_of_it_goes_first() {
    let t = synced().await;
    let busy = || {
        Err(Error::Server {
            message: "503".into(),
            retry_after: Some(30),
        })
    };
    t.fake.script().move_answers = [busy(), busy()].into();
    let inner = t.folder_id("2026").await;
    let moved = t.engine.move_folder(t.account, inner, None).await;
    moved.unwrap();
    delete_for_good(&t, "Work").await;
    run_for(10).await;
    assert_eq!(on_server(&t.fake), TREE, "the move waits");
    assert_eq!(count(&t.fake.script(), &TREE), 51);
    run_for(600).await;
    assert_eq!(on_server(&t.fake), ["2026", "May"]);
    assert_eq!(count(&t.fake.script(), &["2026", "May"]), 34);
    assert_eq!(shows(&t, "2026").await, "2026");
}

/// Another device deletes or renames the folder during the delete.
#[tokio::test(start_paused = true)]
async fn another_device_changes_the_same_folder() {
    for gone in [true, false] {
        let mut t = synced().await;
        t.fake.script().apply_delay = Some(Duration::from_secs(1));
        let deleted = delete(&t, "Work").await;
        end_undo(&t, &deleted).await;
        until(&t.fake, "the first emails", |s| count(s, &["Trash"]) > 0).await;
        {
            let mut script = t.fake.script();
            if gone {
                script.folders.retain(|f| !TREE.contains(&&*f.remote_id));
                let ours = |m: &mut Remote| !TREE.contains(&&*m.folders[0]);
                script.server.retain(|_, m| ours(m));
            } else {
                change_folder(&mut script, "Work", |f| f.name = "Jobs".into());
            }
        }
        run_for(600).await;
        assert!(on_server(&t.fake).is_empty(), "{gone}");
        assert_eq!(shows(&t, "Work").await, "gone");
        assert_eq!(waiting(&t.dir), 0);
        assert!(refused(&t.events()).is_empty());
        if !gone {
            assert_all_in_trash(&t.fake, 60);
        }
    }
}

/// The person sees the folder in Trash, where "Delete forever" is, and its emails are not there.
#[tokio::test(start_paused = true)]
async fn nothing_goes_for_good_while_the_delete_waits() {
    let t = synced().await;
    let deleted = delete(&t, "Work").await;
    for id in TREE {
        let folder = t.folder_id(id).await;
        let answer = t.engine.folder_contents(t.account, folder).await;
        assert!(
            matches!(answer, Err(Error::Rejected(_))),
            "{id}: {answer:?}"
        );
    }
    end_undo(&t, &deleted).await;
    run_for(60).await;
    assert_all_in_trash(&t.fake, 60);
}

/// The server says only at the first delete that it takes no folder: the folder is back, and the
/// next delete goes the other way, also after a restart.
#[tokio::test(start_paused = true)]
async fn the_first_refusal_brings_the_folder_back_and_is_remembered() {
    let mut t = synced_on(imap_account(), server(true, 60)).await;
    let there = t.fake.listing();
    let no = Err(Error::Rejected("Permission denied".into()));
    t.fake.script().trash_answers = [no].into();
    let first = delete(&t, "Work").await;
    assert_eq!(first.groups, None);
    run_for(5).await;
    assert_eq!(shows(&t, "Work").await, "Work");
    assert_eq!(refused(&t.events()), ["Work"]);
    assert_eq!((t.fake.listing(), waiting(&t.dir)), (there, 0));
    let refuses = t.engine.without_folders_in_trash().await.unwrap();
    assert!(refuses.contains(&t.account));

    t.fake.script().calls.clear();
    let second = delete(&t, "Work").await;
    assert!(second.groups.is_some());
    run_for(60).await;
    assert!(asked(&t.fake).is_empty());
    end_undo(&t, &second).await;
    run_for(60).await;
    assert!(on_server(&t.fake).is_empty());
    assert_all_in_trash(&t.fake, 60);
    assert_eq!(t.fake.script().trashed, ["Work"], "only the first time");
}

/// Other refusals say nothing of the account.
#[tokio::test(start_paused = true)]
async fn a_busy_server_and_another_provider_are_not_remembered() {
    let gives_up = || {
        Err(Error::Server {
            message: "503".into(),
            retry_after: None,
        })
    };
    let refuses = || Err(Error::Rejected("no".into()));
    for (account, answer) in [(imap_account(), gives_up()), (outlook_account(), refuses())] {
        let mut t = synced_on(account, server(true, 60)).await;
        t.fake.script().trash_answers = vec![answer; 30].into();
        delete(&t, "Work").await;
        let mut events = Vec::new();
        for _ in 0..24 {
            run_for(600).await;
            events.extend(t.events());
        }
        assert_eq!(refused(&events), ["Work"]);
        let remembered = t.engine.without_folders_in_trash().await.unwrap();
        assert!(remembered.is_empty());
        t.fake.script().trash_answers.clear();
        assert_eq!(delete(&t, "Work").await.groups, None);
    }
}

/// An email that the server does not move keeps its folders, and the person hears it once.
#[tokio::test(start_paused = true)]
async fn an_email_that_cannot_go_keeps_its_folder() {
    let mut t = synced().await;
    let error = Error::Rejected("no".into());
    t.fake.script().apply_errors.insert("m12".into(), error);
    delete_for_good(&t, "Work").await;
    run_for(3600).await;
    // 12 is in "Work", so the folders inside went.
    assert_eq!(on_server(&t.fake), ["Work"]);
    assert_eq!(t.fake.script().server["m12"].folders, ["Work"]);
    assert_eq!(count(&t.fake.script(), &["Trash"]), 50);
    assert_eq!(shows(&t, "Work").await, "Work", "it is back");
    let events = t.events();
    assert_eq!(refused(&events), ["Work"]);
    let failures = events
        .iter()
        .filter(|e| matches!(e, Event::ActionFailed { .. }));
    assert_eq!(failures.count(), 0, "the refusal of the folder says it");
    assert_eq!(waiting(&t.dir), 0);
    let removals = t.fake.script().removals.len();
    run_for(3600).await;
    assert_eq!(t.fake.script().removals.len(), removals, "it is over");
}

/// The name belongs to the deleted folder until the server has deleted it.
#[tokio::test(start_paused = true)]
async fn a_new_folder_with_the_name_lets_the_delete_go() {
    let t = synced().await;
    delete(&t, "Work").await;
    let first = t.engine.create_folder(t.account, None, "work").await;
    assert!(first.is_err());
    assert!(t.fake.script().creates.is_empty());
    run_for(60).await;
    assert!(on_server(&t.fake).is_empty());
    let second = t.engine.create_folder(t.account, None, "work").await;
    assert_eq!(second.unwrap().name, "work");
    assert_all_in_trash(&t.fake, 60);
}

/// 5,000 emails go in a few calls, and a new email does not wait for them.
#[tokio::test(start_paused = true)]
async fn five_thousand_emails_go_in_a_few_calls_beside_new_mail() {
    let t = synced_on(imap_account(), server(false, 5009)).await;
    t.fake.script().apply_delay = Some(Duration::from_secs(1));
    let deleted = delete(&t, "Work").await;
    t.fake.script().calls.clear();
    end_undo(&t, &deleted).await;
    run_for(1).await;
    t.fake.page(vec![inbox(8000)], "c2", false);
    t.engine.wake(t.account);
    run_for(6).await;
    t.find(8000).await;
    let left = count(&t.fake.script(), &TREE);
    assert!(left > 0, "the new email came during the job");
    run_for(300).await;
    assert!(on_server(&t.fake).is_empty());
    assert_all_in_trash(&t.fake, 5009);
    let calls = t.fake.script().calls.len();
    assert!(calls < 200, "{calls} calls");
}
