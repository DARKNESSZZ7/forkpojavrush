//! Delete a folder in an account with real folders: it goes into Trash at once, and the undo takes
//! it out again at each moment.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::model::{AccountId, Folder};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{FolderRights, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::EXISTS;
use hyperbox_sync::{
    AccountState, DEFAULT_POLL, DEFAULT_UNDO_WINDOW, DeletedFolder, Engine, Event,
};

/// "Work" with "2026" inside, "Clients" and "Travel".
fn folders() -> Vec<RemoteFolder> {
    let mut list = imap_folders();
    list.push(folder("Work", "Work", None));
    list.push(inside("2026", "2026", "Work"));
    list.push(folder("Clients", "Clients", None));
    list
}

fn inside(id: &str, name: &str, parent: &str) -> RemoteFolder {
    RemoteFolder {
        parent: Some(parent.into()),
        ..folder(id, name, None)
    }
}

async fn synced_with(folders: Vec<RemoteFolder>) -> Setup {
    let fake = Fake::new(folders);
    fake.page(vec![inbox(1)], "c1", false);
    let t = setup(outlook_account(), fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn synced() -> Setup {
    synced_with(folders()).await
}

async fn sync_now(t: &Setup) {
    t.engine.wake(t.account);
    run_for(1).await;
}

async fn delete(t: &Setup, id: &str) -> Result<DeletedFolder> {
    let id = t.folder_id(id).await;
    t.engine.delete_folder(t.account, id).await
}

async fn undo(t: &Setup, deleted: &DeletedFolder) -> Result<()> {
    let ids = t.engine.restore_folder(t.account, deleted).await?;
    assert!(ids.is_empty(), "the ids stay");
    Ok(())
}

async fn all(engine: &Engine, account: AccountId) -> Vec<Folder> {
    engine.read(move |s| s.folders(account)).await.unwrap()
}

/// The name and the place that the app shows, as "place/name".
async fn shown(t: &Setup, id: &str) -> String {
    shown_in(&t.engine, t.account, id).await
}

async fn shown_in(engine: &Engine, account: AccountId, id: &str) -> String {
    let all = all(engine, account).await;
    let Some(row) = all.iter().find(|f| f.remote_id == id) else {
        return "gone".into();
    };
    match all.iter().find(|f| Some(f.id) == row.parent) {
        Some(parent) => format!("{}/{}", parent.remote_id, row.name),
        None => row.name.clone(),
    }
}

fn on_server(fake: &Fake, id: &str) -> String {
    let script = fake.script();
    let Some(row) = script.folders.iter().find(|f| f.remote_id == id) else {
        return "gone".into();
    };
    match &row.parent {
        Some(parent) => format!("{parent}/{}", row.name),
        None => row.name.clone(),
    }
}

fn change_on_server(fake: &Fake, id: &str, change: impl Fn(&mut RemoteFolder)) {
    let mut script = fake.script();
    change((script.folders.iter_mut().find(|f| f.remote_id == id)).unwrap());
}

/// The changes that the server got: deletes, then moves as "folder > parent", then renames as
/// "folder = name".
fn asked(fake: &Fake) -> Vec<String> {
    let script = fake.script();
    let moves = script.folder_moves.iter().map(|(id, parent)| {
        let parent = parent.as_deref().unwrap_or("top");
        format!("{id} > {parent}")
    });
    let renames = script.folder_renames.iter();
    let renames = renames.map(|(id, name)| format!("{id} = {name}"));
    script
        .trashed
        .iter()
        .cloned()
        .chain(moves)
        .chain(renames)
        .collect()
}

fn waiting(dir: &tempfile::TempDir) -> i64 {
    let queue = rusqlite::Connection::open(dir.path().join("queue.sqlite3")).unwrap();
    queue
        .query_row("SELECT count(*) FROM folder_moves", [], |r| r.get(0))
        .unwrap()
}

fn offline(t: &Setup, now: bool) {
    t.fake.script().down = now.then(|| Error::Offline("no network".into()));
}

/// The refused deletes and undos, by name.
fn refusals(events: &[Event]) -> Vec<String> {
    let refusal = |e: &Event| match e {
        Event::FolderDeleteRefused { name, .. } => Some(format!("delete {name}")),
        Event::FolderStaysInTrash { name, taken, .. } => Some(format!("undo {name} {taken}")),
        Event::FolderMoveRefused { name, .. } => Some(format!("move {name}")),
        _ => None,
    };
    events.iter().filter_map(refusal).collect()
}

fn no() -> Result<()> {
    Err(Error::Rejected("no".into()))
}

fn broken(retry_after: Option<u64>) -> Result<()> {
    Err(Error::Server {
        message: "503".into(),
        retry_after,
    })
}

#[tokio::test(start_paused = true)]
async fn a_folder_goes_into_trash_at_once_and_undo_takes_it_out() {
    let mut t = synced().await;
    let before = all(&t.engine, t.account).await;
    for id in ["Work", "2026"] {
        t.events();
        let place = shown(&t, id).await;
        let deleted = delete(&t, id).await.unwrap();
        assert_eq!(deleted.labels, None);
        assert!(shown(&t, id).await.starts_with("Trash/"));
        let changed = |e: &Event| matches!(e, Event::ThreadsChanged { .. });
        assert!(t.events().iter().any(changed));
        run_for(1).await;
        assert!(on_server(&t.fake, id).starts_with("Trash/"));
        sync_now(&t).await;
        assert!(shown(&t, id).await.starts_with("Trash/"));
        assert!(shown(&t, "2026").await.contains("2026"));

        undo(&t, &deleted).await.unwrap();
        assert_eq!(shown(&t, id).await, place);
        run_for(1).await;
        assert_eq!(on_server(&t.fake, id), place);
        sync_now(&t).await;
        assert_eq!(all(&t.engine, t.account).await, before);
    }
    assert_eq!(
        asked(&t.fake),
        ["Work", "2026", "Work > top", "2026 > Work"]
    );
    assert_eq!(waiting(&t.dir), 0);
    assert!(refusals(&t.events()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_has_to_stay_stays() {
    let mut list = folders();
    let closed = FolderRights {
        delete: false,
        ..FolderRights::all()
    };
    list.push(RemoteFolder {
        rights: closed,
        ..folder("closed", "Closed", None)
    });
    list.push(inside("old", "Old", "Trash"));
    for f in &mut list {
        if f.remote_id == "Archive" {
            f.parent = Some("Clients".into());
        }
    }
    let t = synced_with(list).await;
    for id in ["INBOX", "Trash", "closed", "old", "Clients"] {
        let answer = delete(&t, id).await;
        assert!(
            matches!(answer, Err(Error::Rejected(_))),
            "{id}: {answer:?}"
        );
    }
    run_for(1).await;
    assert!(asked(&t.fake).is_empty());
    assert_eq!(waiting(&t.dir), 0);
}

/// The server gives the folder another name in Trash, and a late list has the old one.
#[tokio::test(start_paused = true)]
async fn a_name_that_trash_has_changes_and_comes_back() {
    let mut list = folders();
    list.push(inside("old", "Work", "Trash"));
    let t = synced_with(list).await;
    let deleted = delete(&t, "Work").await.unwrap();
    assert_eq!(shown(&t, "Work").await, "Trash/Work");
    run_for(1).await;
    assert_eq!(on_server(&t.fake, "Work"), "Trash/Work 2");
    assert_eq!(shown(&t, "Work").await, "Trash/Work 2");
    for late in [None, Some("Trash".to_owned())] {
        change_on_server(&t.fake, "Work", |f| {
            f.parent.clone_from(&late);
            f.name = "Work".into();
        });
        sync_now(&t).await;
        assert_eq!(shown(&t, "Work").await, "Trash/Work 2", "{late:?}");
    }
    change_on_server(&t.fake, "Work", |f| f.name = "Work 2".into());
    sync_now(&t).await;

    // The undo waits, and a list has the place and the name in Trash.
    t.fake.script().move_answers = [broken(Some(30))].into();
    undo(&t, &deleted).await.unwrap();
    for _ in 0..2 {
        assert_eq!(shown(&t, "Work").await, "Work");
        sync_now(&t).await;
        assert_eq!(on_server(&t.fake, "Work"), "Trash/Work 2");
    }
    run_for(30).await;
    assert_eq!(on_server(&t.fake, "Work"), "Work");
    for (place, name) in [(Some("Trash"), "Work 2"), (None, "Work 2"), (None, "Work")] {
        change_on_server(&t.fake, "Work", |f| {
            f.parent = place.map(str::to_owned);
            f.name = name.into();
        });
        sync_now(&t).await;
        assert_eq!(shown(&t, "Work").await, "Work", "{place:?} {name}");
    }
    let twice = ["Work", "Work > top", "Work > top", "Work = Work"];
    assert_eq!(asked(&t.fake), twice);
}

#[tokio::test(start_paused = true)]
async fn undo_before_the_request_asks_nothing() {
    let t = synced().await;
    // An action of an email holds the line, so the delete does not go out.
    t.fake.script().apply_delay = Some(Duration::from_secs(5));
    let (thread, _) = t.find(1).await;
    let travel = t.folder_id("Travel").await;
    t.engine.move_thread(thread, travel, None).await.unwrap();
    run_for(1).await;
    let deleted = delete(&t, "Work").await.unwrap();
    assert_eq!(waiting(&t.dir), 1);
    undo(&t, &deleted).await.unwrap();
    assert_eq!(waiting(&t.dir), 0);
    run_for(20).await;
    assert!(asked(&t.fake).is_empty());
    assert_eq!(shown(&t, "Work").await, "Work");
}

#[tokio::test(start_paused = true)]
async fn undo_between_the_request_and_the_answer() {
    for lost in [false, true] {
        let mut list = folders();
        list.push(inside("old", "Work", "Trash"));
        let mut t = synced_with(list).await;
        {
            let mut script = t.fake.script();
            script.answer_delay = Some(Duration::from_secs(5));
            script.lose_next_answer = lost;
        }
        let deleted = delete(&t, "Work").await.unwrap();
        run_for(1).await;
        undo(&t, &deleted).await.unwrap();
        assert_eq!(shown(&t, "Work").await, "Work");
        run_for(60).await;
        sync_now(&t).await;
        assert_eq!(asked(&t.fake), ["Work", "Work > top", "Work = Work"]);
        assert_eq!(on_server(&t.fake, "Work"), "Work");
        assert_eq!(shown(&t, "Work").await, "Work");
        assert_eq!(waiting(&t.dir), 0);
        assert!(refusals(&t.events()).is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn delete_undo_and_delete_again() {
    for pause in [0, 1, 30] {
        let mut t = synced().await;
        t.fake.script().answer_delay = Some(Duration::from_secs(5));
        let deleted = delete(&t, "2026").await.unwrap();
        run_for(pause).await;
        undo(&t, &deleted).await.unwrap();
        run_for(pause).await;
        let again = delete(&t, "2026").await.unwrap();
        assert_eq!(again, deleted);
        run_for(60).await;
        sync_now(&t).await;
        assert_eq!(on_server(&t.fake, "2026"), "Trash/2026", "{pause}");
        assert_eq!(shown(&t, "2026").await, "Trash/2026");
        undo(&t, &again).await.unwrap();
        run_for(60).await;
        assert_eq!(on_server(&t.fake, "2026"), "Work/2026");
        assert_eq!(waiting(&t.dir), 0);
        assert!(refusals(&t.events()).is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn two_deletes_and_one_undo() {
    let t = synced().await;
    let travel = delete(&t, "Travel").await.unwrap();
    delete(&t, "Clients").await.unwrap();
    undo(&t, &travel).await.unwrap();
    run_for(1).await;
    sync_now(&t).await;
    assert_eq!(on_server(&t.fake, "Travel"), "Travel");
    assert_eq!(on_server(&t.fake, "Clients"), "Trash/Clients");
}

/// The place from before is in Trash too: the folder goes to the top level.
#[tokio::test(start_paused = true)]
async fn the_parent_goes_after_the_child() {
    let t = synced().await;
    let child = delete(&t, "2026").await.unwrap();
    let parent = delete(&t, "Work").await.unwrap();
    run_for(1).await;
    assert_eq!(on_server(&t.fake, "2026"), "Trash/2026");
    undo(&t, &child).await.unwrap();
    run_for(1).await;
    assert_eq!(on_server(&t.fake, "2026"), "2026");
    undo(&t, &parent).await.unwrap();
    run_for(1).await;
    assert_eq!(on_server(&t.fake, "Work"), "Work");
    sync_now(&t).await;
    assert_eq!(shown(&t, "2026").await, "2026");
}

#[tokio::test(start_paused = true)]
async fn undo_does_not_take_a_name_that_is_there_again() {
    let mut list = folders();
    list.push(inside("old", "Travel", "Trash"));
    let mut t = synced_with(list).await;
    let deleted = delete(&t, "Work").await.unwrap();
    run_for(1).await;
    let made = t.engine.create_folder(t.account, None, "Work").await;
    assert_eq!(made.unwrap().name, "Work");
    let refused = undo(&t, &deleted).await;
    assert_eq!(refused, Err(Error::Rejected(EXISTS.into())));
    assert_eq!(shown(&t, "Work").await, "Trash/Work");

    // Another device makes it, and Hyperbox does not know that yet.
    let travel = delete(&t, "Travel").await.unwrap();
    run_for(1).await;
    (t.fake.script().folders).push(folder("other", "travel", None));
    undo(&t, &travel).await.unwrap();
    run_for(1).await;
    assert_eq!(on_server(&t.fake, "Travel"), "Trash/Travel 2");
    sync_now(&t).await;
    assert_eq!(shown(&t, "Travel").await, "Trash/Travel 2");
    assert_eq!(refusals(&t.events()), ["undo Travel true"]);
    assert_eq!(waiting(&t.dir), 0);
}

/// The server has the old name until the delete went out.
#[tokio::test(start_paused = true)]
async fn a_new_folder_and_a_rename_get_the_name_of_a_deleted_one() {
    let t = synced().await;
    t.fake.script().trash_answers = [broken(Some(600)), broken(None)].into();
    delete(&t, "Work").await.unwrap();
    run_for(1).await;
    let refused = t.engine.create_folder(t.account, None, "work").await;
    assert!(matches!(refused, Err(Error::Server { .. })), "{refused:?}");
    assert!(t.fake.script().creates.is_empty());
    let made = t.engine.create_folder(t.account, None, "Work").await;
    assert_eq!(made.unwrap().name, "Work");
    assert_eq!(on_server(&t.fake, "Work"), "Trash/Work");

    delete(&t, "Travel").await.unwrap();
    let clients = t.folder_id("Clients").await;
    let renamed = t.engine.rename_folder(t.account, clients, "Travel").await;
    assert_eq!(renamed.unwrap().name, "Travel");
}

#[tokio::test(start_paused = true)]
async fn a_refusal_puts_the_folder_back_and_says_it_once() {
    let mut t = synced().await;
    t.fake.script().trash_answers = [no()].into();
    delete(&t, "2026").await.unwrap();
    run_for(1).await;
    assert_eq!(shown(&t, "2026").await, "Work/2026");
    sync_now(&t).await;
    assert_eq!(shown(&t, "2026").await, "Work/2026");
    assert_eq!(refusals(&t.events()), ["delete 2026"]);
    assert_eq!((asked(&t.fake).len(), waiting(&t.dir)), (1, 0));

    // The person undid it in between: nothing to say.
    t.fake.script().trash_answers = [no()].into();
    t.fake.script().apply_delay = Some(Duration::from_secs(5));
    let deleted = delete(&t, "2026").await.unwrap();
    run_for(1).await;
    undo(&t, &deleted).await.unwrap();
    run_for(30).await;
    assert_eq!(shown(&t, "2026").await, "Work/2026");
    assert_eq!(on_server(&t.fake, "2026"), "Work/2026");
    assert!(refusals(&t.events()).is_empty());
    t.fake.script().apply_delay = None;

    // The server refuses the undo.
    let deleted = delete(&t, "2026").await.unwrap();
    run_for(1).await;
    t.fake.script().move_answers = [no()].into();
    undo(&t, &deleted).await.unwrap();
    run_for(1).await;
    assert_eq!(shown(&t, "2026").await, "Trash/2026");
    assert_eq!(refusals(&t.events()), ["undo 2026 false"]);
    assert_eq!(waiting(&t.dir), 0);
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_another_device_deleted() {
    let mut t = synced().await;
    (t.fake.script().folders).retain(|f| f.remote_id != "2026");
    let deleted = delete(&t, "2026").await.unwrap();
    sync_now(&t).await;
    assert_eq!(shown(&t, "2026").await, "gone");
    assert_eq!(waiting(&t.dir), 0);
    assert!(matches!(undo(&t, &deleted).await, Err(Error::NotFound(_))));

    // For good, while the undo waits.
    let deleted = delete(&t, "Work").await.unwrap();
    run_for(1).await;
    (t.fake.script().folders).retain(|f| f.remote_id != "Work");
    undo(&t, &deleted).await.unwrap();
    sync_now(&t).await;
    assert_eq!(shown(&t, "Work").await, "gone");
    assert_eq!(waiting(&t.dir), 0);
    assert!(refusals(&t.events()).is_empty());
}

/// A move that waits, then the delete: the undo and a refusal go to the place that the person saw.
#[tokio::test(start_paused = true)]
async fn a_move_that_waits_and_then_the_delete() {
    for end in ["trash", "undo", "refusal"] {
        let mut t = synced().await;
        offline(&t, true);
        let (from, to) = (t.folder_id("2026").await, t.folder_id("Clients").await);
        (t.engine.move_folder(t.account, from, Some(to)).await).unwrap();
        let deleted = delete(&t, "2026").await.unwrap();
        assert_eq!(deleted.parent, Some(to));
        if end == "undo" {
            undo(&t, &deleted).await.unwrap();
        }
        if end == "refusal" {
            t.fake.script().trash_answers = [no()].into();
        }
        offline(&t, false);
        sync_now(&t).await;
        run_for(5).await;
        let place = ["Clients/2026", "Trash/2026"][usize::from(end == "trash")];
        assert_eq!(on_server(&t.fake, "2026"), place, "{end}");
        sync_now(&t).await;
        assert_eq!(shown(&t, "2026").await, place, "{end}");
        let refused: &[&str] = if end == "refusal" {
            &["delete 2026"]
        } else {
            &[]
        };
        assert_eq!(refusals(&t.events()), refused);
        assert_eq!(waiting(&t.dir), 0);
    }
}

/// The person deletes the folder while the server works on its move, and the server refuses that.
#[tokio::test(start_paused = true)]
async fn a_move_that_the_server_refuses_after_the_delete() {
    let mut t = synced().await;
    t.fake.script().move_answers = [no()].into();
    t.fake.script().trash_answers = [no()].into();
    t.fake.script().apply_delay = Some(Duration::from_secs(5));
    let (from, to) = (t.folder_id("2026").await, t.folder_id("Clients").await);
    (t.engine.move_folder(t.account, from, Some(to)).await).unwrap();
    run_for(1).await;
    delete(&t, "2026").await.unwrap();
    run_for(60).await;
    sync_now(&t).await;
    assert_eq!(shown(&t, "2026").await, "Work/2026");
    assert_eq!(on_server(&t.fake, "2026"), "Work/2026");
    assert_eq!(refusals(&t.events()), ["delete 2026"]);
    assert_eq!(waiting(&t.dir), 0);
}

/// The folder never was in Trash: a refusal of the move is one of a move.
#[tokio::test(start_paused = true)]
async fn a_move_takes_the_place_of_a_delete() {
    for refused in [false, true] {
        let mut t = synced().await;
        // The delete waits for the server, or the server works on it and refuses it.
        if refused {
            t.fake.script().trash_answers = [no()].into();
            t.fake.script().apply_delay = Some(Duration::from_secs(5));
        } else {
            offline(&t, true);
        }
        delete(&t, "2026").await.unwrap();
        if refused {
            run_for(1).await;
        }
        t.fake.script().move_answers = [no()].into();
        let (from, to) = (t.folder_id("2026").await, t.folder_id("Clients").await);
        (t.engine.move_folder(t.account, from, Some(to)).await).unwrap();
        offline(&t, false);
        sync_now(&t).await;
        run_for(60).await;
        assert_eq!(shown(&t, "2026").await, "Work/2026", "{refused}");
        assert_eq!(on_server(&t.fake, "2026"), "Work/2026");
        assert_eq!(refusals(&t.events()), ["move 2026"], "{refused}");
        assert_eq!(waiting(&t.dir), 0);
    }
}

/// Trash has the name already, and that is no reason to wait for another change.
#[tokio::test(start_paused = true)]
async fn a_move_that_waits_does_not_hold_the_delete() {
    let mut list = folders();
    list.push(inside("old", "Work", "Trash"));
    let t = synced_with(list).await;
    t.fake.script().move_answers = [broken(Some(600))].into();
    let (from, to) = (t.folder_id("Travel").await, t.folder_id("Clients").await);
    (t.engine.move_folder(t.account, from, Some(to)).await).unwrap();
    run_for(1).await;
    delete(&t, "Work").await.unwrap();
    run_for(5).await;
    assert_eq!(on_server(&t.fake, "Work"), "Trash/Work 2");
    assert_eq!(on_server(&t.fake, "Travel"), "Travel");
}

/// Out of Trash by hand while the server works on the delete.
#[tokio::test(start_paused = true)]
async fn a_move_of_a_deleted_folder_keeps_its_name() {
    let mut list = folders();
    list.push(inside("old", "Work", "Trash"));
    let t = synced_with(list).await;
    t.fake.script().answer_delay = Some(Duration::from_secs(5));
    delete(&t, "Work").await.unwrap();
    run_for(1).await;
    let (from, to) = (t.folder_id("Work").await, t.folder_id("Clients").await);
    (t.engine.move_folder(t.account, from, Some(to)).await).unwrap();
    run_for(60).await;
    sync_now(&t).await;
    assert_eq!(on_server(&t.fake, "Work"), "Clients/Work");
    assert_eq!(shown(&t, "Work").await, "Clients/Work");
}

/// A sync gives the old place while the delete waits.
#[tokio::test(start_paused = true)]
async fn a_sync_during_the_wait_keeps_it_in_trash() {
    let t = synced().await;
    t.fake.script().trash_answers = [broken(Some(300))].into();
    delete(&t, "Work").await.unwrap();
    for _ in 0..3 {
        sync_now(&t).await;
        assert_eq!(on_server(&t.fake, "Work"), "Work");
        assert_eq!(shown(&t, "Work").await, "Trash/Work");
    }
    run_for(600).await;
    assert_eq!(on_server(&t.fake, "Work"), "Trash/Work");
}

/// A server that fails for a long time: new mail goes on, then it is a refusal.
#[tokio::test(start_paused = true)]
async fn a_lasting_server_error_does_not_stop_the_mail() {
    let mut t = synced().await;
    t.fake.script().trash_answers = (0..40).map(|_| broken(None)).collect();
    delete(&t, "Work").await.unwrap();
    run_for(1).await;
    for n in 2..6 {
        t.fake.page(vec![inbox(n)], &format!("c{n}"), false);
        run_for(DEFAULT_POLL.as_secs() + 5).await;
        t.find(n).await;
    }
    let bad = |e: &Event| {
        matches!(
            e,
            Event::Account {
                state: AccountState::Offline(_) | AccountState::Failed(_),
                ..
            }
        )
    };
    let events = t.events();
    assert!(!events.iter().any(bad), "{events:?}");
    let mut refused = refusals(&events);
    // In steps: the channel of the events holds only the last ones.
    for _ in 0..60 {
        run_for(5 * 60).await;
        refused.extend(refusals(&t.events()));
    }
    assert_eq!(refused, ["delete Work"]);
    assert_eq!(shown(&t, "Work").await, "Work");
}

/// An email that waits to go into the folder, and then the delete: the email goes along.
#[tokio::test(start_paused = true)]
async fn an_email_that_waits_to_go_into_the_folder() {
    let t = synced().await;
    offline(&t, true);
    let to = t.folder_id("Work").await;
    let (thread, _) = t.find(1).await;
    t.engine.move_thread(thread, to, None).await.unwrap();
    delete(&t, "Work").await.unwrap();
    run_for(5).await;
    offline(&t, false);
    sync_now(&t).await;
    assert_eq!(on_server(&t.fake, "Work"), "Trash/Work");
    let sent = format!("{:?}", t.fake.script().applied);
    assert!(sent.contains("\"Work\""), "{sent}");
    assert!(t.find(1).await.1.folders.contains(&to));
}

/// Also when the app stops after the request and before the answer is saved.
#[tokio::test(start_paused = true)]
async fn a_delete_made_offline_goes_out_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let queue = dir.path().join("queue.sqlite3");
    let open = || Engine::open(file_store(&dir), &queue, DEFAULT_UNDO_WINDOW);
    let start = |engine: &Engine, account, fake: &Arc<Fake>| {
        let session = Session::single(fake.clone());
        engine.start(account, session, DEFAULT_POLL).unwrap();
    };
    let mut list = folders();
    list.push(inside("old", "Work", "Trash"));
    let fake = Fake::new(list);
    fake.page(
        vec![new(1, &["Work"], Default::default(), None)],
        "c1",
        false,
    );
    let engine = open().await.unwrap();
    let account = engine.add_account(outlook_account()).await.unwrap();
    start(&engine, account, &fake);
    run_for(1).await;
    fake.script().down = Some(Error::Offline("no network".into()));
    let work = all(&engine, account).await;
    let work = work.into_iter().find(|f| f.remote_id == "Work").unwrap().id;
    let deleted = engine.delete_folder(account, work).await.unwrap();
    run_for(60).await;
    engine.shutdown().await;
    drop(engine);
    assert_eq!((asked(&fake).len(), waiting(&dir)), (0, 1));

    fake.script().down = None;
    fake.script().answer_delay = Some(Duration::from_secs(60));
    let engine = open().await.unwrap();
    assert_eq!(shown_in(&engine, account, "Work").await, "Trash/Work");
    start(&engine, account, &fake);
    run_for(2).await;
    assert_eq!(on_server(&fake, "Work"), "Trash/Work 2");
    engine.shutdown().await;
    drop(engine);
    assert_eq!((asked(&fake).len(), waiting(&dir)), (1, 1));

    fake.script().answer_delay = None;
    let engine = open().await.unwrap();
    start(&engine, account, &fake);
    run_for(5).await;
    assert_eq!(waiting(&dir), 0);
    assert_eq!(shown_in(&engine, account, "Work").await, "Trash/Work 2");
    assert_eq!(on_server(&fake, "Work"), "Trash/Work 2");
    // Nothing is lost, and nothing comes a second time.
    assert_eq!(stored(&engine, account).await.len(), 1);
    engine.restore_folder(account, &deleted).await.unwrap();
    run_for(1).await;
    assert_eq!(on_server(&fake, "Work"), "Work");
    engine.shutdown().await;
}

/// The list and the delete run at the same time, and the list has the old place.
#[tokio::test(start_paused = true)]
async fn a_slow_list_and_a_delete_at_the_same_time() {
    let fake = Fake::new(folders());
    fake.script().ids = Ids::Stable;
    fake.page(vec![inbox(1)], "c1", false);
    let mut t = setup(fastmail_account(), fake).await;
    t.start();
    run_for(1).await;
    t.fake.script().folders_delay = Some(Duration::from_secs(150));
    t.engine.wake(t.account);
    run_for(1).await;
    let deleted = delete(&t, "Work").await.unwrap();
    run_for(1).await;
    assert_eq!(on_server(&t.fake, "Work"), "Trash/Work");
    run_for(160).await;
    assert_eq!(shown(&t, "Work").await, "Trash/Work");

    t.engine.wake(t.account);
    run_for(1).await;
    // Undo reads the list too. Its own one is not slow.
    t.fake.script().folders_delay = None;
    undo(&t, &deleted).await.unwrap();
    run_for(1).await;
    assert_eq!(on_server(&t.fake, "Work"), "Work");
    run_for(160).await;
    assert_eq!(shown(&t, "Work").await, "Work");
    assert!(refusals(&t.events()).is_empty());
}
