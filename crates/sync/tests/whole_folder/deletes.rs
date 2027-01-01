//! "Delete forever" of every email of the trash, in groups: what the person did not choose stays,
//! also after a stop, a lost connection, a refusal and an account that is removed.

use tokio::sync::broadcast::Receiver;

use super::*;

/// 100 emails of the trash here, and the others on the server only. The one with the number 9000
/// is in the Inbox.
async fn trash(kind: Kind, emails: u32) -> World {
    let here = pages(1..=100, &[kind.trash()]);
    let mut others = pages(101..=emails, &[kind.trash()]);
    others.push(mail(9000, &["INBOX"], UNREAD));
    World::new(kind, here, others).await
}

fn left(world: &World) -> usize {
    world.fake.script().server.len()
}

async fn until_left(world: &World, wanted: std::ops::Range<usize>) {
    for _ in 0..60_000 {
        if wanted.contains(&left(world)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the server never had {wanted:?} emails");
}

/// Another device takes the last email out of the trash, and a new one comes into it.
fn meanwhile(kind: Kind, world: &World, last: u32, want: &mut Mail) {
    {
        let mut script = world.fake.script();
        let mut all = script.server.iter();
        let (id, m) = all.find(|(_, m)| number_of(&m.raw) == last).unwrap();
        let (id, mut moved) = (id.clone(), m.clone());
        script.server.remove(&id);
        moved.folders = vec!["INBOX".into()];
        // Over IMAP a move gives a new id.
        let id = if kind == Kind::Imap {
            "moved".into()
        } else {
            id
        };
        script.server.insert(id, moved);
    }
    let trash = kind.trash();
    world.fake.seed(&[mail(9001, &[trash], UNREAD)]);
    want.insert(last, state(&["INBOX"], UNREAD));
    want.insert(9000, state(&["INBOX"], UNREAD));
    want.insert(9001, state(&[trash], UNREAD));
}

#[tokio::test(start_paused = true)]
async fn five_thousand_deletes_are_a_few_calls() {
    for kind in KINDS {
        let world = trash(kind, 5000).await;
        let changed = world
            .change(kind.trash(), FolderChange::DeleteForever)
            .await;
        assert_eq!((changed.emails, changed.not_here), (5000, 4900));
        let mut want = Mail::new();
        meanwhile(kind, &world, 5000, &mut want);
        world.settle().await;
        let sizes = world.fake.script().group_sizes.clone();
        assert!(sizes.len() <= 20, "{kind:?}: {sizes:?}");
        world.assert_all(&want, &format!("{kind:?}")).await;
        assert_eq!(world.rows("deletes"), 0, "{kind:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_server_says_how_many_emails_go() {
    for kind in KINDS {
        let world = trash(kind, 5000).await;
        let folder = world.folder(kind.trash()).await;
        let count = || world.engine.count_deletable(world.account, folder);
        assert_eq!(count().await, Ok(5000), "{kind:?}");
        assert_eq!(left(&world), 5001, "{kind:?}: the count changed something");

        world.fake.script().down = Some(Error::Offline("gone".into()));
        world.engine.wake(world.account);
        run_for(30).await;
        assert!(matches!(count().await, Err(Error::Offline(_))), "{kind:?}");
        world.fake.script().down = None;
        world.engine.wake(world.account);
        world.settle().await;

        world.fake.script().apply_delay = Some(Duration::from_millis(200));
        world
            .change(kind.trash(), FolderChange::DeleteForever)
            .await;
        // The server still has them, and they are in the change.
        assert!(left(&world) > 1, "{kind:?}");
        assert_eq!(count().await, Ok(0), "{kind:?}");
        world.settle().await;
        assert_eq!(count().await, Ok(0), "{kind:?}");
    }
}

/// The server needs a moment for its list, and deletes some of the emails on it meanwhile.
#[tokio::test(start_paused = true)]
async fn a_count_beside_a_delete_counts_no_email_of_it() {
    for kind in [Kind::Imap, Kind::Gmail, Kind::Outlook, Kind::Fastmail] {
        let world = trash(kind, 2500).await;
        let folder = world.folder(kind.trash()).await;
        world
            .change(kind.trash(), FolderChange::DeleteForever)
            .await;
        {
            let mut script = world.fake.script();
            script.apply_delay = Some(Duration::from_millis(200));
            script.list_delay = Some(Duration::from_millis(500));
        }
        let mut during = 0;
        while left(&world) > 1 {
            let counted = world.engine.count_deletable(world.account, folder).await;
            assert_eq!(counted, Ok(0), "{kind:?}");
            during += 1;
        }
        assert!(during > 1, "{kind:?}");
        world.settle().await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Cut {
    Kill,
    Restart,
    Offline,
    /// The server did the group, and the answer got lost.
    Lost,
    /// The server asks to wait.
    Busy,
}

#[tokio::test(start_paused = true)]
async fn a_cut_between_the_groups_deletes_only_the_chosen_ones() {
    for kind in KINDS {
        for cut in [Cut::Kill, Cut::Restart, Cut::Offline, Cut::Lost, Cut::Busy] {
            let what = format!("{kind:?}, {cut:?}");
            let mut world = trash(kind, 2500).await;
            {
                let mut s = world.fake.script();
                s.apply_delay = Some(Duration::from_millis(200));
                s.answer_delay = Some(Duration::from_millis(200));
            }
            world
                .change(kind.trash(), FolderChange::DeleteForever)
                .await;
            // The server did a large group, and its answer is on the way.
            until_left(&world, 2..1500).await;
            let mut want = Mail::new();
            meanwhile(kind, &world, 2500, &mut want);
            match cut {
                Cut::Kill => world.kill().await,
                Cut::Restart => world.restart().await,
                Cut::Offline => {
                    world.fake.script().down = Some(Error::Offline("gone".into()));
                    run_for(30).await;
                    world.fake.script().down = None;
                    world.engine.wake(world.account);
                }
                Cut::Lost => world.fake.script().lose_next_answer = true,
                Cut::Busy => {
                    let error = Error::Server {
                        message: "slow down".into(),
                        retry_after: Some(20),
                    };
                    world.fake.script().apply_answers.push_back(Err(error));
                }
            }
            // After a stop, the ids of a group that the server did name nothing any more.
            let mut events = world.engine.events();
            world.settle().await;
            world.assert_all(&want, &what).await;
            assert_eq!(world.rows("deletes"), 0, "{what}");
            while let Ok(event) = events.try_recv() {
                let told = matches!(event, Event::DeleteRefused { .. }) || action_failed(&[event]);
                assert!(!told, "{what}: every chosen email is gone");
            }
        }
    }
}

/// The server refuses two emails for good: only these come back, and the person hears it once.
#[tokio::test(start_paused = true)]
async fn refused_emails_of_a_group_come_back_alone() {
    for kind in KINDS {
        let world = trash(kind, 600).await;
        let mut events = world.engine.events();
        for n in [50, 400] {
            let refused = Error::Rejected("no permission".into());
            let id = format!("m{n}");
            world.fake.script().apply_errors.insert(id, refused);
        }
        world
            .change(kind.trash(), FolderChange::DeleteForever)
            .await;
        world.settle().await;
        let mut want = all(50..=50, &[kind.trash()], UNREAD);
        want.extend(all(400..=400, &[kind.trash()], UNREAD));
        want.insert(9000, state(&["INBOX"], UNREAD));
        world.assert_all(&want, &format!("{kind:?}")).await;
        let mut told = 0;
        while let Ok(event) = events.try_recv() {
            told += usize::from(matches!(event, Event::DeleteRefused { .. }));
        }
        assert_eq!(told, 1, "{kind:?}");
    }
}

/// The refusals and the end of a folder so far, in order. `None`: a refusal.
fn told(events: &mut Receiver<Event>) -> Vec<Option<usize>> {
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            Event::DeleteRefused { .. } => told.push(None),
            Event::LargeChange(change) if change.ended => told.push(Some(change.refused)),
            _ => {}
        }
    }
    told
}

fn refuse(world: &World, id: &str) {
    let refused = Error::Rejected("no permission".into());
    (world.fake.script().apply_errors).insert(id.into(), refused);
}

/// The app knows then that a refusal after the end is not about the folder.
#[tokio::test(start_paused = true)]
async fn a_refusal_of_a_folder_comes_before_its_end() {
    for kind in KINDS {
        let world = trash(kind, 600).await;
        // Each group is slow enough to have its own news.
        world.fake.script().apply_delay = Some(Duration::from_millis(400));
        for n in 1..=600 {
            refuse(&world, &format!("m{n}"));
        }
        let mut events = world.engine.events();
        let delete = FolderChange::DeleteForever;
        world.change(kind.trash(), delete).await;
        world.settle().await;
        assert_eq!(told(&mut events), [None, Some(600)], "{kind:?}");
    }
}

/// A part was refused before the restart. The end of the folder has no refusal of its own then,
/// and one more refused email has one.
#[tokio::test(start_paused = true)]
async fn a_refusal_after_a_restart_and_the_end_is_told() {
    for kind in KINDS {
        let mut world = trash(kind, 2500).await;
        world.fake.script().apply_delay = Some(Duration::from_millis(200));
        refuse(&world, "m1");
        let delete = FolderChange::DeleteForever;
        world.change(kind.trash(), delete).await;
        until_left(&world, 2..2000).await;
        world.restart().await;
        let waits = world.engine.large_changes().await.unwrap();
        assert_eq!(waits[0].refused, 1, "{kind:?}");
        let mut events = world.engine.events();
        world.settle().await;
        assert_eq!(told(&mut events), [Some(1)], "{kind:?}");

        let account = world.account;
        let kept = move |s: &dyn hyperbox_core::contract::store::Store| {
            let thread = s.threads_for_remote(account, &["m1".into()])?[0];
            Ok(s.thread(thread)?[0].0.id)
        };
        let kept = world.engine.read(kept).await.unwrap();
        world.engine.delete_forever(vec![kept]).await.unwrap();
        world.settle().await;
        assert_eq!(told(&mut events), [None], "{kind:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_removed_account_ends_its_deletes() {
    for kind in KINDS {
        let world = trash(kind, 2500).await;
        world.fake.script().apply_delay = Some(Duration::from_millis(200));
        world
            .change(kind.trash(), FolderChange::DeleteForever)
            .await;
        until_left(&world, 2..2400).await;
        world.engine.remove_account(world.account).await.unwrap();
        let stays = left(&world);
        assert!(stays > 1);
        run_for(600).await;
        assert_eq!(left(&world), stays, "{kind:?}: nothing goes out any more");
        for table in ["actions", "deletes", "action_bases"] {
            assert_eq!(world.rows(table), 0, "{kind:?}: {table}");
        }
    }
}
