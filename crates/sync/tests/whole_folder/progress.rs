//! How far a large change is: the numbers are right at each moment, also after a stop, and the
//! record goes with the last email.

use hyperbox_core::contract::model::FlagChanges;
use tokio::sync::broadcast::Receiver;
use tokio::time::Instant;

use super::*;

/// The Inbox with 100 emails here and the others on the server only, slow enough to look at it.
async fn slow(kind: Kind, emails: u32) -> World {
    let world = large(kind, emails).await;
    let mut script = world.fake.script();
    script.apply_delay = Some(Duration::from_millis(200));
    script.answer_delay = Some(Duration::from_millis(200));
    drop(script);
    world
}

async fn only(world: &World) -> LargeChange {
    let changes = world.engine.large_changes().await.unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    changes[0]
}

/// The news of the progress so far.
fn news(events: &mut Receiver<Event>) -> Vec<LargeChange> {
    let mut news = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::LargeChange(change) = event {
            news.push(change);
        }
    }
    news
}

fn numbers(change: &LargeChange) -> (usize, usize, usize) {
    (change.emails, change.done, change.refused)
}

fn read_on(world: &World) -> usize {
    let script = world.fake.script();
    script.server.values().filter(|m| m.flags.seen).count()
}

/// The server did more than `least` emails, and not all of them.
async fn until_read(world: &World, least: usize, all: usize) {
    for _ in 0..60_000 {
        let read = read_on(world);
        assert!(read < all, "too late");
        if read > least {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the server never did {least} emails");
}

#[tokio::test(start_paused = true)]
async fn the_numbers_are_right_from_the_start_to_the_end() {
    for kind in KINDS {
        for stop in [false, true] {
            let what = format!("{kind:?}, stop: {stop}");
            let mut world = slow(kind, 2500).await;
            let inbox = world.folder("INBOX").await;
            let mut events = world.engine.events();
            let mut began = Instant::now();
            let changed = world.change("INBOX", FolderChange::Read).await;
            let start = only(&world).await;
            assert_eq!(numbers(&start), (2500, 0, 0), "{what}");
            assert_eq!((start.folder, start.change), (inbox, FolderChange::Read));
            assert_eq!(Some(start.id), changed.undo);
            assert_eq!(news(&mut events), [start], "{what}");

            until_read(&world, 400, 2500).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let middle = only(&world).await;
            assert_eq!((middle.emails, middle.refused), (2500, 0), "{what}");
            assert!(middle.done > 0, "{what}");
            assert!(middle.done <= read_on(&world), "{what}: {middle:?}");
            if stop {
                world.kill().await;
                events = world.engine.events();
                began = Instant::now();
                let after = only(&world).await;
                assert!(after.done >= middle.done, "{what}: {after:?}");
                assert_eq!((after.emails, after.since), (2500, start.since));
            }
            world.settle().await;
            let news = news(&mut events);
            let last = news.last().unwrap();
            assert_eq!(numbers(last), (2500, 2500, 0), "{what}");
            assert_eq!((last.id, last.ended), (start.id, true), "{what}");
            assert!(news.iter().rev().skip(1).all(|n| !n.ended), "{what}");
            assert!(news.windows(2).all(|n| n[0].done <= n[1].done), "{what}");
            let most = began.elapsed().as_millis() / 300 + 3;
            assert!(news.len() as u128 <= most, "{what}: {} news", news.len());
            assert!(world.engine.large_changes().await.unwrap().is_empty());
            // The Undo of this run still needs its row.
            assert_eq!(world.rows("folder_changes"), i64::from(!stop), "{what}");
            if !stop {
                world.engine.forget_folder_change(start.id).await.unwrap();
                assert_eq!(world.rows("folder_changes"), 0, "{what}");
            }
        }
    }
}

/// Every kind of change counts each email once, also the delete for good.
#[tokio::test(start_paused = true)]
async fn each_change_ends_with_all_its_emails() {
    for kind in KINDS {
        for delete in [false, true] {
            let from = if delete { kind.trash() } else { "INBOX" };
            let (here, others) = (pages(1..=100, &[from]), pages(101..=600, &[from]));
            let world = World::new(kind, here, others).await;
            let change = match delete {
                true => FolderChange::DeleteForever,
                false => FolderChange::Move(world.folder(kind.travel()).await),
            };
            let mut events = world.engine.events();
            let changed = world.change(from, change).await;
            // Another device deletes one before its turn. Over IMAP only a sync knows that.
            world.fake.script().server.remove("m300").unwrap();
            world.settle().await;
            let last = *news(&mut events).last().unwrap();
            let all = changed.emails;
            assert_eq!(all, 600);
            assert_eq!(numbers(&last), (all, all, 0), "{kind:?}, {change:?}");
            assert!(last.ended);
            if let Some(undo) = changed.undo {
                world.engine.forget_folder_change(undo).await.unwrap();
            }
            assert_eq!(world.rows("folder_changes"), 0, "{kind:?}, {change:?}");
        }
    }
}

/// The server refuses two emails, and fails one until only the person can try it again.
#[tokio::test(start_paused = true)]
async fn refused_emails_are_not_done() {
    for kind in KINDS {
        for change in [FolderChange::DeleteForever, FolderChange::Star] {
            let from = kind.trash();
            let from = if change == FolderChange::Star {
                "INBOX"
            } else {
                from
            };
            let (here, others) = (pages(1..=100, &[from]), pages(101..=600, &[from]));
            let world = World::new(kind, here, others).await;
            {
                let errors = &mut world.fake.script().apply_errors;
                errors.insert("m50".into(), Error::Rejected("no permission".into()));
                errors.insert("m400".into(), Error::Rejected("no permission".into()));
                let broken = Error::Server {
                    message: "broken".into(),
                    retry_after: None,
                };
                errors.insert("m200".into(), broken);
            }
            let mut events = world.engine.events();
            world.change(from, change).await;
            run_for(3600).await;
            let last = *news(&mut events).last().unwrap();
            assert_eq!(numbers(&last), (600, 597, 3), "{kind:?}, {change:?}");
            assert!(last.ended, "{kind:?}, {change:?}");
            assert!(world.engine.large_changes().await.unwrap().is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn two_accounts_have_their_own_numbers() {
    let world = slow(Kind::Imap, 1500).await;
    let other = Fake::new(imap_folders());
    {
        let mut script = other.script();
        script.groups = true;
        script.ids = Ids::Copyuid;
        script.apply_delay = Some(Duration::from_millis(300));
    }
    other.page(Vec::new(), "c1", false);
    other.seed(&pages(1..=700, &["Trash"]));
    let account = Account {
        address: "second@example.com".into(),
        ..imap_account()
    };
    let second = world.engine.add_account(account).await.unwrap();
    let session = Session::single(other.clone());
    world.engine.start(second, session, DEFAULT_POLL).unwrap();
    run_for(1).await;
    let folders = (world.engine.read(move |s| s.folders(second)).await).unwrap();
    let trash = folders.iter().find(|f| f.remote_id == "Trash").unwrap().id;

    let mut events = world.engine.events();
    world.change("INBOX", FolderChange::Read).await;
    (world.engine)
        .change_folder(second, trash, false, FolderChange::DeleteForever)
        .await
        .unwrap();
    let both = world.engine.large_changes().await.unwrap();
    let of = |account| *both.iter().find(|c| c.id.account == account).unwrap();
    assert_eq!(both.len(), 2);
    assert_eq!(of(world.account).emails, 1500);
    assert_eq!((of(second).emails, of(second).folder), (700, trash));
    world.settle().await;
    let news = news(&mut events);
    for (account, all) in [(world.account, 1500), (second, 700)] {
        let mut ends = news.iter().filter(|n| n.ended && n.id.account == account);
        assert_eq!(ends.next().map(numbers), Some((all, all, 0)));
        assert_eq!(ends.next(), None);
    }
}

/// A small change of an email that waits does not change the numbers, and the Undo ends them.
#[tokio::test(start_paused = true)]
async fn other_changes_keep_the_numbers_right() {
    for kind in KINDS {
        let world = slow(kind, 2500).await;
        let travel = world.folder(kind.travel()).await;
        let mut events = world.engine.events();
        world.change("INBOX", FolderChange::Move(travel)).await;
        // The whole folder is on its way: each of these emails gets its star first.
        let moving = only(&world).await;
        let account = world.account;
        let waiting = move |s: &dyn hyperbox_core::contract::store::Store| {
            let mut ids = Vec::new();
            for thread in s.threads_for_remote(account, &["m90".into(), "m91".into()])? {
                ids.extend(s.thread(thread)?.into_iter().map(|(m, _)| m.id));
            }
            Ok(ids)
        };
        let star = FlagChanges {
            starred: Some(true),
            ..Default::default()
        };
        for message in world.engine.read(waiting).await.unwrap() {
            world.engine.set_flags(message, star).await.unwrap();
        }
        assert_eq!(only(&world).await.emails, 2500, "{kind:?}");
        world.settle().await;
        let last = *news(&mut events).last().unwrap();
        assert_eq!(numbers(&last), (2500, 2500, 0), "{kind:?}");
        assert_eq!((last.id, last.ended), (moving.id, true), "{kind:?}");

        // So slow that the Undo comes after the first group.
        world.fake.script().apply_delay = Some(Duration::from_secs(3));
        let changed = world.change(kind.travel(), FolderChange::Read).await;
        until_read(&world, 0, 2500).await;
        world.undo(changed).await;
        assert!(world.engine.large_changes().await.unwrap().is_empty());
        world.settle().await;
        let ends = news(&mut events).iter().filter(|n| n.ended).count();
        assert_eq!(ends, 1, "{kind:?}");
    }
}

/// A newer large change of the same emails takes the place of the one that waits.
#[tokio::test(start_paused = true)]
async fn the_newer_change_counts_the_emails() {
    for kind in KINDS {
        let world = slow(kind, 2500).await;
        let mut events = world.engine.events();
        world.change("INBOX", FolderChange::Star).await;
        let first = only(&world).await.id;
        // One group is at the server, and the others wait.
        tokio::time::sleep(Duration::from_millis(100)).await;
        world.change("INBOX", FolderChange::Unstar).await;
        // The first one has nothing left to wait for.
        let second = only(&world).await;
        assert_eq!(second.emails, 2500, "{kind:?}");
        assert_ne!(second.id, first, "{kind:?}");
        world.settle().await;
        assert!(world.engine.large_changes().await.unwrap().is_empty());
        let news = news(&mut events);
        let ends: Vec<_> = news.iter().filter(|n| n.ended).collect();
        assert_eq!(ends.len(), 2, "{kind:?}");
        for end in ends {
            assert_eq!(end.emails, end.done, "{kind:?}");
            assert!(end.done > 0, "{kind:?}");
            assert_eq!(end.emails < 2500, end.id == first, "{kind:?}");
        }
    }
}

/// The disk takes half of the list: there is no change, and no record of one.
#[tokio::test(start_paused = true)]
async fn a_delete_that_is_not_saved_has_no_record() {
    let kind = Kind::Imap;
    let here = pages(1..=100, &[kind.trash()]);
    let world = World::new(kind, here, pages(101..=300, &[kind.trash()])).await;
    let file = rusqlite::Connection::open(world.dir.path().join("queue.sqlite3")).unwrap();
    file.execute_batch(
        "CREATE TRIGGER full AFTER INSERT ON action_edits
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    )
    .unwrap();
    let mut events = world.engine.events();
    let error = world
        .try_change(kind.trash(), FolderChange::DeleteForever)
        .await;
    assert!(matches!(error, Err(Error::Storage(_))), "{error:?}");
    assert_eq!(world.rows("folder_changes"), 0);
    run_for(60).await;
    assert_eq!(news(&mut events), []);
}

/// Many groups in a second are not many news.
#[tokio::test(start_paused = true)]
async fn the_app_hears_it_a_few_times_in_a_second() {
    let world = large(Kind::Imap, 5000).await;
    world.fake.script().apply_delay = Some(Duration::from_millis(20));
    let mut events = world.engine.events();
    let began = Instant::now();
    world.change("INBOX", FolderChange::Read).await;
    let mut news = Vec::new();
    while !news.last().is_some_and(|n: &LargeChange| n.ended) {
        if let Event::LargeChange(change) = events.recv().await.unwrap() {
            news.push(change);
        }
    }
    let groups = world.fake.script().group_sizes.len();
    let most = began.elapsed().as_millis() as usize / 300 + 2;
    assert!(groups > most, "{groups} groups show nothing");
    assert!(news.len() <= most, "{} news, not {most}", news.len());
}
