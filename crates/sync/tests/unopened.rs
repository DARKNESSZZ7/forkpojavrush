//! A folder that the server lists and that does not open (contract v21): the other folders sync,
//! and the mail stored for the closed folder stays until the server can be read there again.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{
    Account, CredentialRef, FlagChanges, Flags, FolderRole, GrantId, MailBackend, ProfileId,
    ServiceConfig, SubmitBackend, Timestamp,
};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{Change, Changes, RemoteFolder, RemoteMessage, SyncCursor};
use hyperbox_sync::{DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, Event};

const ALL_MAIL: &str = "[Gmail]/All Mail";

fn google_folders() -> Vec<RemoteFolder> {
    vec![
        folder("INBOX", "Inbox", Some(FolderRole::Inbox)),
        folder(ALL_MAIL, "All Mail", Some(FolderRole::All)),
        folder("[Gmail]/Spam", "Spam", Some(FolderRole::Spam)),
        folder("[Gmail]/Trash", "Trash", Some(FolderRole::Trash)),
        folder("Travel", "Travel", None),
    ]
}

/// Message `n` as new in these folders.
fn on(n: u32, folders: &[&str]) -> Change {
    new(n, folders, Flags::default(), None)
}

/// Message `n` is now in these folders.
fn now_on(n: u32, folders: &[&str]) -> Change {
    Change::Folders {
        remote_id: format!("m{n}"),
        folders: folders.iter().map(|f| f.to_string()).collect(),
    }
}

fn gone(n: u32) -> Change {
    Change::Deleted {
        remote_id: format!("m{n}"),
    }
}

/// A sync answer in which `closed` did not open. The fake server itself does not change.
fn page_without(fake: &Fake, closed: &str, changes: Vec<Change>, cursor: &str, more: bool) {
    fake.script().pages.push_back(Ok(Changes {
        changes,
        cursor: SyncCursor(cursor.into()),
        more,
        unopened: vec![closed.into()],
    }));
}

/// The next sync finds its cursor too old: a full sync follows.
fn expire(fake: &Fake) {
    fake.script()
        .pages
        .push_back(Err(Error::CursorExpired("too old".into())));
}

/// An account whose first sync stored `mail`.
async fn synced(account: Account, folders: Vec<RemoteFolder>, mail: Vec<Change>) -> Setup {
    let fake = Fake::new(folders);
    fake.page(mail, "c1", false);
    let t = setup(account, fake).await;
    t.start();
    run_for(1).await;
    t
}

async fn sync_now(t: &Setup) {
    t.engine.wake(t.account);
    run_for(1).await;
}

#[tokio::test(start_paused = true)]
async fn a_full_sync_keeps_the_mail_of_a_folder_that_did_not_open() {
    let mail = vec![
        on(1, &["INBOX"]),
        on(2, &["Travel"]),
        on(3, &["INBOX", "Travel"]),
        on(4, &["INBOX"]),
        on(5, &["INBOX", "Travel"]),
    ];
    let t = synced(imap_account(), imap_folders(), mail).await;

    // 4 and 5 left the Inbox, and nobody can tell what is in Travel.
    expire(&t.fake);
    let listed = vec![on(1, &["INBOX"]), on(3, &["INBOX"])];
    page_without(&t.fake, "Travel", listed, "c2", false);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        ["m1: INBOX", "m2: Travel", "m3: INBOX, Travel", "m5: Travel"]
    );

    // Travel opens, and the next full sync reads it.
    expire(&t.fake);
    let listed = vec![on(1, &["INBOX"]), on(3, &["INBOX", "Travel"])];
    t.fake.page(listed, "c3", false);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        ["m1: INBOX", "m3: INBOX, Travel"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_full_sync_that_a_restart_cuts_keeps_that_mail() {
    let dir = tempfile::tempdir().unwrap();
    let queue = dir.path().join("queue.sqlite3");
    let fake = Fake::new(imap_folders());
    let mail = vec![
        on(1, &["INBOX"]),
        on(2, &["Travel"]),
        on(3, &["INBOX", "Travel"]),
        on(4, &["INBOX"]),
    ];
    fake.page(mail, "c1", false);
    expire(&fake);
    page_without(&fake, "Travel", vec![on(1, &["INBOX"])], "half", true);
    for _ in 0..50 {
        let offline = Err(Error::Offline("no network".into()));
        fake.script().pages.push_back(offline);
    }
    {
        let engine = Engine::open(file_store(&dir), &queue, DEFAULT_UNDO_WINDOW)
            .await
            .unwrap();
        let account = engine.add_account(imap_account()).await.unwrap();
        engine
            .start(account, Session::single(fake.clone()), DEFAULT_POLL)
            .unwrap();
        run_for(1).await;
        engine.wake(account);
        run_for(120).await;
        assert_eq!(
            stored(&engine, account).await,
            ["m1: INBOX", "m2: Travel", "m3: INBOX, Travel", "m4: INBOX"],
            "half of a full sync removes nothing"
        );
    }

    let restarted = Fake::new(imap_folders());
    page_without(&restarted, "Travel", vec![on(3, &["INBOX"])], "c2", false);
    let engine = Engine::open(file_store(&dir), &queue, DEFAULT_UNDO_WINDOW)
        .await
        .unwrap();
    let account = engine.read(|s| s.accounts()).await.unwrap().remove(0).id;
    engine
        .start(account, Session::single(restarted.clone()), DEFAULT_POLL)
        .unwrap();
    run_for(1).await;
    let half = Some(SyncCursor("half".into()));
    assert_eq!(restarted.script().sync_cursors, [half]);
    assert_eq!(
        stored(&engine, account).await,
        ["m1: INBOX", "m2: Travel", "m3: INBOX, Travel"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_windowed_full_sync_keeps_that_mail_inside_its_window() {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let yesterday = now.as_secs() as Timestamp - 24 * 60 * 60;
    let fake = Fake::new(imap_folders());
    fake.script().window = Some(14);
    let mail: Vec<Change> = [(1, "INBOX"), (2, "Travel"), (3, "INBOX")]
        .into_iter()
        .map(|(n, folder)| match fake.summary(n, yesterday) {
            Change::Summary(mut m) => {
                m.folders = vec![folder.into()];
                Change::Summary(m)
            }
            other => other,
        })
        .collect();
    fake.page(mail.clone(), "c1", false);
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;

    expire(&t.fake);
    page_without(&t.fake, "Travel", mail[..1].to_vec(), "c2", false);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        ["m1: INBOX", "m2: Travel"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_change_in_the_open_folders_keeps_the_copy_in_the_closed_one() {
    let mail = vec![
        on(1, &["INBOX", "Travel"]),
        on(2, &["INBOX", "Travel"]),
        on(3, &["INBOX", "Travel"]),
        on(4, &["INBOX"]),
    ];
    let t = synced(imap_account(), imap_folders(), mail).await;
    let changes = vec![
        now_on(1, &["Archive"]),
        gone(2),
        on(3, &["INBOX"]),
        gone(4),
        on(5, &["INBOX"]),
    ];
    page_without(&t.fake, "Travel", changes, "c2", false);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        [
            "m1: Archive, Travel",
            "m2: Travel",
            "m3: INBOX, Travel",
            "m5: INBOX"
        ]
    );

    // Travel opens again, and its list is what counts.
    let changes = vec![now_on(1, &["Archive"]), gone(2)];
    t.fake.page(changes, "c3", false);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        ["m1: Archive", "m3: INBOX, Travel", "m5: INBOX"]
    );
}

/// The email of message `n` under another id, as new in these folders.
fn again(n: u32, id: &str, folders: &[&str]) -> Change {
    Change::New(RemoteMessage {
        remote_id: id.into(),
        provider_thread: None,
        folders: folders.iter().map(|f| f.to_string()).collect(),
        flags: Flags::default(),
        received: None,
        raw: raw(n),
    })
}

#[tokio::test(start_paused = true)]
async fn an_email_that_the_source_joined_is_once_in_the_closed_folder() {
    let mail = vec![
        on(1, &["INBOX", "Travel"]),
        on(2, &["INBOX", "Travel"]),
        on(3, &["INBOX", "Travel"]),
        again(2, "u2", &["Archive"]),
    ];
    let t = synced(imap_account(), imap_folders(), mail).await;

    // The copies of 1 and 2 in the closed folder belong to other ids now: a new one, and one that
    // the store has. The source does not know the copy of 3 there.
    let changes = vec![
        gone(1),
        gone(2),
        gone(3),
        again(1, "u1", &["Archive", "Travel"]),
        again(3, "u3", &["Archive"]),
        Change::Folders {
            remote_id: "u2".into(),
            folders: vec!["Archive".into(), "Travel".into()],
        },
    ];
    page_without(&t.fake, "Travel", changes, "c2", false);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        [
            "m3: Travel",
            "u1: Archive, Travel",
            "u2: Archive, Travel",
            "u3: Archive"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn waiting_changes_that_the_server_refuses_give_the_closed_folder_back() {
    let mail = vec![
        on(1, &["INBOX"]),
        on(2, &["Travel"]),
        on(3, &["INBOX", "Travel"]),
    ];
    let mut t = synced(imap_account(), imap_folders(), mail).await;
    {
        let mut source = t.fake.script();
        source.sync_delay = Some(Duration::from_secs(5));
        source.apply_delay = Some(Duration::from_secs(5));
        for _ in 0..3 {
            let refused = Err(Error::Rejected("refused".into()));
            source.apply_answers.push_back(refused);
        }
    }
    // The answer without Travel is on its way while the person moves mail in and out of it.
    let changes = vec![
        now_on(1, &["INBOX", "Archive"]),
        now_on(2, &["Archive"]),
        gone(3),
    ];
    page_without(&t.fake, "Travel", changes, "c2", false);
    t.engine.wake(t.account);
    run_for(2).await;
    for (n, to, from) in [
        (1, "Travel", "INBOX"),
        (2, "Trash", "Travel"),
        (3, "Trash", "INBOX"),
    ] {
        let (thread, _) = t.find(n).await;
        let (to, from) = (t.folder_id(to).await, t.folder_id(from).await);
        t.engine
            .move_to(thread, vec![to], vec![from])
            .await
            .unwrap();
    }
    run_for(4).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        [
            "m1: Archive, Travel",
            "m2: Archive, Trash",
            "m3: Trash, Travel"
        ],
        "the answer came, and the changes still wait"
    );
    run_for(20).await;
    assert!(action_failed(&t.events()));
    assert_eq!(
        stored(&t.engine, t.account).await,
        ["m1: Archive, INBOX", "m2: Archive, Travel", "m3: Travel"]
    );
}

/// An account where the person moves `mail` from the Inbox to Travel, and the server does not
/// name the new copies.
async fn moving_to_travel(mail: Vec<Change>) -> Setup {
    let count = mail.len() as u32;
    let fake = Fake::new(imap_folders());
    fake.script().ids = Ids::Unknown;
    fake.page(mail, "c1", false);
    let t = setup(imap_account(), fake).await;
    t.start();
    run_for(1).await;
    t.fake.script().apply_delay = Some(Duration::from_secs(5));
    let (inbox_id, travel) = (t.folder_id("INBOX").await, t.folder_id("Travel").await);
    for n in 1..=count {
        let (thread, _) = t.find(n).await;
        t.engine
            .move_to(thread, vec![travel], vec![inbox_id])
            .await
            .unwrap();
    }
    run_for(1).await;
    t
}

/// Travel opens: the answer names the new copies there. The old copies went before.
fn open_travel(fake: &Fake) {
    fake.script().pages.clear();
    fake.rename_page("opened");
    let mut script = fake.script();
    let Some(Ok(page)) = script.pages.back_mut() else {
        panic!("no page");
    };
    page.changes.retain(|c| matches!(c, Change::New(_)));
}

#[tokio::test(start_paused = true)]
async fn a_change_after_a_move_into_a_closed_folder_waits_until_it_opens() {
    let mut t = moving_to_travel(vec![inbox(1)]).await;
    let (_, message) = t.find(1).await;
    let star = FlagChanges {
        starred: Some(true),
        ..FlagChanges::default()
    };
    t.engine.set_flags(message.id, star).await.unwrap();
    // The first sync sees the old copy go, and Travel does not open.
    page_without(&t.fake, "Travel", vec![gone(1)], "c2", false);
    for n in 3..40 {
        page_without(&t.fake, "Travel", vec![], &format!("c{n}"), false);
    }
    run_for(300).await;
    assert!(!action_failed(&t.events()));
    assert_eq!(t.fake.calls("apply").len(), 1, "the star waits");
    assert_eq!(stored(&t.engine, t.account).await, ["m1: Travel"]);

    open_travel(&t.fake);
    sync_now(&t).await;
    run_for(20).await;
    assert!(!action_failed(&t.events()));
    assert!(t.fake.remote("u1").unwrap().flags.starred);
    assert_eq!(stored(&t.engine, t.account).await, ["u1: Travel"]);
}

#[tokio::test(start_paused = true)]
async fn a_moved_message_is_once_in_its_folder_when_that_opens() {
    let t = moving_to_travel(vec![inbox(1), on(2, &["INBOX", "Archive"])]).await;
    let changes = vec![gone(1), now_on(2, &["Archive"])];
    page_without(&t.fake, "Travel", changes, "c2", false);
    run_for(20).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        ["m1: Travel", "m2: Archive, Travel"]
    );

    open_travel(&t.fake);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        ["u1: Travel", "u2: Archive, Travel"]
    );
}

#[tokio::test(start_paused = true)]
async fn graph_names_the_one_folder_of_a_message_also_while_another_is_closed() {
    let oauth = CredentialRef::OAuth {
        grant: GrantId::Mail,
    };
    let account = Account {
        profile: ProfileId::Microsoft,
        mail: ServiceConfig::new(MailBackend::Graph, oauth.clone()),
        submit: ServiceConfig::new(SubmitBackend::Graph, oauth),
        ..imap_account()
    };
    let mail = vec![
        on(1, &["INBOX"]),
        on(2, &["Travel"]),
        on(3, &["Travel"]),
        on(4, &["Travel"]),
    ];
    let t = synced(account, imap_folders(), mail).await;
    let kept = ["m1: Travel", "m2: Archive", "m4: Travel"];

    // Another client moved 1 into the closed folder and 2 out of it, and deleted 3.
    let changes = vec![now_on(1, &["Travel"]), now_on(2, &["Archive"]), gone(3)];
    page_without(&t.fake, "Travel", changes, "c2", false);
    sync_now(&t).await;
    assert_eq!(stored(&t.engine, t.account).await, kept);

    expire(&t.fake);
    page_without(&t.fake, "Travel", vec![on(2, &["Archive"])], "c3", false);
    sync_now(&t).await;
    assert_eq!(stored(&t.engine, t.account).await, kept);
}

#[tokio::test(start_paused = true)]
async fn gmail_keeps_mail_that_only_a_closed_mailbox_can_tell_about() {
    let mail = vec![
        on(1, &["INBOX", ALL_MAIL]),
        on(2, &[ALL_MAIL]),
        on(3, &["INBOX", ALL_MAIL]),
    ];
    let t = synced(google_imap_account(), google_folders(), mail).await;
    expire(&t.fake);
    let listed = vec![on(1, &["INBOX", ALL_MAIL])];
    page_without(&t.fake, ALL_MAIL, listed, "c2", false);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        [
            "m1: INBOX, [Gmail]/All Mail",
            "m2: [Gmail]/All Mail",
            "m3: [Gmail]/All Mail"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn gmail_names_every_label_also_one_that_did_not_open() {
    let mail = vec![
        on(1, &["INBOX", "Travel", ALL_MAIL]),
        on(2, &["Travel", ALL_MAIL]),
        on(3, &["Travel", ALL_MAIL]),
    ];
    let t = synced(google_imap_account(), google_folders(), mail).await;
    let changes = vec![now_on(1, &["INBOX", ALL_MAIL]), gone(2)];
    page_without(&t.fake, "Travel", changes, "c2", false);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        [
            "m1: INBOX, [Gmail]/All Mail",
            "m3: Travel, [Gmail]/All Mail"
        ]
    );

    // All Mail, Spam and Trash opened: mail that is in none of them is deleted.
    expire(&t.fake);
    let listed = vec![on(1, &["INBOX", ALL_MAIL])];
    page_without(&t.fake, "Travel", listed, "c3", false);
    sync_now(&t).await;
    assert_eq!(
        stored(&t.engine, t.account).await,
        ["m1: INBOX, [Gmail]/All Mail"]
    );
}

/// The page of the Inbox cannot say which of its messages are also in a folder that never opened.
#[tokio::test(start_paused = true)]
async fn a_page_of_the_inbox_keeps_the_mail_of_a_folder_that_never_opened() {
    let mail = vec![
        on(1, &["INBOX", "Travel"]),
        on(2, &["INBOX", "Travel"]),
        on(3, &["INBOX"]),
    ];
    let t = synced(imap_account(), imap_folders(), mail).await;
    {
        let mut source = t.fake.script();
        source.folder_pages.push_back(Ok(Changes {
            changes: vec![on(1, &["INBOX"])],
            cursor: SyncCursor("end".into()),
            more: false,
            unopened: vec!["Travel".into()],
        }));
        source.rechecked_changes = vec![gone(2), gone(3)];
    }
    t.engine.select_folder(t.account, Some("INBOX".into()));
    let page = t.engine.folder_page(t.account, "INBOX".into(), None);
    page.await.unwrap();
    assert_eq!(
        stored(&t.engine, t.account).await,
        ["m1: INBOX, Travel", "m2: Travel"]
    );
}

/// An action from an old version has no folders to go back to, so the engine asks the server
/// where the message is. The answer says nothing about the closed folder.
#[tokio::test(start_paused = true)]
async fn the_answer_about_a_refused_action_keeps_a_folder_that_did_not_open() {
    let mail = vec![on(1, &["INBOX", "Travel"])];
    let t = synced(imap_account(), imap_folders(), mail).await;
    t.fake.script().sync_delay = Some(Duration::from_secs(60));
    page_without(&t.fake, "Travel", Vec::new(), "c2", true);
    page_without(&t.fake, "Travel", Vec::new(), "c3", false);
    t.engine.wake(t.account);
    run_for(1).await;

    // The action goes out between the two pages.
    let message = t.message_id(1).await;
    let star = FlagChanges {
        starred: Some(true),
        ..FlagChanges::default()
    };
    t.engine.set_flags(message, star).await.unwrap();
    {
        let queue = rusqlite::Connection::open(t.dir.path().join("queue.sqlite3")).unwrap();
        let old = "UPDATE action_bases SET flags = NULL, folders = NULL";
        assert_eq!(queue.execute(old, []).unwrap(), 1);
        let mut source = t.fake.script();
        let refused = Err(Error::Rejected("denied".into()));
        source.apply_answers.push_back(refused);
        let flags = Change::Flags {
            remote_id: "m1".into(),
            flags: Flags::default(),
        };
        source.rechecked_changes = vec![flags, now_on(1, &["INBOX"])];
    }
    run_for(150).await;
    assert_eq!(t.fake.script().rechecks, [["m1"]]);
    assert_eq!(stored(&t.engine, t.account).await, ["m1: INBOX, Travel"]);
}

#[tokio::test(start_paused = true)]
async fn the_engine_names_the_folders_that_the_last_sync_did_not_open() {
    let t = synced(imap_account(), imap_folders(), vec![on(1, &["INBOX"])]).await;
    assert!(t.engine.unopened().is_empty());
    let mut events = t.engine.events();
    // The app reads its folder rows again after this event.
    let mut told = async || {
        run_for(1).await;
        let events = std::iter::from_fn(|| events.try_recv().ok());
        events
            .filter(|e| matches!(e, Event::ThreadsChanged { .. }))
            .count()
    };
    page_without(&t.fake, "Travel", Vec::new(), "c2", false);
    t.engine.wake(t.account);
    assert_eq!(told().await, 1);
    let folders = {
        let account = t.account;
        let read = t.engine.read(move |s| s.folders(account));
        read.await.unwrap()
    };
    let travel = folders.iter().find(|f| f.name == "Travel").unwrap().id;
    assert_eq!(t.engine.unopened(), [travel].into());
    page_without(&t.fake, "Travel", Vec::new(), "c2", false);
    t.engine.wake(t.account);
    assert_eq!(told().await, 0, "nothing changed");

    t.fake.page(Vec::new(), "c3", false);
    t.engine.wake(t.account);
    assert_eq!(told().await, 1);
    assert!(t.engine.unopened().is_empty());
}
