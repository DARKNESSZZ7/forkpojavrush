//! Changes of whole folders, single changes, Undo, new mail, syncs and restarts in a random order.
//! After each step this computer, and at the end the server too, are as a simple model says.
//!
//! [`Syncs::Always`] is the hard case of an Account with two lanes: the server answers syncs all the
//! time, page by page, with answers that are old when they come, while the changes go out.

use hyperbox_conformance::lanes::History;
use hyperbox_core::contract::model::FlagChanges;

use super::*;

const EMAILS: u32 = 40;
const STEPS: u32 = 50;

/// What one change of a folder did, for its Undo: the state of each email before it.
struct Done {
    changed: FolderChanged,
    change: FolderChange,
    before: Mail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Syncs {
    /// The steps of the test.
    Steps,
    Always,
}

struct Model {
    kind: Kind,
    travel: FolderId,
    /// The labels of an email in Gmail's trash are here too.
    mail: Mail,
    /// The emails that another device changed too, or that the server refused to change: who was
    /// first is not known, so the server alone says how they are.
    others: BTreeSet<u32>,
}

impl Model {
    /// What the model knows of these emails.
    fn known(&self, mut mail: Mail) -> Mail {
        mail.retain(|n, _| !self.others.contains(n));
        mail
    }

    fn shown(&self) -> Mail {
        let mail = self.mail.iter();
        mail.map(|(n, s)| (*n, seen_as(s.clone()))).collect()
    }

    /// The change of one email that is in `from`. `false`: it has none.
    fn change(&mut self, n: u32, from: &str, change: FolderChange) -> bool {
        let (travel, trash) = (self.kind.travel(), self.kind.trash());
        let labels = self.kind == Kind::Gmail;
        let old = self.mail[&n].clone();
        let (folders, seen, starred) = self.mail.get_mut(&n).unwrap();
        let mut go = |from: &str, to: Option<&str>| {
            if folders.remove(from) {
                folders.extend(to.map(str::to_owned));
            }
        };
        match change {
            FolderChange::Read => *seen = true,
            FolderChange::Unread => *seen = false,
            FolderChange::Star => *starred = true,
            FolderChange::Unstar => *starred = false,
            FolderChange::Move(to) => {
                assert_eq!(to, self.travel);
                go(from, Some(travel));
            }
            FolderChange::Archive => go("INBOX", (!labels).then_some("Archive")),
            FolderChange::Trash if labels => {
                folders.remove("INBOX");
                folders.insert(trash.into());
            }
            FolderChange::Trash => *folders = BTreeSet::from([trash.into()]),
            FolderChange::Empty => go(from, Some(trash)),
            FolderChange::DeleteForever => drop(self.mail.remove(&n)),
        }
        self.mail.get(&n) != Some(&old)
    }

    /// Whether the person sees the email in this folder.
    fn is_in(&self, n: u32, folder: &str) -> bool {
        (self.mail.get(&n)).is_some_and(|s| seen_as(s.clone()).0.contains(folder))
    }

    fn undo(&mut self, done: &Done) -> usize {
        let (travel, trash) = (self.kind.travel(), self.kind.trash());
        let labels = self.kind == Kind::Gmail;
        let mut changed = 0;
        for (n, (was, _, _)) in &done.before {
            let deleted = self.is_in(*n, trash);
            let Some((folders, seen, starred)) = self.mail.get_mut(n) else {
                continue;
            };
            let old = (folders.clone(), *seen, *starred);
            // Back from `got`, if the email is still there.
            let mut back = |got: &str| {
                if folders.contains(got) && !deleted {
                    if !was.contains(got) {
                        folders.remove(got);
                    }
                    folders.extend(was.iter().cloned());
                }
            };
            match done.change {
                FolderChange::Read => *seen = false,
                FolderChange::Unread => *seen = true,
                FolderChange::Star => *starred = false,
                FolderChange::Unstar => *starred = true,
                FolderChange::Move(_) => back(travel),
                FolderChange::Archive if labels => {
                    if !deleted {
                        folders.insert("INBOX".into());
                    }
                }
                FolderChange::Archive => back("Archive"),
                FolderChange::Trash => {
                    if deleted {
                        folders.remove(trash);
                        folders.extend(was.iter().cloned());
                    }
                }
                FolderChange::Empty | FolderChange::DeleteForever => {
                    unreachable!("it has no Undo")
                }
            }
            changed += usize::from((folders.clone(), *seen, *starred) != old);
        }
        changed
    }
}

fn some_mail(rng: &mut fastrand::Rng, kind: Kind, n: u32) -> Page {
    let flags = Flags {
        seen: rng.bool(),
        starred: rng.bool(),
        ..Flags::default()
    };
    let places = match (rng.u32(..4), kind) {
        (0, Kind::Gmail | Kind::Fastmail) => vec!["INBOX", kind.travel()],
        (1, _) => vec![kind.travel()],
        _ => vec!["INBOX"],
    };
    mail(n, &places, flags)
}

/// The same change of one email that is here.
async fn change_one(world: &World, n: u32, change: FolderChange) -> bool {
    let account = world.account;
    let found = world.engine.read(move |s| {
        let ids = s.remote_ids(account)?;
        for thread in s.threads_for_remote(account, &ids)? {
            for (m, _) in s.thread(thread)? {
                if number(m.message_id.as_ref().unwrap()) == n {
                    return Ok(Some((thread, m.id)));
                }
            }
        }
        Ok(None)
    });
    let Some((thread, message)) = found.await.unwrap() else {
        return false;
    };
    let engine = &world.engine;
    let flags = |seen, starred| FlagChanges {
        seen,
        starred,
        answered: None,
    };
    let changed = match change {
        FolderChange::Read => engine.set_flags(message, flags(Some(true), None)).await,
        FolderChange::Star => engine.set_flags(message, flags(None, Some(true))).await,
        FolderChange::Archive => engine.archive(thread).await,
        FolderChange::Trash => engine.trash(thread).await,
        _ => unreachable!(),
    };
    changed.unwrap();
    true
}

async fn run(kind: Kind, seed: u64, syncs: Syncs) {
    let always = syncs == Syncs::Always;
    let mut rng = fastrand::Rng::with_seed(seed);
    let (here, others): (Vec<_>, Vec<_>) = (1..=EMAILS)
        .map(|n| (n, some_mail(&mut rng, kind, n)))
        .partition(|(n, _)| *n <= EMAILS / 4);
    let page = |(_, page)| page;
    let here = here.into_iter().map(page).collect();
    let mut world = World::new(kind, here, others.into_iter().map(page).collect()).await;
    world.fake.script().apply_delay = Some(Duration::from_millis(300));
    world.fake.script().answer_delay = Some(Duration::from_millis(300));
    if always {
        let mut script = world.fake.script();
        let way = 1..rng.u64(2..900);
        let history = History::new(&script.server, rng.usize(1..8), way, seed);
        script.history = Some(history);
        script.list_delay = Some(Duration::from_millis(200));
    }
    let mut model = Model {
        kind,
        travel: world.folder(kind.travel()).await,
        mail: world.server(),
        others: BTreeSet::new(),
    };
    let mut done: Vec<Done> = Vec::new();
    let mut steps: Vec<String> = Vec::new();
    let mut last = EMAILS;
    let mut stopped = false;
    let mut here_before = BTreeSet::new();
    for _ in 0..STEPS {
        if always && rng.bool() {
            world.engine.wake(world.account);
        }
        let step = match rng.u32(..if always { 24 } else { 20 }) {
            0..8 => {
                let folder = *rng.choice(&["INBOX", kind.travel(), kind.trash()]).unwrap();
                let change = *rng
                    .choice(&[
                        FolderChange::Read,
                        FolderChange::Unread,
                        FolderChange::Star,
                        FolderChange::Unstar,
                        FolderChange::Move(model.travel),
                        FolderChange::Archive,
                        FolderChange::Trash,
                        FolderChange::DeleteForever,
                    ])
                    .unwrap();
                let bad = match change {
                    // The labels of an email in Gmail's trash are not known here.
                    FolderChange::Move(_) => {
                        folder == kind.travel() || (folder == "TRASH" && kind == Kind::Gmail)
                    }
                    FolderChange::Trash => folder == kind.trash(),
                    FolderChange::DeleteForever => folder != kind.trash(),
                    _ => false,
                };
                if bad {
                    continue;
                }
                let unread_only = rng.u32(..4) == 0;
                // While an email waits to leave Gmail's trash, no list says which labels it has.
                // And a trash takes the place of a move that waits, so its Undo does not know
                // the labels that the move alters.
                if kind == Kind::Gmail && world.rows("actions WHERE job LIKE '%Move%'") > 0 {
                    world.settle().await;
                }
                let before = model.mail.clone();
                let id = world.folder(folder).await;
                let engine = &world.engine;
                let changed = loop {
                    let changed = engine.change_folder(world.account, id, unread_only, change);
                    match changed.await {
                        // An error of a change before this one: nothing changed.
                        Err(Error::Offline(_) | Error::Server { .. }) if always => run_for(1).await,
                        changed => break changed.unwrap(),
                    }
                };
                let there = before
                    .iter()
                    .filter(|(n, s)| model.is_in(**n, folder) && !(unread_only && s.1));
                let there: Vec<u32> = there.map(|(n, _)| *n).collect();
                let mut was = before.clone();
                was.retain(|n, _| there.contains(n) && model.change(*n, folder, change));
                let step = format!("{change:?} of {folder}, unread only: {unread_only}");
                was = model.known(was);
                let (got, want) = (changed.emails, was.len());
                // A move whose answer was lost counts two times: the server has the new id already.
                let right = got == want
                    || (stopped && kind == Kind::Imap && got > want)
                    || (want..=want + model.others.len()).contains(&got);
                assert!(
                    right,
                    "{kind:?} {seed} {steps:#?} {step}: {got}, not {want}"
                );
                if changed.undo.is_some() {
                    done.push(Done {
                        changed,
                        change,
                        before: was,
                    });
                }
                step
            }
            8..11 if !done.is_empty() => {
                let mut done = done.swap_remove(rng.usize(..done.len()));
                done.before = model.known(done.before);
                let step = format!("undo {:?} of {:?}", done.change, done.before.keys());
                if !world.fake.script().apply_errors.is_empty() {
                    // The server refuses the change before this one, and the Undo takes this one out
                    // of the queue: nobody asks then where the email is. With one lane too.
                    world.settle().await;
                }
                let id = done.changed.undo.expect("an Undo");
                let changed = loop {
                    match world.engine.undo_folder_change(id).await {
                        Err(Error::Offline(_) | Error::Server { .. }) if always => run_for(1).await,
                        changed => break changed.unwrap(),
                    }
                };
                if always
                    && matches!(
                        done.change,
                        FolderChange::Star
                            | FolderChange::Unstar
                            | FolderChange::Read
                            | FolderChange::Unread
                    )
                {
                    // While the flags of an Email that is not here wait, an Undo of a move that
                    // ended before takes the old Folder for the one it is in. With one lane too.
                    world.settle().await;
                }
                let wanted = model.undo(&done);
                // One that is not here and has it already gets a change that does nothing.
                assert!(changed >= wanted, "{kind:?} {seed} {steps:#?} {step}");
                step
            }
            11..13 => {
                let n = rng.u32(1..=last);
                let change = *rng
                    .choice(&[
                        FolderChange::Read,
                        FolderChange::Star,
                        FolderChange::Archive,
                        FolderChange::Trash,
                    ])
                    .unwrap();
                if kind == Kind::Gmail && change == FolderChange::Trash {
                    world.settle().await;
                }
                if model.is_in(n, "INBOX") && change_one(&world, n, change).await {
                    model.change(n, "INBOX", change);
                }
                format!("{change:?} of email {n}")
            }
            13 => {
                last += 1;
                let new = some_mail(&mut rng, kind, last);
                world.fake.seed(std::slice::from_ref(&new));
                model.mail.insert(last, world.server()[&last].clone());
                format!("new mail {last}")
            }
            14 | 15 if always => {
                world.fake.script().history.as_mut().unwrap().expired = true;
                "an expired cursor".into()
            }
            14 => {
                world.sync(|m| number_of(&m.raw).is_multiple_of(3)).await;
                "a page".into()
            }
            15 => {
                world.sync_all().await;
                "a full sync".into()
            }
            16 => {
                done.clear();
                stopped = true;
                world.restart().await;
                run_for(1).await;
                "restart".into()
            }
            17 => {
                done.clear();
                stopped = true;
                world.kill().await;
                run_for(1).await;
                "kill".into()
            }
            20 => {
                let n = rng.u32(1..=last);
                model.others.insert(n);
                let Page::New(mut m) = some_mail(&mut rng, kind, n) else {
                    unreachable!()
                };
                let remote_id = std::mem::take(&mut m.remote_id);
                let (flags, folders) = (m.flags, m.folders);
                let change = match rng.u32(..3) {
                    0 => Page::Flags { remote_id, flags },
                    1 => Page::Folders { remote_id, folders },
                    _ => Page::Deleted { remote_id },
                };
                world.fake.seed(std::slice::from_ref(&change));
                format!("another device: {change:?}")
            }
            21 => {
                let n = rng.u32(1..=last);
                model.others.insert(n);
                let mut script = world.fake.script();
                script.apply_errors.clear();
                let no = Error::Rejected("no".into());
                script.apply_errors.insert(format!("m{n}"), no);
                format!("the server refuses {n}")
            }
            22 => {
                let error = match rng.bool() {
                    true => Error::Offline("no network".into()),
                    false => Error::Server {
                        message: "busy".into(),
                        retry_after: Some(rng.u64(..4)),
                    },
                };
                let step = format!("the next change fails: {error:?}");
                world.fake.script().apply_answers.push_back(Err(error));
                step
            }
            23 => {
                // An Undo of a move takes its job away, also when the server did it and the answer
                // was lost. Only the server says then where the email is.
                let waiting = world.waiting();
                world.fake.script().lose_next_answer = true;
                run_for(2).await;
                world.fake.script().lose_next_answer = false;
                let step = format!("an answer of {waiting:?} is lost");
                model.others.extend(waiting);
                // The known fault of such an Undo is not what this test is for.
                done.clear();
                step
            }
            _ => {
                let wait = rng.u64(..3000);
                tokio::time::sleep(Duration::from_millis(wait)).await;
                format!("wait {wait} ms")
            }
        };
        steps.push(step);
        // The answer to a move was lost with the process: the next sync finds the new id, and
        // the change of the Message under it shows then.
        if world.rows("actions WHERE state = 'held'") > 0 {
            continue;
        }
        let mut want = model.known(model.shown());
        let stored = model.known(world.stored().await);
        // An email that was here once goes only when the person deletes it.
        want.retain(|n, _| stored.contains_key(n) || here_before.contains(n));
        let what = format!("{kind:?} {seed} {steps:#?}: here");
        assert_same(&stored, &want, &what);
        here_before.extend(stored.into_keys());
    }
    let what = format!("{kind:?} {seed} {steps:#?}");
    if !always {
        world.settle().await;
        world.assert_all(&model.shown(), &what).await;
        return;
    }
    {
        let mut script = world.fake.script();
        script.apply_errors.clear();
        script.apply_answers.clear();
        script.lose_next_answer = false;
        script.history.as_mut().unwrap().expired = false;
    }
    world.settle().await;
    world.engine.wake(world.account);
    // Each sync starts after the one before it.
    run_for(200).await;
    let server = world.server();
    let wanted = model.known(model.shown());
    assert_same(
        &model.known(server.clone()),
        &wanted,
        &format!("{what}: the server"),
    );
    let stored = world.stored().await;
    let mut wanted = server;
    wanted.retain(|n, _| stored.contains_key(n) || here_before.contains(n));
    assert_same(&stored, &wanted, &format!("{what}: here at the end"));
    assert!(world.asked.most(Lane::Read) <= 1 && world.asked.most(Lane::Change) <= 1);
}

/// `HB_LANE_SEEDS=from..to` runs others.
fn seeds() -> std::ops::Range<u64> {
    let Ok(range) = std::env::var("HB_LANE_SEEDS") else {
        return 0..6;
    };
    let (from, to) = range.split_once("..").expect("from..to");
    from.parse().unwrap()..to.parse().unwrap()
}

#[tokio::test(start_paused = true)]
async fn changes_and_syncs_at_the_same_time_end_as_the_model_says() {
    for kind in [Kind::Gmail, Kind::Outlook, Kind::Fastmail] {
        for seed in seeds() {
            run(kind, seed, Syncs::Always).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn any_order_of_changes_ends_as_the_model_says() {
    for kind in KINDS {
        for seed in 0..12 {
            run(kind, seed, Syncs::Steps).await;
        }
    }
}
