//! All of a folder as one selection: the list is fixed, and some Threads can be out of it.

use hyperbox_core::contract::model::ThreadId;
use hyperbox_sync::FolderList;

use super::*;

/// 100 emails of the folder here, and the others on the server only.
async fn travel(kind: Kind, emails: u32) -> World {
    let on = [kind.travel()];
    World::new(kind, pages(1..=100, &on), pages(101..=emails, &on)).await
}

/// An answer to the email `parent`. `thread`: the provider has Threads.
fn answer(n: u32, parent: u32, kind: Kind, thread: Option<&str>) -> Page {
    let Page::New(mut m) = new(n, &[kind.travel()], UNREAD, thread) else {
        unreachable!()
    };
    let raw = String::from_utf8(m.raw).unwrap();
    let names = format!("References: <msg-{parent}@mail.example.com>\r\nMIME-Version");
    let raw = raw.replace("MIME-Version", &names);
    let raw = raw.replace(
        &format!("Subject: Gate change {n}"),
        "Subject: Re: Gate change 7",
    );
    m.raw = raw.into_bytes();
    Page::New(m)
}

fn summary(page: &Page) -> RemoteSummary {
    let Page::New(m) = page else { unreachable!() };
    RemoteSummary {
        arrived: false,
        remote_id: m.remote_id.clone(),
        provider_thread: m.provider_thread.clone(),
        folders: m.folders.clone(),
        flags: m.flags,
        received: None,
        headers: m.raw.clone(),
        snippet: String::new(),
        size: 1,
    }
}

impl World {
    async fn list(&self, folder: &str) -> Arc<FolderList> {
        let folder = self.folder(folder).await;
        let list = self.engine.list_folder(self.account, folder).await;
        Arc::new(list.unwrap())
    }

    async fn change_list(
        &self,
        list: &Arc<FolderList>,
        without: &[ThreadId],
        change: FolderChange,
    ) -> FolderChanged {
        let changed = (self.engine).change_listed(list.clone(), without.to_vec(), change);
        changed.await.unwrap()
    }

    /// The Thread of the email `n`, which is here.
    async fn thread(&self, n: u32) -> ThreadId {
        let account = self.account;
        let read = move |s: &dyn hyperbox_core::contract::store::Store| {
            for thread in s.threads_for_remote(account, &s.remote_ids(account)?)? {
                let of = |m: &hyperbox_core::contract::model::MessageMeta| {
                    number(m.message_id.as_ref().unwrap()) == n
                };
                if s.thread(thread)?.iter().any(|(m, _)| of(m)) {
                    return Ok(thread);
                }
            }
            panic!("email {n} is not here")
        };
        self.engine.read(read).await.unwrap()
    }

    /// Another device changes the email. Over IMAP a move gives a new id.
    fn elsewhere(&self, kind: Kind, n: u32, folders: &[&str], new_id: &str) {
        let mut script = self.fake.script();
        let of = |(_, m): &(&String, &Remote)| number_of(&m.raw) == n;
        let id = script.server.iter().find(of).unwrap().0.clone();
        let mut m = script.server.remove(&id).unwrap();
        m.folders = folders.iter().map(|f| f.to_string()).collect();
        let id = if kind == Kind::Imap {
            new_id.into()
        } else {
            id
        };
        script.server.insert(id, m);
    }

    fn requests(&self) -> Vec<&'static str> {
        let script = self.fake.script();
        let names = script.calls.iter().map(|(name, _)| *name);
        names
            .filter(|n| !matches!(*n, "sync" | "folders"))
            .collect()
    }
}

#[tokio::test(start_paused = true)]
async fn each_change_of_the_selection_and_its_undo() {
    for kind in KINDS {
        let world = travel(kind, 1204).await;
        let before = world.server();
        let to = world.folder("INBOX").await;
        let list = world.list(kind.travel()).await;
        assert_eq!((list.emails(), list.threads()), (1204, None));
        for change in [
            FolderChange::Move(to),
            FolderChange::Trash,
            FolderChange::Star,
            FolderChange::Read,
        ] {
            let calls = world.requests().len();
            // A moved email comes back with a new id over IMAP: a new selection has it.
            let list = world.list(kind.travel()).await;
            let changed = world.change_list(&list, &[], change).await;
            assert_eq!(changed.emails, 1204, "{kind:?} {change:?}");
            world.settle().await;
            let requests = world.requests().len() - calls;
            println!("{kind:?} {change:?}: {requests} requests");
            assert!(requests < 20, "{kind:?} {change:?}: {requests}");
            let want = match change {
                FolderChange::Move(_) => all(1..=1204, &["INBOX"], UNREAD),
                FolderChange::Trash => all(1..=1204, &[kind.trash()], UNREAD),
                FolderChange::Star => all(1..=1204, &[kind.travel()], STARRED),
                _ => all(1..=1204, &[kind.travel()], READ),
            };
            assert_same(&world.server(), &want, &format!("{kind:?} {change:?}"));
            assert_eq!(world.undo(changed).await, 1204);
            world.settle().await;
            assert_same(&world.server(), &before, &format!("{kind:?} the undo"));
        }
        world.assert_all(&before, &format!("{kind:?}")).await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_list_is_fixed() {
    for kind in KINDS {
        let world = travel(kind, 130).await;
        let list = world.list(kind.travel()).await;
        let on = [kind.travel()];
        // New mail, here and on the server only.
        world
            .fake
            .seed(&[mail(900, &on, UNREAD), mail(901, &on, UNREAD)]);
        world.sync(|m| number_of(&m.raw) == 900).await;
        // Out of the folder, and out and back.
        world.elsewhere(kind, 120, &["INBOX"], "moved");
        world.elsewhere(kind, 121, &on, "back");
        let changed = world.change_list(&list, &[], FolderChange::Trash).await;
        world.settle().await;
        let mut want = all(1..=130, &[kind.trash()], UNREAD);
        want.insert(120, state(&["INBOX"], UNREAD));
        want.extend(all(900..=901, &on, UNREAD));
        // Over IMAP it is another copy, which the person did not select.
        if kind == Kind::Imap {
            want.insert(121, state(&on, UNREAD));
        }
        assert_eq!(changed.emails, if kind == Kind::Imap { 128 } else { 129 });
        world.assert_all(&want, &format!("{kind:?}")).await;
    }
}

#[tokio::test(start_paused = true)]
async fn mail_that_comes_here_after_the_list_is_still_in_it() {
    for kind in KINDS {
        let world = travel(kind, 130).await;
        let list = world.list(kind.travel()).await;
        world.fake.seed(&[mail(900, &[kind.travel()], UNREAD)]);
        world
            .sync(|m| [110, 111, 900].contains(&number_of(&m.raw)))
            .await;
        let (old, out, new) = (
            world.thread(110).await,
            world.thread(111).await,
            world.thread(900).await,
        );
        assert_eq!((list.emails_of(old), list.emails_of(new)), (0, 0));
        let counted = world.engine.listed(list.clone(), vec![old, new]).await;
        assert_eq!(counted.unwrap(), [(old, 1), (new, 0)]);
        world.change_list(&list, &[out], FolderChange::Read).await;
        world.settle().await;
        let mut want = all(1..=130, &[kind.travel()], READ);
        want.extend(all(111..=111, &[kind.travel()], UNREAD));
        want.extend(all(900..=900, &[kind.travel()], UNREAD));
        world.assert_all(&want, &format!("{kind:?}")).await;
    }
}

/// The emails of the Thread that are only on the server stay too, also through an email that
/// nobody has.
#[tokio::test(start_paused = true)]
async fn a_thread_out_of_the_selection_does_not_change() {
    for (kind, searches) in [
        (Kind::Imap, false),
        (Kind::Fastmail, false),
        (Kind::Gmail, false),
        (Kind::Gmail, true),
    ] {
        let thread = (kind != Kind::Imap).then_some("t7");
        let on = [kind.travel()];
        let mut here = pages(1..=6, &on);
        here.push(new(7, &on, UNREAD, thread));
        here.push(answer(8, 7, kind, thread));
        let others = vec![
            answer(50, 7, kind, thread),
            answer(51, 50, kind, thread),
            answer(52, 99, kind, thread.is_some().then_some("t99")),
        ];
        let mut others: Vec<Page> = others;
        others.extend(pages(53..=60, &on));
        let found: Vec<RemoteSummary> = here[6..].iter().chain(&others[..3]).map(summary).collect();
        let world = World::new(kind, here, others).await;
        if searches {
            world.fake.script().search_page = found;
        }
        let list = world.list(kind.travel()).await;
        let out = world.thread(7).await;
        assert_eq!(list.emails_of(out), 2);
        let pages = world.fake.script().folder_reads.len();
        let changed = world.change_list(&list, &[out], FolderChange::Trash).await;
        let paged = world.fake.script().folder_reads.len() > pages;
        assert_eq!(paged, !searches, "{kind:?}");
        world.settle().await;
        assert_eq!(changed.emails, 15, "{kind:?}");
        let mut want = all(1..=6, &[kind.trash()], UNREAD);
        want.extend(all(7..=8, &on, UNREAD));
        want.extend(all(50..=51, &on, UNREAD));
        want.extend(all(52..=60, &[kind.trash()], UNREAD));
        world.assert_all(&want, &format!("{kind:?}")).await;
    }
}

/// A subject without words is no search: the look goes through the Folder, whatever a search finds.
#[tokio::test(start_paused = true)]
async fn a_thread_without_words_in_its_subject_stays_out() {
    let kind = Kind::Gmail;
    let on = [kind.travel()];
    let mail = |n| {
        let Page::New(mut m) = new(n, &on, UNREAD, Some("t7")) else {
            unreachable!()
        };
        let raw = String::from_utf8(m.raw).unwrap();
        let raw = raw.replace(&format!("Subject: Gate change {n}"), "Subject: ...");
        m.raw = raw.into_bytes();
        Page::New(m)
    };
    let found = vec![summary(&mail(7))];
    let world = World::new(kind, vec![mail(7)], vec![mail(50)]).await;
    world.fake.script().search_page = found;
    let list = world.list(kind.travel()).await;
    let out = world.thread(7).await;
    let changed = world.change_list(&list, &[out], FolderChange::Trash).await;
    assert_eq!(changed.emails, 0);
}

/// New mail makes one Thread of two: the one that the person took out is in it.
#[tokio::test(start_paused = true)]
async fn a_thread_that_grew_stays_out_of_the_selection() {
    let kind = Kind::Imap;
    let world = World::new(kind, pages(1..=9, &["Travel"]), Vec::new()).await;
    let list = world.list("Travel").await;
    assert_eq!(list.threads(), Some(9));
    let out = world.thread(8).await;
    let Page::New(mut both) = answer(40, 7, kind, None) else {
        unreachable!()
    };
    let raw = String::from_utf8(both.raw).unwrap();
    let names = "References: <msg-8@mail.example.com> <";
    both.raw = raw.replace("References: <", names).into_bytes();
    world.fake.seed(&[Page::New(both)]);
    world.sync(|m| number_of(&m.raw) == 40).await;
    let now = world.thread(8).await;
    assert!(now != out && now == world.thread(7).await);
    world.change_list(&list, &[out], FolderChange::Read).await;
    world.settle().await;
    let mut want = all(1..=6, &["Travel"], READ);
    want.extend(all(7..=8, &["Travel"], UNREAD));
    want.extend(all(9..=9, &["Travel"], READ));
    want.extend(all(40..=40, &["Travel"], UNREAD));
    world.assert_all(&want, "one thread").await;
}

/// Its id of IMAP is another one when its own move ends, after the list.
#[tokio::test(start_paused = true)]
async fn an_email_that_still_moves_into_the_folder_is_in_the_list() {
    for kind in KINDS {
        let here = pages(1..=3, &["INBOX"]);
        let world = World::new(kind, here, pages(50..=55, &[kind.travel()])).await;
        world.fake.script().apply_delay = Some(Duration::from_secs(5));
        let to = world.folder(kind.travel()).await;
        world.change("INBOX", FolderChange::Move(to)).await;
        let list = world.list(kind.travel()).await;
        assert_eq!(list.emails(), 9, "{kind:?}");
        world.settle().await;
        world.change_list(&list, &[], FolderChange::Trash).await;
        world.settle().await;
        let mut want = all(1..=3, &[kind.trash()], UNREAD);
        want.extend(all(50..=55, &[kind.trash()], UNREAD));
        world.assert_all(&want, &format!("{kind:?}")).await;
    }
}

#[tokio::test(start_paused = true)]
async fn delete_for_good_counts_and_takes_the_selection() {
    for kind in KINDS {
        let on = [kind.trash()];
        let world = World::new(kind, pages(1..=20, &on), pages(21..=300, &on)).await;
        let list = world.list(kind.trash()).await;
        world.fake.seed(&[mail(900, &on, UNREAD)]);
        let out = world.thread(5).await;
        let counted = world.engine.count_listed(list.clone(), vec![out]).await;
        assert_eq!(counted.unwrap(), 299);
        let change = FolderChange::DeleteForever;
        let changed = world.change_list(&list, &[out], change).await;
        assert_eq!((changed.emails, changed.undo), (299, None));
        world.settle().await;
        let mut want = all(5..=5, &on, UNREAD);
        want.extend(all(900..=900, &on, UNREAD));
        world.assert_all(&want, &format!("{kind:?}")).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_change_of_the_selection_goes_on_after_a_stop() {
    for kind in KINDS {
        let mut world = travel(kind, 300).await;
        let list = world.list(kind.travel()).await;
        let out = world.thread(9).await;
        world.fake.script().apply_delay = Some(Duration::from_secs(2));
        world.change_list(&list, &[out], FolderChange::Trash).await;
        run_for(1).await;
        world.kill().await;
        world.settle().await;
        let mut want = all(1..=300, &[kind.trash()], UNREAD);
        want.insert(9, state(&[kind.travel()], UNREAD));
        world.assert_all(&want, &format!("{kind:?}")).await;
    }
}

#[tokio::test(start_paused = true)]
async fn without_an_answer_nothing_changes() {
    for kind in KINDS {
        let world = travel(kind, 300).await;
        let before = (world.server(), world.stored().await);
        let error = || Error::Offline("no network".into());
        let folder = world.folder(kind.travel()).await;
        world.fake.script().list_errors.push_back(error());
        let none = world.engine.list_folder(world.account, folder).await;
        assert!(matches!(none, Err(Error::Offline(_))));
        let list = world.list(kind.travel()).await;
        let out = world.thread(5).await;
        for searches in [false, true] {
            {
                let mut script = world.fake.script();
                match searches {
                    false => script.list_errors.push_back(error()),
                    // The list comes, and the look for the emails of the Thread fails.
                    true => script.folder_pages.push_back(Err(error())),
                }
            }
            let change = FolderChange::Trash;
            let answer = world.engine.change_listed(list.clone(), vec![out], change);
            assert!(matches!(answer.await, Err(Error::Offline(_))), "{kind:?}");
        }
        assert_eq!(world.rows("actions"), 0);
        assert_eq!((world.server(), world.stored().await), before);
    }
}

/// The server has the folder new, with other ids: nothing of the list is there.
#[tokio::test(start_paused = true)]
async fn a_list_of_old_ids_changes_nothing() {
    let world = World::new(Kind::Imap, Vec::new(), pages(1..=40, &["Travel"])).await;
    let list = world.list("Travel").await;
    {
        let mut script = world.fake.script();
        let old = std::mem::take(&mut script.server);
        script.server = (old.into_iter())
            .map(|(id, m)| (format!("new-{id}"), m))
            .collect();
    }
    let changed = world.change_list(&list, &[], FolderChange::Trash).await;
    assert_eq!(changed, FolderChanged::default());
    assert_eq!(world.fake.script().applied.len(), 0);
}
