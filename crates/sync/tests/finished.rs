//! A finished change against an answer that shows an older state, with the whole engine.

use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{Account, FlagChanges, Flags};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Change, Changes, RemoteFolder, SyncCursor};
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine};
use tokio::time::sleep;

fn star() -> FlagChanges {
    FlagChanges {
        starred: Some(true),
        ..FlagChanges::default()
    }
}

fn starred() -> Flags {
    Flags {
        starred: true,
        ..Flags::default()
    }
}

fn flags(id: &str, flags: Flags) -> Change {
    Change::Flags {
        remote_id: id.into(),
        flags,
    }
}

fn now_in(id: &str, folders: &[&str]) -> Change {
    Change::Folders {
        remote_id: id.into(),
        folders: folders.iter().map(|f| f.to_string()).collect(),
    }
}

/// An answer, without a change on the server.
fn answer(changes: Vec<Change>, cursor: &str, more: bool) -> Changes {
    Changes {
        changes,
        cursor: SyncCursor(cursor.into()),
        more,
        unopened: Vec::new(),
    }
}

async fn synced(account: Account, folders: Vec<RemoteFolder>, ids: Ids) -> Setup {
    let fake = Fake::new(folders);
    fake.script().ids = ids;
    fake.page(vec![inbox(1)], "c1", false);
    let t = setup(account, fake).await;
    t.start();
    run_for(1).await;
    t
}

/// The star and the Folders of the only Message.
async fn shown(engine: &Engine, t: &Setup) -> Vec<(String, bool)> {
    let account = t.account;
    let rows = stored(engine, account).await;
    let ids: Vec<String> = rows
        .iter()
        .map(|r| r.split(':').next().unwrap().into())
        .collect();
    let mut shown = Vec::new();
    for (row, id) in rows.into_iter().zip(ids) {
        let state = engine.read(move |s| s.message_state(account, &id)).await;
        shown.push((row, state.unwrap().unwrap().0.starred));
    }
    shown
}

fn row(text: &str, star: bool) -> Vec<(String, bool)> {
    vec![(text.into(), star)]
}

fn kept(t: &Setup) -> i64 {
    let queue = rusqlite::Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
    let count = "SELECT count(*) FROM finished";
    queue.query_row(count, [], |r| r.get(0)).unwrap()
}

/// The first of two pages of Gmail's history has the labels of the time before the change.
#[tokio::test(start_paused = true)]
async fn a_page_with_the_state_before_the_change_does_not_bring_the_email_back() {
    let t = synced(gmail_account(), gmail_folders(), Ids::Stable).await;
    let (thread, m) = t.find(1).await;
    t.engine.archive(thread).await.unwrap();
    t.engine.set_flags(m.id, star()).await.unwrap();
    run_for(1).await;
    assert_eq!(t.fake.listing(), ["m1: "]);
    assert_eq!(kept(&t), 2);

    let old = vec![flags("m1", Flags::default()), now_in("m1", &["INBOX"])];
    let new = vec![flags("m1", starred()), now_in("m1", &[])];
    {
        let mut s = t.fake.script();
        s.pages.push_back(Ok(answer(old, "c2", true)));
        s.pages.push_back(Err(Error::Offline("down".into())));
        s.rechecked_changes = new;
    }
    t.engine.wake(t.account);
    run_for(1).await;
    assert_eq!(shown(&t.engine, &t).await, row("m1: ", true));
    assert_eq!(kept(&t), 2, "a sync with an error removes nothing");

    run_for(60).await;
    assert_eq!(shown(&t.engine, &t).await, row("m1: ", true));
    assert_eq!(
        t.fake.script().rechecks,
        [["m1"]],
        "the end of the sync asks"
    );
    assert_eq!(kept(&t), 0);
}

/// The cursor of a restart is the one from before the change.
#[tokio::test(start_paused = true)]
async fn an_old_page_after_a_restart_does_not_bring_the_email_back() {
    let mail = tempfile::tempdir().unwrap();
    let fake = Fake::new(gmail_folders());
    fake.page(vec![inbox(1)], "c1", false);
    let t = setup_on(gmail_account(), fake, file_store(&mail)).await;
    t.start();
    run_for(1).await;
    let (thread, _) = t.find(1).await;
    t.engine.archive(thread).await.unwrap();
    run_for(1).await;
    t.engine.shutdown().await;

    let old = vec![now_in("m1", &["INBOX"])];
    t.fake.script().pages = [
        Ok(answer(old, "c2", true)),
        Err(Error::Offline("down".into())),
    ]
    .into();
    let queue = t.dir.path().join("queue.sqlite3");
    let engine = Engine::open(file_store(&mail), queue, DEFAULT_UNDO_WINDOW)
        .await
        .unwrap();
    let session = Session::single(t.fake.clone());
    engine.start(t.account, session, DEFAULT_POLL).unwrap();
    run_for(1).await;
    assert_eq!(shown(&engine, &t).await, row("m1: ", false));
}

#[tokio::test(start_paused = true)]
async fn a_change_of_another_device_after_the_change_shows() {
    // Moved back: the next sync has one page, or two, or the person opens the folder.
    for case in ["sync", "pages", "folder"] {
        let t = synced(gmail_account(), gmail_folders(), Ids::Stable).await;
        let (thread, _) = t.find(1).await;
        t.engine.archive(thread).await.unwrap();
        run_for(1).await;
        let back = || vec![flags("m1", starred()), now_in("m1", &["INBOX", "Label_1"])];
        t.fake.seed(&back());
        match case {
            "sync" => {
                let page = Ok(answer(back(), "c2", false));
                t.fake.script().pages.push_back(page);
                t.engine.wake(t.account);
            }
            "pages" => {
                {
                    let mut s = t.fake.script();
                    s.pages.push_back(Ok(answer(back(), "c2", true)));
                    s.rechecked_changes = back();
                }
                t.engine.wake(t.account);
            }
            _ => {
                let seen = new(1, &["INBOX", "Label_1"], starred(), None);
                let page = Ok(answer(vec![seen], "", false));
                t.fake.script().folder_pages.push_back(page);
                t.engine.select_folder(t.account, Some("INBOX".into()));
                (t.engine)
                    .folder_page(t.account, "INBOX".into(), None)
                    .await
                    .unwrap();
            }
        }
        run_for(1).await;
        assert_eq!(
            shown(&t.engine, &t).await,
            row("m1: INBOX, Label_1", true),
            "{case}"
        );
    }
}

/// Archive, star at once, open the Archive before the next sync, on a server that does not say
/// the new id of a moved email.
#[tokio::test(start_paused = true)]
async fn a_star_survives_when_the_person_opens_the_folder_of_the_move_first() {
    let t = synced(imap_account(), imap_folders(), Ids::Unknown).await;
    let (thread, m) = t.find(1).await;
    // The sync that the hold asks for is slow.
    t.fake.script().sync_delay = Some(Duration::from_secs(10));
    t.engine.archive(thread).await.unwrap();
    run_for(1).await;
    t.engine.set_flags(m.id, star()).await.unwrap();
    assert_eq!(t.fake.listing(), ["u1: Archive"]);

    let moved = || {
        let Change::New(mut m) = new(1, &["Archive"], Flags::default(), None) else {
            unreachable!()
        };
        m.remote_id = "u1".into();
        Change::New(m)
    };
    t.engine.select_folder(t.account, Some("Archive".into()));
    let page = Ok(answer(vec![moved()], "", false));
    t.fake.script().folder_pages.push_back(page);
    let opened = (t.engine).folder_page(t.account, "Archive".into(), None);
    opened.await.unwrap();
    assert_eq!(shown(&t.engine, &t).await, row("u1: Archive", true));

    // The page taught the source the new id, so the sync has nothing to say of it.
    t.fake.script().renames.clear();
    run_for(60).await;
    assert!(t.fake.remote("u1").unwrap().flags.starred, "the server");
    assert_eq!(shown(&t.engine, &t).await, row("u1: Archive", true));
}

/// What a finished change touched is still unknown while its folder does not open.
#[tokio::test(start_paused = true)]
async fn a_folder_that_does_not_open_keeps_its_finished_changes() {
    let t = synced(gmail_account(), gmail_folders(), Ids::Stable).await;
    let (thread, _) = t.find(1).await;
    let travel = t.folder_id("Label_1").await;
    t.engine
        .move_to(thread, vec![travel], Vec::new())
        .await
        .unwrap();
    run_for(1).await;
    assert_eq!(kept(&t), 1);
    for (closed, left) in [("Label_1", 1), ("TRASH", 0)] {
        let mut page = answer(Vec::new(), "c2", false);
        page.unopened = vec![closed.into()];
        t.fake.script().pages.push_back(Ok(page));
        t.engine.wake(t.account);
        run_for(1).await;
        assert_eq!(kept(&t), left, "{closed}");
    }
}

/// An open folder interrupts the sync, and the change has its turn before the sync goes on. The
/// sync began before the change, so only the next one forgets it.
#[tokio::test(start_paused = true)]
async fn a_change_that_ends_during_a_sync_stays_until_the_next_one() {
    let t = synced(gmail_account(), gmail_folders(), Ids::Stable).await;
    let (thread, _) = t.find(1).await;
    {
        let mut s = t.fake.script();
        s.sync_delay = Some(Duration::from_secs(3));
        let old = vec![now_in("m1", &["INBOX"])];
        s.pages.push_back(Ok(answer(old, "c2", true)));
        s.pages.push_back(Ok(answer(Vec::new(), "c3", false)));
        s.folder_pages
            .push_back(Ok(answer(Vec::new(), "end", false)));
        s.rechecked_changes = vec![now_in("m1", &[])];
    }
    t.engine.wake(t.account);
    sleep(Duration::from_millis(100)).await;
    t.engine.archive(thread).await.unwrap();
    t.engine.select_folder(t.account, Some("Label_1".into()));
    t.engine
        .folder_page(t.account, "Label_1".into(), None)
        .await
        .unwrap();
    sleep(Duration::from_secs(1)).await;
    assert_eq!(t.fake.listing(), ["m1: "], "the change did not wait");
    assert_eq!(kept(&t), 1);
    // Both pages came, and the first one has the old state.
    sleep(Duration::from_secs(6)).await;
    assert_eq!(shown(&t.engine, &t).await, row("m1: ", false));
    assert_eq!(t.fake.script().rechecks, [["m1"]]);
    assert_eq!(kept(&t), 1);
    t.engine.wake(t.account);
    sleep(Duration::from_secs(6)).await;
    assert_eq!(kept(&t), 0);
}
