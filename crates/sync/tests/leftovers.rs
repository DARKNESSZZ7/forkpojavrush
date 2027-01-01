//! Mail that an older Hyperbox left in Trash and Spam: the server is asked once which of it is
//! gone.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{Account, Flags, FolderRole};
use hyperbox_core::contract::source::{Change, Changes, RemoteFolder, SyncCursor};

fn folders() -> Vec<RemoteFolder> {
    let mut folders = imap_folders();
    folders.push(folder("Spam", "Spam", Some(FolderRole::Spam)));
    folders
}

fn mail() -> Vec<Change> {
    let on = |n, folders: &[&str]| new(n, folders, Flags::default(), None);
    vec![
        on(1, &["Trash"]),
        on(2, &["Trash"]),
        on(3, &["Trash", "Travel"]),
        on(4, &["INBOX"]),
        on(5, &["Spam"]),
    ]
}

/// The answer of the server: `numbers` are gone.
fn gone(numbers: &[u32]) -> Vec<Change> {
    let deleted = numbers.iter().map(|n| Change::Deleted {
        remote_id: format!("m{n}"),
    });
    deleted.collect()
}

fn unreachable() -> Error {
    Error::Offline("no network".into())
}

/// An account whose first sync stores [`mail`] and gets the answers of `fake`.
async fn synced(account: Account, fake: Arc<Fake>) -> Setup {
    fake.page(mail(), "c1", false);
    let t = setup(account, fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn sync_now(t: &Setup) {
    t.engine.wake(t.account);
    run_for(1).await;
}

async fn stored(t: &Setup) -> Vec<String> {
    let account = t.account;
    let mut ids = (t.engine.read(move |s| s.remote_ids(account)).await).unwrap();
    ids.sort();
    ids
}

fn asked(t: &Setup) -> Vec<Vec<String>> {
    let mut asked = t.fake.script().rechecks.clone();
    asked.iter_mut().for_each(|ids| ids.sort());
    asked
}

#[tokio::test(start_paused = true)]
async fn mail_in_trash_that_the_server_does_not_have_goes_after_one_question() {
    let fake = Fake::new(folders());
    // 3 is in Travel too, so the answer does not count for it.
    fake.script().rechecked_changes = gone(&[2, 3]);
    let t = synced(imap_account(), fake).await;

    assert_eq!(stored(&t).await, ["m1", "m3", "m4", "m5"]);
    assert_eq!(asked(&t), [vec!["m1", "m2"], vec!["m5"]]);
    sync_now(&t).await;
    assert_eq!(asked(&t).len(), 2, "it asks once");
}

/// The server could say only that a copy is gone, and another copy is still there.
#[tokio::test(start_paused = true)]
async fn mail_that_is_in_another_folder_too_gives_no_question() {
    let fake = Fake::new(folders());
    let both = new(3, &["Trash", "Travel"], Flags::default(), None);
    fake.page(vec![both], "c1", false);
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;
    assert_eq!(stored(&t).await, ["m3"]);
    assert_eq!(asked(&t), Vec::<Vec<String>>::new());
}

#[tokio::test(start_paused = true)]
async fn a_failed_question_deletes_nothing_and_comes_again() {
    let fake = Fake::new(folders());
    fake.script().recheck_errors.push_back(unreachable());
    let t = synced(imap_account(), fake).await;
    assert_eq!(stored(&t).await, ["m1", "m2", "m3", "m4", "m5"]);

    t.fake.script().rechecked_changes = gone(&[1, 2]);
    sync_now(&t).await;
    assert_eq!(stored(&t).await, ["m3", "m4", "m5"]);
    sync_now(&t).await;
    let trash = vec!["m1", "m2"];
    assert_eq!(
        asked(&t),
        [trash.clone(), vec!["m5"], trash, vec!["m5"]],
        "Spam answers also when Trash does not"
    );
}

#[tokio::test(start_paused = true)]
async fn a_trash_that_does_not_open_is_asked_when_it_opens_again() {
    let fake = Fake::new(folders());
    fake.script().pages.push_back(Ok(Changes {
        changes: mail(),
        cursor: SyncCursor("c0".into()),
        more: false,
        unopened: vec!["Trash".into()],
    }));
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;
    assert_eq!(asked(&t), Vec::<Vec<String>>::new());

    sync_now(&t).await;
    assert_eq!(asked(&t).len(), 2);
}

/// The ids of the other providers stay when a Message moves, so nothing was left.
#[tokio::test(start_paused = true)]
async fn an_account_without_imap_is_not_asked() {
    let folders = vec![
        folder("INBOX", "Inbox", Some(FolderRole::Inbox)),
        folder("Trash", "Trash", Some(FolderRole::Trash)),
        folder("Travel", "Travel", None),
        folder("Spam", "Spam", Some(FolderRole::Spam)),
    ];
    let t = synced(gmail_account(), Fake::new(folders)).await;
    assert_eq!(asked(&t), Vec::<Vec<String>>::new());
}

#[tokio::test(start_paused = true)]
async fn a_message_that_waits_for_its_move_is_not_gone() {
    let fake = Fake::new(folders());
    fake.script().recheck_errors.push_back(unreachable());
    let t = synced(imap_account(), fake).await;
    t.fake.script().rechecks.clear();

    // The person deletes 4 during a sync: Trash on the server does not have it yet.
    t.fake.script().sync_delay = Some(Duration::from_secs(5));
    t.fake.script().recheck_delay = Some(Duration::from_secs(5));
    t.engine.wake(t.account);
    run_for(2).await;
    let (thread, _) = t.find(4).await;
    t.engine.trash(thread).await.unwrap();
    run_for(5).await;
    assert_eq!(asked(&t), [["m1", "m2"]], "4 is not asked for");

    // The person moves 1 out of Trash while the server answers.
    t.fake.script().rechecked_changes = gone(&[1, 2]);
    let (thread, _) = t.find(1).await;
    let (trash, inbox) = (t.folder_id("Trash").await, t.folder_id("INBOX").await);
    t.engine
        .move_to(thread, vec![inbox], vec![trash])
        .await
        .unwrap();
    run_for(20).await;
    assert_eq!(stored(&t).await, ["m1", "m3", "m4", "m5"]);
}
