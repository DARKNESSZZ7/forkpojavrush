//! Make a folder: it is in the store with one id, whatever the lists of the server say.

use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_core::contract::model::Folder;
use hyperbox_core::contract::{Error, Result};
use hyperbox_sync::Event;

/// An Account with one Message, after its first sync.
async fn synced() -> Setup {
    let fake = Fake::new(imap_folders());
    fake.page(vec![inbox(1)], "c1", false);
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn sync_now(t: &Setup) {
    t.engine.wake(t.account);
    run_for(1).await;
}

async fn named(t: &Setup, name: &str) -> Vec<Folder> {
    let account = t.account;
    let all = t.engine.read(move |s| s.folders(account)).await.unwrap();
    all.into_iter().filter(|f| f.name == name).collect()
}

async fn create(t: &Setup, name: &str) -> Result<Folder> {
    t.engine.create_folder(t.account, None, name).await
}

#[tokio::test(start_paused = true)]
async fn a_folder_is_there_at_once_and_keeps_its_id() {
    let mut t = synced().await;
    t.events();
    let top = create(&t, "  Acme ").await.unwrap();
    assert_eq!((&*top.name, top.parent), ("Acme", None));
    let changed = |e: &Event| matches!(e, Event::ThreadsChanged { .. });
    assert!(t.events().iter().any(changed));
    let inside = t.engine.create_folder(t.account, Some(top.id), "2026");
    let inside = inside.await.unwrap();
    assert_eq!(inside.parent, Some(top.id));
    let parent = Some(top.remote_id.clone());
    let server = [(None, "Acme".into()), (parent, "2026".into())];
    assert_eq!(t.fake.script().creates, server);

    sync_now(&t).await;
    assert_eq!(named(&t, "Acme").await, [top]);
    assert_eq!(named(&t, "2026").await, [inside]);
}

#[tokio::test(start_paused = true)]
async fn a_list_from_before_the_create_keeps_the_folder() {
    let t = synced().await;
    // The list is read before the create, and its answer comes after it.
    t.fake.script().folders_delay = Some(Duration::from_secs(5));
    t.engine.wake(t.account);
    run_for(1).await;
    let made = create(&t, "Acme").await.unwrap();
    run_for(10).await;
    assert_eq!(named(&t, "Acme").await, std::slice::from_ref(&made));

    // The server shows its own change only some lists later.
    t.fake.script().folders_delay = None;
    t.fake.script().late_lists = 2;
    let late = create(&t, "Beta").await.unwrap();
    for _ in 0..3 {
        sync_now(&t).await;
        assert_eq!(named(&t, "Beta").await, std::slice::from_ref(&late));
    }

    // Another program deletes them: a list that had them says so.
    let gone = [made.remote_id, late.remote_id];
    t.fake
        .script()
        .folders
        .retain(|f| !gone.contains(&f.remote_id));
    sync_now(&t).await;
    assert!(named(&t, "Acme").await.is_empty());
    assert!(named(&t, "Beta").await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_no_list_ever_has_goes() {
    let t = synced().await;
    t.fake.script().late_lists = usize::MAX;
    create(&t, "Acme").await.unwrap();
    run_for(121).await;
    sync_now(&t).await;
    assert!(named(&t, "Acme").await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_error_makes_no_folder() {
    let t = synced().await;
    assert!(t.engine.creates_folders(t.account));
    let empty = create(&t, "  ").await;
    assert!(matches!(empty, Err(Error::Invalid(_))), "{empty:?}");
    let line = create(&t, "A\r\nDELETE INBOX").await;
    assert!(matches!(line, Err(Error::Rejected(_))), "{line:?}");
    assert!(t.fake.script().creates.is_empty());

    let refusal = Error::Rejected("no".into());
    t.fake
        .script()
        .create_answers
        .push_back(Err(refusal.clone()));
    assert_eq!(create(&t, "Acme").await, Err(refusal));

    t.fake.script().down = Some(Error::Offline("no network".into()));
    let offline = create(&t, "Acme").await;
    assert!(matches!(offline, Err(Error::Offline(_))), "{offline:?}");
    t.fake.script().down = None;
    sync_now(&t).await;
    assert!(named(&t, "Acme").await.is_empty());
}
