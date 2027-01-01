//! "Delete forever" of a folder inside Trash: everything that the person heard of goes, and nothing
//! that came into it or left Trash meanwhile.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::model::{Account, AccountId, Flags, MessageId};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Action, Change, FolderRights, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event, FolderContents};

/// Trash has "Old" with "June" with "Week" inside, and "More" beside it.
fn folders() -> Vec<RemoteFolder> {
    let mut list = imap_folders();
    list.push(inside("old", "Old", "Trash"));
    list.push(inside("june", "June", "old"));
    list.push(inside("week", "Week", "june"));
    list.push(inside("more", "More", "Trash"));
    list
}

fn inside(id: &str, name: &str, parent: &str) -> RemoteFolder {
    RemoteFolder {
        parent: Some(parent.into()),
        ..folder(id, name, None)
    }
}

const TREE: [&str; 3] = ["old", "june", "week"];

/// One in the Inbox, in Trash and in "More", which stay, then the emails 10 to `last` in the tree,
/// in turn. The store has the ones below 50.
fn mail(last: u32) -> (Vec<Change>, Vec<Change>) {
    let tree = |n: u32| new(n, &[TREE[n as usize % 3]], Flags::default(), None);
    let mut here = vec![
        inbox(1),
        new(2, &["Trash"], Flags::default(), None),
        new(3, &["more"], Flags::default(), None),
    ];
    here.extend((10..=last.min(49)).map(tree));
    (here, (50..=last).map(tree).collect())
}

async fn synced_on(account: Account, last: u32) -> Setup {
    let fake = Fake::new(folders());
    let (here, others) = mail(last);
    fake.page(here, "c1", false);
    fake.seed(&others);
    fake.script().groups = true;
    let t = setup(account, fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn synced() -> Setup {
    synced_on(outlook_account(), 60).await
}

fn accounts() -> [Account; 3] {
    [outlook_account(), fastmail_account(), imap_account()]
}

async fn ask(t: &Setup, id: &str) -> Result<FolderContents> {
    let folder = t.folder_id(id).await;
    t.engine.folder_contents(t.account, folder).await
}

async fn yes(t: &Setup, contents: &FolderContents) -> Result<()> {
    t.engine.delete_folder_forever(t.account, contents).await
}

async fn remove(t: &Setup, id: &str) {
    let contents = ask(t, id).await.unwrap();
    yes(t, &contents).await.unwrap();
}

/// The folders inside Trash that the app shows.
async fn shown(engine: &Engine, account: AccountId) -> Vec<String> {
    let folders = engine.read(move |s| s.folders(account)).await.unwrap();
    let hidden = engine.folders_being_deleted(vec![account]).await.unwrap();
    let there = folders.iter().filter(|f| !hidden.contains(&f.id));
    let names = there.map(|f| f.remote_id.clone());
    names
        .filter(|id| TREE.contains(&&**id) || id == "more")
        .collect()
}

async fn shows(t: &Setup) -> Vec<String> {
    shown(&t.engine, t.account).await
}

/// The folders of the tree that the server has.
fn on_server(t: &Setup) -> Vec<String> {
    let script = t.fake.script();
    let ids = script.folders.iter().map(|f| f.remote_id.clone());
    ids.filter(|id| TREE.contains(&&**id)).collect()
}

fn emails(t: &Setup) -> Vec<String> {
    t.fake.script().server.keys().cloned().collect()
}

fn rows(t: &Setup) -> i64 {
    let queue = rusqlite::Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
    queue
        .query_row("SELECT count(*) FROM folder_removals", [], |r| r.get(0))
        .unwrap()
}

/// The names of the folders that came back.
fn stays(events: &[Event]) -> Vec<String> {
    let name = |e: &Event| match e {
        Event::FolderStays { name, .. } => Some(name.clone()),
        _ => None,
    };
    events.iter().filter_map(name).collect()
}

/// Another device does this right before the next call of this name.
fn before(t: &Setup, call: &'static str, change: impl FnOnce(&mut Script) + Send + 'static) {
    t.fake.script().before = Some(Before {
        call,
        change: Box::new(change),
    });
}

fn arrives(s: &mut Script, folder: &str) {
    let email = Remote {
        raw: raw(900),
        flags: Flags::default(),
        folders: vec![folder.into()],
        thread: None,
    };
    s.server.insert("m900".into(), email);
}

fn change_folder(s: &mut Script, id: &str, change: impl Fn(&mut RemoteFolder)) {
    change(s.folders.iter_mut().find(|f| f.remote_id == id).unwrap());
}

fn busy() -> Error {
    Error::Server {
        message: "503".into(),
        retry_after: Some(20),
    }
}

/// The store and the server agree on the emails that are left.
async fn assert_left(t: &Setup, want: &[&str], what: &str) {
    assert_eq!(emails(t), want, "{what}");
    let mut here = stored(&t.engine, t.account).await;
    here.retain(|row| !want.iter().any(|id| row.starts_with(id)));
    assert!(here.is_empty(), "{what}: {here:?}");
}

#[tokio::test(start_paused = true)]
async fn the_folder_goes_with_everything_in_it() {
    for account in accounts() {
        let mut t = synced_on(account, 300).await;
        let contents = ask(&t, "old").await.unwrap();
        assert_eq!((contents.folders, contents.emails), (3, 291));
        assert_eq!(emails(&t).len(), 294, "the question changes nothing");
        t.events();
        yes(&t, &contents).await.unwrap();
        assert_eq!(shows(&t).await, ["more"], "at once");
        run_for(5).await;
        assert!(on_server(&t).is_empty());
        assert_eq!(t.fake.script().removals, ["week", "june", "old"]);
        assert_left(&t, &["m1", "m2", "m3"], "the others stay").await;
        assert_eq!((shows(&t).await, rows(&t)), (vec!["more".into()], 0));
        let events = t.events();
        assert!(stays(&events).is_empty() && !action_failed(&events));
        t.engine.wake(t.account);
        run_for(1).await;
        assert_eq!(shows(&t).await, ["more"]);
    }
}

#[tokio::test(start_paused = true)]
async fn an_inner_folder_and_an_empty_one_go_alone() {
    let t = synced().await;
    remove(&t, "week").await;
    run_for(5).await;
    assert_eq!(on_server(&t), ["old", "june"]);
    assert_eq!(emails(&t).len(), 3 + 34);
    t.fake.script().server.remove("m3");
    let contents = ask(&t, "more").await.unwrap();
    assert_eq!((contents.folders, contents.emails), (1, 0));
    yes(&t, &contents).await.unwrap();
    run_for(5).await;
    assert_eq!(shows(&t).await, ["old", "june"]);
    assert!(t.engine.large_changes().await.unwrap().is_empty());
}

/// 5,000 emails: the folder goes in a few calls, and a new email does not wait for it.
#[tokio::test(start_paused = true)]
async fn five_thousand_emails_go_in_a_few_calls_beside_new_mail() {
    for account in accounts() {
        let t = synced_on(account, 5009).await;
        let before = t.fake.script().calls.len();
        t.fake.script().apply_delay = Some(Duration::from_secs(1));
        let contents = ask(&t, "old").await.unwrap();
        assert_eq!(contents.emails, 5000);
        yes(&t, &contents).await.unwrap();
        t.fake.page(vec![inbox(9000)], "c2", false);
        t.engine.wake(t.account);
        run_for(4).await;
        t.find(9000).await;
        let left = emails(&t).len();
        assert!(left > 4, "the new email came during the job: {left}");
        run_for(300).await;
        assert_eq!(emails(&t).len(), 4);
        assert!(on_server(&t).is_empty());
        let calls = t.fake.script().calls.len() - before;
        assert!(calls < 90, "{calls} calls");
    }
}

#[tokio::test(start_paused = true)]
async fn only_a_folder_inside_trash_that_may_go_goes() {
    let t = synced().await;
    for id in ["INBOX", "Trash", "Travel"] {
        let refused = ask(&t, id).await;
        assert!(matches!(refused, Err(Error::Rejected(_))), "{id}");
    }
    change_folder(&mut t.fake.script(), "june", |f| {
        f.rights = FolderRights {
            delete: false,
            ..FolderRights::all()
        };
    });
    assert!(matches!(ask(&t, "old").await, Err(Error::Rejected(_))));
    assert!(matches!(ask(&t, "june").await, Err(Error::Rejected(_))));
    assert_eq!(ask(&t, "week").await.unwrap().folders, 1);
}

/// An error at the question or at the answer never leads to a delete.
#[tokio::test(start_paused = true)]
async fn no_answer_of_the_server_deletes_nothing() {
    let t = synced().await;
    let all = emails(&t).len();
    let contents = ask(&t, "old").await.unwrap();
    for error in [Error::Offline("gone".into()), busy()] {
        t.fake.script().list_errors.push_back(error.clone());
        assert_eq!(ask(&t, "old").await.unwrap_err(), error);
        t.fake.script().list_errors.push_back(error.clone());
        assert_eq!(yes(&t, &contents).await, Err(error));
    }
    run_for(60).await;
    assert_eq!((emails(&t).len(), rows(&t)), (all, 0));
    assert_eq!(shows(&t).await.len(), 4);
    assert!(t.fake.script().removals.is_empty());
}

/// An email that comes after the question stays, and the folder with it, at each moment until the
/// source looks for the last time.
#[tokio::test(start_paused = true)]
async fn a_new_email_keeps_its_folder() {
    for account in accounts() {
        for (call, folder) in [
            ("now", "old"),
            ("now", "week"),
            ("apply", "june"),
            ("folder_ids", "old"),
            ("delete_folder", "week"),
            ("delete_folder", "old"),
        ] {
            let what = format!("{call}, {folder}");
            let mut t = synced_on(account.clone(), 60).await;
            let contents = ask(&t, "old").await.unwrap();
            match call {
                "now" => arrives(&mut t.fake.script(), folder),
                "apply" => {
                    // The groups are slow, and it comes between two of them.
                    t.fake.script().apply_delay = Some(Duration::from_secs(1));
                }
                _ => {}
            }
            yes(&t, &contents).await.unwrap();
            match call {
                "now" => {}
                "apply" => arrives(&mut t.fake.script(), folder),
                _ => before(&t, call, move |s| arrives(s, folder)),
            }
            run_for(120).await;
            assert_left(&t, &["m1", "m2", "m3", "m900"], &what).await;
            let left = on_server(&t);
            assert!(left.contains(&folder.to_owned()), "{what}: {left:?}");
            if call != "delete_folder" {
                assert_eq!(left.len(), 3, "{what}: the empty ones stay too: {left:?}");
            }
            assert_eq!(shows(&t).await.len(), left.len() + 1, "{what}");
            assert_eq!(stays(&t.events()), ["Old"], "{what}");
            assert_eq!(rows(&t), 0, "{what}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_folder_inside_stays_with_the_folder() {
    let t = synced().await;
    let contents = ask(&t, "old").await.unwrap();
    (t.fake.script().folders).push(inside("new", "New", "week"));
    assert!(matches!(yes(&t, &contents).await, Err(Error::Rejected(_))));
    assert_eq!(rows(&t), 0);
    assert!(emails(&t).len() > 3);

    for call in ["folder_ids", "delete_folder"] {
        let mut t = synced().await;
        let contents = ask(&t, "old").await.unwrap();
        yes(&t, &contents).await.unwrap();
        before(&t, call, |s| s.folders.push(inside("new", "New", "june")));
        run_for(120).await;
        let left = on_server(&t);
        assert!(left.contains(&"june".into()), "{call}: {left:?}");
        assert_eq!(stays(&t.events()), ["Old"], "{call}");
        assert!(t.fake.script().folders.iter().any(|f| f.remote_id == "new"));
    }
}

/// Another device takes the folder out of Trash: what is left of it stays, also the empty ones.
#[tokio::test(start_paused = true)]
async fn a_folder_that_left_trash_stays() {
    for account in accounts() {
        // Before the emails went, and after each of them went.
        for emails_went in [false, true] {
            let mut t = synced_on(account.clone(), 300).await;
            let contents = ask(&t, "old").await.unwrap();
            let out = |s: &mut Script| change_folder(s, "old", |f| f.parent = None);
            if emails_went {
                yes(&t, &contents).await.unwrap();
                before(&t, "folders", out);
            } else {
                t.fake.script().apply_delay = Some(Duration::from_secs(1));
                yes(&t, &contents).await.unwrap();
                out(&mut t.fake.script());
            }
            run_for(200).await;
            assert_eq!(on_server(&t).len(), 3);
            assert!(t.fake.script().removals.is_empty());
            assert_eq!(stays(&t.events()), ["Old"]);
            assert_eq!(emails(&t).len(), if emails_went { 3 } else { 294 });
            assert_eq!((shows(&t).await.len(), rows(&t)), (4, 0));
        }
    }
}

/// Between two folders: the check is before each of them.
#[tokio::test(start_paused = true)]
async fn a_folder_that_leaves_trash_between_two_deletes_stays() {
    let mut t = synced().await;
    remove(&t, "old").await;
    before(&t, "delete_folder", |s| {
        change_folder(s, "old", |f| f.parent = None);
    });
    run_for(5).await;
    assert_eq!(t.fake.script().removals, ["week"]);
    assert_eq!(on_server(&t), ["old", "june"]);
    assert_eq!(stays(&t.events()), ["Old"]);
}

#[tokio::test(start_paused = true)]
async fn another_device_deletes_the_same_folder() {
    for call in ["apply", "folders", "folder_ids", "delete_folder"] {
        let mut t = synced().await;
        remove(&t, "old").await;
        before(&t, call, |s| {
            s.folders.retain(|f| !TREE.contains(&&*f.remote_id));
            let ours = |m: &Remote| m.folders.iter().any(|f| TREE.contains(&&**f));
            s.server.retain(|_, m| !ours(m));
        });
        run_for(120).await;
        let events = t.events();
        assert!(stays(&events).is_empty(), "{call}");
        assert!(!action_failed(&events), "{call}");
        assert_eq!((shows(&t).await, rows(&t)), (vec!["more".into()], 0));
        assert_left(&t, &["m1", "m2", "m3"], call).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_lost_answer_and_a_busy_server_change_nothing_at_the_end() {
    for lost in [true, false] {
        let mut t = synced().await;
        remove(&t, "old").await;
        before(&t, "delete_folder", move |s| match lost {
            true => s.lose_next_answer = true,
            false => s.removal_answers.extend([Err(busy()), Err(busy())]),
        });
        t.fake.page(vec![inbox(800)], "c2", false);
        run_for(180).await;
        t.find(800).await;
        assert!(on_server(&t).is_empty(), "{lost}");
        assert!(stays(&t.events()).is_empty());
        assert_eq!((shows(&t).await, rows(&t)), (vec!["more".into()], 0));
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_shows_the_folder_again_and_says_it_once() {
    let mut t = synced().await;
    let refused = Error::Rejected("no permission".into());
    t.fake.script().removal_answers = [Ok(()), Err(refused)].into();
    remove(&t, "old").await;
    run_for(120).await;
    assert_eq!(on_server(&t), ["old", "june"]);
    assert_eq!(shows(&t).await, ["old", "june", "more"]);
    assert_eq!(stays(&t.events()), ["Old"]);
    // "Try again" asks again.
    let contents = ask(&t, "old").await.unwrap();
    assert_eq!((contents.folders, contents.emails), (2, 0));
    yes(&t, &contents).await.unwrap();
    run_for(5).await;
    assert!(on_server(&t).is_empty());
}

/// A stop in the middle of the groups, and between two folders.
#[tokio::test(start_paused = true)]
async fn a_restart_goes_on() {
    for groups in [true, false] {
        let fake = Fake::new(folders());
        let (here, others) = mail(1500);
        fake.page(here, "c1", false);
        fake.seed(&others);
        let dir = tempfile::tempdir().unwrap();
        let open = async || {
            let queue = dir.path().join("queue.sqlite3");
            Engine::open(file_store(&dir), queue, DEFAULT_UNDO_WINDOW)
                .await
                .unwrap()
        };
        let engine = open().await;
        let account = engine.add_account(outlook_account()).await.unwrap();
        let start = |engine: &Engine| {
            let session = Session::single(Arc::clone(&fake) as _);
            engine.start(account, session, DEFAULT_POLL).unwrap();
        };
        {
            let mut script = fake.script();
            script.groups = true;
            script.apply_delay = Some(Duration::from_secs(1));
        }
        start(&engine);
        run_for(1).await;
        let folders = engine.read(move |s| s.folders(account)).await.unwrap();
        let old = folders.iter().find(|f| f.remote_id == "old").unwrap().id;
        let contents = engine.folder_contents(account, old).await.unwrap();
        (engine.delete_folder_forever(account, &contents).await).unwrap();
        let there = |id: &str| fake.script().folders.iter().any(|f| f.remote_id == id);
        for _ in 0..10_000 {
            let left = fake.script().server.len();
            if (groups && left < 1400) || !there("week") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(there("old"));
        assert_eq!(there("week"), groups);
        engine.shutdown().await;

        let engine = open().await;
        assert_eq!(shown(&engine, account).await, ["more"], "before the start");
        start(&engine);
        run_for(120).await;
        assert!(!there("old") && !there("june"));
        assert_eq!(fake.script().server.len(), 3);
        assert_eq!(shown(&engine, account).await, ["more"]);
        engine.shutdown().await;
    }
}

/// A list that the server wrote before it deleted the folders does not bring them back.
#[tokio::test(start_paused = true)]
async fn a_late_list_does_not_bring_the_folder_back() {
    let t = synced().await;
    remove(&t, "old").await;
    run_for(5).await;
    let now = std::mem::replace(&mut t.fake.script().folders, folders());
    t.engine.wake(t.account);
    run_for(1).await;
    assert_eq!(shows(&t).await, ["more"]);
    t.fake.script().folders = now;
    t.engine.wake(t.account);
    run_for(1).await;
    assert_eq!(shows(&t).await, ["more"]);
}

/// Fastmail has an email in many folders. It leaves these, and stays where else it is.
#[tokio::test(start_paused = true)]
async fn an_email_in_another_folder_stays_there() {
    for here in [true, false] {
        let fake = Fake::new(folders());
        let of = |n, folders: &[&str]| new(n, folders, Flags::default(), None);
        let both = vec![
            of(20, &["old", "INBOX"]),
            of(21, &["old", "Trash"]),
            of(22, &["old", "more"]),
            of(23, &["old", "june"]),
            of(24, &["old", "june", "Trash"]),
            of(25, &["week"]),
        ];
        match here {
            true => fake.page(both, "c1", false),
            false => {
                fake.page(vec![inbox(1)], "c1", false);
                fake.seed(&both);
            }
        }
        let mut t = setup(fastmail_account(), fake).await;
        t.start();
        run_for(1).await;
        let contents = ask(&t, "old").await.unwrap();
        // The place in the Inbox of an email that is not here is not known before.
        assert_eq!(contents.emails, if here { 2 } else { 3 });
        yes(&t, &contents).await.unwrap();
        run_for(10).await;
        assert!(on_server(&t).is_empty(), "{here}");
        let events = t.events();
        assert!(stays(&events).is_empty(), "{here}");
        let script = t.fake.script();
        let places = |id: &str| script.server.get(id).map(|m| m.folders.clone());
        assert_eq!(places("m20").unwrap(), ["INBOX"], "{here}");
        assert_eq!(places("m21").unwrap(), ["Trash"], "{here}");
        assert_eq!(places("m22").unwrap(), ["more"], "{here}");
        assert_eq!(places("m24").unwrap(), ["Trash"], "{here}");
        assert_eq!((places("m23"), places("m25")), (None, None), "{here}");
    }
}

/// An email that the person moved out of the folder just before is not a part of it, and the
/// folder waits for that move.
#[tokio::test(start_paused = true)]
async fn a_move_that_waits_goes_first() {
    for account in [outlook_account(), fastmail_account()] {
        let mut t = synced_on(account, 60).await;
        t.fake.script().apply_delay = Some(Duration::from_secs(3));
        // 12 is in "old", and 1 in the Inbox.
        let (out, _) = t.find(12).await;
        let (into, _) = t.find(1).await;
        let (travel, old) = (t.folder_id("Travel").await, t.folder_id("old").await);
        t.engine.move_thread(out, travel, Some(old)).await.unwrap();
        t.engine.move_thread(into, old, None).await.unwrap();
        let contents = ask(&t, "old").await.unwrap();
        assert_eq!(contents.emails, 51, "without the first, with the second");
        yes(&t, &contents).await.unwrap();
        run_for(300).await;
        assert_left(&t, &["m12", "m2", "m3"], "moved").await;
        assert_eq!(t.fake.script().server["m12"].folders, ["Travel"]);
        assert!(on_server(&t).is_empty());
        assert!(stays(&t.events()).is_empty());
    }
}

/// The delete into Trash, the new name and the hide still wait: the server gets them before.
#[tokio::test(start_paused = true)]
async fn waiting_changes_of_the_folder_go_first() {
    let t = synced().await;
    t.fake.script().trash_answers = [Err(busy())].into();
    let travel = t.folder_id("Travel").await;
    t.engine.delete_folder(t.account, travel).await.unwrap();
    run_for(1).await;
    let contents = ask(&t, "Travel").await.unwrap();
    assert_eq!(t.fake.script().trashed.len(), 2, "it is in Trash there");
    let hidden = vec![travel];
    (t.engine.set_hidden(t.account, hidden, true).await).unwrap();
    yes(&t, &contents).await.unwrap();
    run_for(60).await;
    assert!(
        t.fake
            .script()
            .folders
            .iter()
            .all(|f| f.remote_id != "Travel")
    );
    assert_eq!(rows(&t), 0);
    let hides = t.fake.script().hides.len();
    run_for(60).await;
    assert_eq!(t.fake.script().hides.len(), hides);
}

/// Nothing takes a folder back that Hyperbox deletes now.
#[tokio::test(start_paused = true)]
async fn the_undo_of_the_delete_before_is_over() {
    let t = synced().await;
    let travel = t.folder_id("Travel").await;
    let deleted = t.engine.delete_folder(t.account, travel).await.unwrap();
    run_for(1).await;
    t.fake.script().apply_delay = Some(Duration::from_secs(5));
    remove(&t, "Travel").await;
    let undone = t.engine.restore_folder(t.account, &deleted).await;
    assert!(matches!(undone, Err(Error::Rejected(_))));
    run_for(20).await;
    assert!(t.fake.script().folder_moves.is_empty());
    assert!(
        t.fake
            .script()
            .folders
            .iter()
            .all(|f| f.remote_id != "Travel")
    );
}

/// The emails of a folder inside Trash can go for good one by one, and "Empty Trash" keeps them.
#[tokio::test(start_paused = true)]
async fn emails_inside_trash_go_for_good_and_empty_trash_keeps_them() {
    for account in accounts() {
        let t = synced_on(account, 60).await;
        let ids: Vec<MessageId> = vec![t.message_id(12).await, t.message_id(1).await];
        assert_eq!(t.engine.delete_forever(ids).await, Ok(1));
        run_for(5).await;
        assert!(!emails(&t).contains(&"m12".into()));
        assert!(emails(&t).contains(&"m1".into()));

        let trash = t.folder_id("Trash").await;
        let counted = t.engine.count_deletable(t.account, trash).await;
        assert_eq!(counted, Ok(1));
        let all = hyperbox_sync::FolderChange::DeleteForever;
        (t.engine.change_folder(t.account, trash, false, all).await).unwrap();
        run_for(5).await;
        assert_eq!(emails(&t).len(), 2 + 50);
        let deletes = |a: &&Action| matches!(a, Action::Delete { .. });
        assert_eq!(t.fake.script().applied.iter().filter(deletes).count(), 2);
    }
}

/// A selected whole folder follows the same rule: out of Trash goes only what is in Trash itself,
/// and an email in two folders inside Trash stays.
#[tokio::test(start_paused = true)]
async fn a_selected_folder_takes_only_what_a_delete_takes_out_of_it() {
    let at = |n, folders: &[&str]| new(n, folders, Flags::default(), None);
    let fake = Fake::new(folders());
    let here = vec![
        at(2, &["Trash"]),
        at(12, &["old"]),
        at(13, &["old", "more"]),
        at(14, &["old", "Trash"]),
    ];
    fake.page(here, "c1", false);
    fake.seed(&[
        at(51, &["old"]),
        at(52, &["old", "more"]),
        at(53, &["old", "Trash"]),
    ]);
    fake.script().groups = true;
    let t = setup(fastmail_account(), fake).await;
    t.start();
    run_for(1).await;

    for (name, takes) in [("old", ["m12", "m51"].as_slice()), ("Trash", &["m2"])] {
        let folder = t.folder_id(name).await;
        let list = Arc::new(t.engine.list_folder(t.account, folder).await.unwrap());
        let change = hyperbox_sync::FolderChange::DeleteForever;
        let counted = t.engine.count_listed(list.clone(), Vec::new()).await;
        let changed = t.engine.change_listed(list, Vec::new(), change).await;
        // 14 and 53 go out of Trash and stay in "Old".
        let both = if name == "Trash" { 2 } else { 0 };
        assert_eq!(counted, Ok(takes.len() + both), "{name}");
        assert_eq!(changed.unwrap().emails, takes.len() + both, "{name}");
        run_for(5).await;
        assert!(takes.iter().all(|id| !emails(&t).contains(&id.to_string())));
    }
    assert_eq!(emails(&t), ["m13", "m14", "m52", "m53"]);
}
