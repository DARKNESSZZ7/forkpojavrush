//! The steps that undo the person's last actions, for the Undo of their toasts. They live in memory
//! only: after a restart there is no Undo.

use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use hyperbox_core::contract::model::{AccountId, MessageId, ThreadId};
use hyperbox_core::contract::{Error, Result};
use hyperbox_sync::{Engine, FolderChangeId};

use crate::commands::{self, Filing, Undo};

/// How many actions keep their steps: only the newest toast shows, so more is a safe margin.
const KEPT: usize = 20;

#[derive(Default)]
pub struct UndoLog(Mutex<Actions>);

#[derive(Default)]
struct Actions {
    /// The number of the last action.
    last: i32,
    /// Oldest first.
    kept: VecDeque<Action>,
    /// The changes of whole Folders that the person undid: their end is no news.
    undone: HashSet<FolderChangeId>,
}

struct Action {
    number: i32,
    steps: Vec<Undo>,
    filing: Option<Filing>,
    /// The Messages of the filing that the person heard about: the server refused their change.
    told: HashSet<i64>,
}

impl Action {
    /// The Messages that an archive, a move or a filing changed.
    fn moved(&self) -> impl Iterator<Item = &(i64, Vec<i64>, Vec<i64>)> {
        self.steps.iter().flat_map(|step| match step {
            Undo::Archived { messages } | Undo::Moved { messages, .. } => messages.as_slice(),
            _ => &[],
        })
    }
}

/// A filing that the server refused for these Threads: they are where they were before it.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused {
    pub filing: Filing,
    pub threads: Vec<ThreadId>,
}

/// The Messages that the step takes back from where the action put them.
fn brought(step: &Undo) -> Vec<i64> {
    match step {
        Undo::Archived { messages } | Undo::Moved { messages, .. } => {
            messages.iter().map(|(id, ..)| *id).collect()
        }
        Undo::Restore { messages } => messages.iter().map(|(id, _)| *id).collect(),
        _ => Vec::new(),
    }
}

/// The changes of whole Folders that the steps undo.
fn whole_folders(steps: &[Undo]) -> Vec<FolderChangeId> {
    steps.iter().filter_map(Undo::whole_folder).collect()
}

/// Nobody can undo these any more.
async fn forget(engine: &Engine, changes: Vec<FolderChangeId>) {
    for change in changes {
        if let Err(e) = engine.forget_folder_change(change).await {
            log::warn!("the undo of a whole folder stays: {e}");
        }
    }
}

impl UndoLog {
    /// Keeps the steps of one action, on any number of Threads, and gives its number for
    /// [`UndoLog::undo`]. 0 when there is nothing to undo. The engine forgets what only the Undo
    /// of an action needed that is too old now.
    pub async fn keep(&self, engine: &Engine, steps: Vec<Undo>, filing: Option<Filing>) -> i32 {
        if steps.is_empty() {
            return 0;
        }
        let (number, dropped) = self.push(steps, filing);
        forget(engine, whole_folders(&dropped)).await;
        number
    }

    /// The number of the action, and the steps of the oldest one when it goes.
    fn push(&self, steps: Vec<Undo>, filing: Option<Filing>) -> (i32, Vec<Undo>) {
        let mut actions = self.actions();
        actions.last += 1;
        let number = actions.last;
        actions.kept.push_back(Action {
            number,
            steps,
            filing,
            told: HashSet::new(),
        });
        let oldest = (actions.kept.len() > KEPT).then(|| actions.kept.pop_front());
        (number, oldest.flatten().map_or_else(Vec::new, |a| a.steps))
    }

    /// Undoes the action, once: a second call does nothing. A step that fails does not stop the
    /// others, and the first error comes back.
    pub async fn undo(&self, engine: &Engine, number: i32) -> Result<()> {
        let steps = self.take(number);
        let folders = whole_folders(&steps);
        self.actions().undone.extend(&folders);
        let undone = commands::undo_each(engine, steps).await;
        if undone.is_err() {
            forget(engine, folders).await;
        }
        undone
    }

    /// Whether the person undid this change of a whole Folder.
    pub fn undid(&self, change: FolderChangeId) -> bool {
        self.actions().undone.contains(&change)
    }

    /// Whether a filing in this Account can still be [`UndoLog::refused`].
    pub fn files(&self, account: AccountId) -> bool {
        let actions = self.actions();
        let mut filings = actions.kept.iter().filter_map(|a| a.filing.as_ref());
        filings.any(|f| f.account == account)
    }

    /// The filings in this Account whose Messages went back to the Folders from before, for the
    /// engine names no Message when a server refuses a change. A filing comes again only when more
    /// of its Messages went back, then with all of them. A Message that a later action changed too
    /// does not count.
    pub async fn refused(&self, engine: &Engine, account: AccountId) -> Result<Vec<Refused>> {
        let mut found = Vec::new();
        for (number, filing, messages) in self.filed(account) {
            let mut back = HashSet::new();
            let mut threads = Vec::new();
            for slice in messages.chunks(commands::READ_SLICE) {
                let (slice, filing) = (slice.to_vec(), filing.clone());
                let read = engine.read(move |store| {
                    let mut back = Vec::new();
                    for id in slice {
                        match store.message(MessageId(id)) {
                            Ok((thread, meta, _)) => {
                                if meta.folders.contains(&filing.folder) != filing.added {
                                    back.push((id, thread));
                                }
                            }
                            Err(Error::NotFound(_)) => {}
                            Err(e) => return Err(e),
                        }
                    }
                    Ok(back)
                });
                for (id, thread) in read.await? {
                    back.insert(id);
                    if !threads.contains(&thread) {
                        threads.push(thread);
                    }
                }
            }
            let mut actions = self.actions();
            // The person can undo the action during the read.
            let Some(action) = actions.kept.iter_mut().find(|a| a.number == number) else {
                continue;
            };
            if !back.is_subset(&action.told) {
                action.told = back;
                found.push(Refused { filing, threads });
            }
        }
        Ok(found)
    }

    /// Takes the Messages that are gone for good out of the archives, the moves and the deletes:
    /// nothing brings them back. The numbers of the actions that have nothing left to undo.
    pub async fn forget_gone(&self, engine: &Engine) -> Result<Vec<i32>> {
        let ids: HashSet<i64> = {
            let actions = self.actions();
            let steps = actions.kept.iter().flat_map(|a| &a.steps);
            steps.flat_map(brought).collect()
        };
        let ids: Vec<i64> = ids.into_iter().collect();
        let mut gone = HashSet::new();
        for slice in ids.chunks(commands::READ_SLICE) {
            let slice = slice.to_vec();
            let read = engine.read(move |store| {
                let mut gone = Vec::new();
                for id in slice {
                    match store.message(MessageId(id)) {
                        Ok(_) => {}
                        Err(Error::NotFound(_)) => gone.push(id),
                        Err(e) => return Err(e),
                    }
                }
                Ok(gone)
            });
            gone.extend(read.await?);
        }
        let mut ended = Vec::new();
        self.actions().kept.retain_mut(|action| {
            action.steps.retain_mut(|step| {
                match step {
                    Undo::Archived { messages } | Undo::Moved { messages, .. } => {
                        messages.retain(|(id, ..)| !gone.contains(id));
                    }
                    Undo::Restore { messages } => messages.retain(|(id, _)| !gone.contains(id)),
                    _ => return true,
                }
                !brought(step).is_empty()
            });
            let left = !action.steps.is_empty();
            if !left {
                ended.push(action.number);
            }
            left
        });
        Ok(ended)
    }

    /// Each filing in the Account with its Messages.
    fn filed(&self, account: AccountId) -> Vec<(i32, Filing, Vec<i64>)> {
        let actions = self.actions();
        let mut later = HashSet::new();
        let mut filed = Vec::new();
        for action in actions.kept.iter().rev() {
            if let Some(filing) = action.filing.as_ref().filter(|f| f.account == account) {
                let folder = filing.folder.0;
                let messages = action.moved().filter(|(id, left, got)| {
                    let changed = if filing.added { got } else { left };
                    changed.contains(&folder) && !later.contains(id)
                });
                let messages = messages.map(|(id, ..)| *id).collect();
                filed.push((action.number, filing.clone(), messages));
            }
            later.extend(action.moved().map(|(id, ..)| *id));
        }
        filed
    }

    fn take(&self, number: i32) -> Vec<Undo> {
        let mut actions = self.actions();
        let at = actions.kept.iter().position(|a| a.number == number);
        at.and_then(|i| actions.kept.remove(i))
            .map(|a| a.steps)
            .unwrap_or_default()
    }

    fn actions(&self) -> MutexGuard<'_, Actions> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use hyperbox_conformance::engine::*;
    use hyperbox_conformance::mail::*;
    use hyperbox_core::contract::Error;
    use hyperbox_core::contract::model::{Flags, FolderId, ThreadId};
    use hyperbox_core::contract::session::Session;
    use hyperbox_core::contract::source::Change;
    use hyperbox_core::contract::store::Store;
    use hyperbox_sync::{DEFAULT_POLL, FolderChange};

    use super::*;

    /// Threads of one Message each, all in the Inbox.
    async fn inbox(count: u32) -> (Setup, Vec<ThreadId>) {
        let fake = Fake::new(imap_folders());
        let messages = (1..=count).map(|n| new(n, &["INBOX"], Flags::default(), None));
        fake.page(messages.collect(), "c1", false);
        let t = setup(imap_account(), fake).await;
        t.start();
        run_for(1).await;
        let mut threads = Vec::new();
        for n in 1..=count {
            threads.push(t.find_remote(&format!("m{n}")).await.0);
        }
        (t, threads)
    }

    async fn moved(t: &Setup, log: &UndoLog, threads: &[ThreadId], to: FolderId) -> i32 {
        let moves = threads.iter().map(|&thread| (thread, to, None)).collect();
        let steps = commands::move_threads(&t.engine, moves).await.undo;
        log.keep(&t.engine, steps, None).await
    }

    /// How many of the Threads are in the Folder.
    async fn inside(t: &Setup, threads: &[ThreadId], folder: FolderId) -> usize {
        let mut n = 0;
        for &thread in threads {
            let messages = t.engine.read(move |s| s.thread(thread)).await.unwrap();
            n += usize::from(messages.iter().all(|(m, _)| m.folders == [folder]));
        }
        n
    }

    fn step(thread: i64) -> Vec<Undo> {
        vec![Undo::Archive { thread }]
    }

    #[test]
    fn the_steps_are_there_once_and_the_oldest_ones_go() {
        let log = UndoLog::default();
        assert_eq!(log.take(0), []);
        let numbers: Vec<i32> = (0..=KEPT as i64)
            .map(|n| log.push(step(n), None).0)
            .collect();
        assert_eq!(log.take(numbers[0]), [], "the oldest action");
        assert_eq!(log.take(numbers[1]), step(1));
        assert_eq!(log.take(numbers[1]), [], "used");
        assert_eq!(log.take(numbers[KEPT]), step(KEPT as i64));
    }

    #[tokio::test(start_paused = true)]
    async fn each_action_has_its_own_undo() {
        let (t, threads) = inbox(3).await;
        let (home, travel) = (t.folder_id("INBOX").await, t.folder_id("Travel").await);
        let log = UndoLog::default();
        let first = moved(&t, &log, &threads[..2], travel).await;
        let second = moved(&t, &log, &threads[2..], travel).await;
        assert_eq!(inside(&t, &threads, travel).await, 3);

        log.undo(&t.engine, first).await.unwrap();
        assert_eq!(inside(&t, &threads[..2], home).await, 2);
        assert_eq!(inside(&t, &threads[2..], travel).await, 1);
        log.undo(&t.engine, second).await.unwrap();
        assert_eq!(inside(&t, &threads, home).await, 3);

        // A second Undo leaves what the person did since.
        moved(&t, &log, &threads, travel).await;
        log.undo(&t.engine, first).await.unwrap();
        assert_eq!(inside(&t, &threads, travel).await, 3);
    }

    /// A Thread of three Messages, in the Inbox, in Travel and in Sent, on each of three accounts.
    async fn three_accounts() -> (Setup, Vec<ThreadId>) {
        let (t, _) = inbox(0).await;
        let mut threads = Vec::new();
        for account in [gmail_account(), imap_account(), outlook_account()] {
            let fake = Fake::new(imap_folders());
            let mail = [(1, "INBOX"), (2, "Travel"), (3, "Sent")];
            let mail = mail.map(|(n, folder)| new(n, &[folder], Flags::default(), Some("t")));
            fake.page(mail.to_vec(), "c1", false);
            let id = t.engine.add_account(account).await.unwrap();
            t.engine
                .start(id, Session::single(fake), DEFAULT_POLL)
                .unwrap();
            run_for(1).await;
            let find = move |s: &dyn Store| s.threads_for_remote(id, &["m1".to_string()]);
            threads.extend(t.engine.read(find).await.unwrap());
        }
        (t, threads)
    }

    fn sorted(mut folders: Vec<FolderId>) -> Vec<FolderId> {
        folders.sort();
        folders
    }

    /// The selection of the Unified Inbox: an archive and a delete, each with one number, on the
    /// threads of three accounts.
    #[tokio::test(start_paused = true)]
    async fn one_undo_for_the_threads_of_three_accounts() {
        let (t, threads) = three_accounts().await;
        let folders = async || {
            let mut all = Vec::new();
            for &thread in &threads {
                let read = move |s: &dyn Store| s.thread(thread);
                let messages = t.engine.read(read).await.unwrap().into_iter();
                all.push(messages.map(|(m, _)| sorted(m.folders)).collect::<Vec<_>>());
            }
            all
        };
        let log = UndoLog::default();
        let before = folders().await;

        let archived = commands::archive_threads(&t.engine, threads.clone()).await;
        assert!(archived.error.is_none(), "{:?}", archived.error);
        assert_eq!(archived.threads, threads);
        let archive = log.keep(&t.engine, archived.undo, None).await;
        let in_archive = folders().await;
        let trashed = commands::trash_threads(&t.engine, threads.clone()).await;
        assert_eq!(trashed.threads, threads);
        let trash = log.keep(&t.engine, trashed.undo, None).await;
        for (thread, archived) in in_archive.iter().zip(&before) {
            assert_ne!(thread, archived);
        }

        log.undo(&t.engine, trash).await.unwrap();
        assert_eq!(folders().await, in_archive);
        log.undo(&t.engine, archive).await.unwrap();
        assert_eq!(folders().await, before);

        // A second Undo leaves what the person did since.
        commands::archive_threads(&t.engine, threads.clone()).await;
        log.undo(&t.engine, archive).await.unwrap();
        assert_eq!(folders().await, in_archive);
    }

    #[tokio::test(start_paused = true)]
    async fn a_thread_that_cannot_come_back_does_not_stop_the_others() {
        let (t, threads) = inbox(3).await;
        let (home, travel) = (t.folder_id("INBOX").await, t.folder_id("Travel").await);
        let log = UndoLog::default();
        let number = moved(&t, &log, &threads, travel).await;
        run_for(5).await;
        let deleted = Change::Deleted {
            remote_id: "m2".into(),
        };
        t.fake.page(vec![deleted], "c2", false);
        t.engine.wake(t.account);
        run_for(5).await;

        let undone = log.undo(&t.engine, number).await;
        assert!(matches!(undone, Err(Error::NotFound(_))), "{undone:?}");
        assert_eq!(inside(&t, &[threads[0], threads[2]], home).await, 2);
    }

    /// An account where a Message can be in several Folders, with two Threads in the Inbox.
    async fn labels() -> (Setup, Vec<ThreadId>, FolderId) {
        let fake = Fake::new(imap_folders());
        let mail = [1, 2].map(|n| new(n, &["INBOX"], Flags::default(), None));
        fake.page(mail.to_vec(), "c1", false);
        let t = setup(gmail_account(), fake).await;
        t.start();
        run_for(1).await;
        let threads = vec![t.find_remote("m1").await.0, t.find_remote("m2").await.0];
        let travel = t.folder_id("Travel").await;
        (t, threads, travel)
    }

    async fn filed(t: &Setup, log: &UndoLog, threads: &[ThreadId], filing: &Filing) -> i32 {
        let done = commands::file_threads(&t.engine, threads.to_vec(), filing.clone()).await;
        assert!(done.error.is_none(), "{:?}", done.error);
        log.keep(&t.engine, done.undo, done.filing).await
    }

    fn travel(t: &Setup, folder: FolderId, added: bool) -> Filing {
        Filing {
            account: t.account,
            folder,
            name: "Travel".into(),
            added,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_filing_that_the_server_refuses_is_told_once() {
        let (t, threads, folder) = labels().await;
        let log = UndoLog::default();
        let adding = travel(&t, folder, true);
        assert!(!log.files(t.account));
        let no = Error::Rejected("no".into());
        let refuse = |on: bool| {
            let mut s = t.fake.script();
            s.apply_errors.clear();
            if on {
                s.apply_errors.insert("m1".into(), no.clone());
            }
        };

        refuse(true);
        filed(&t, &log, &threads, &adding).await;
        assert!(log.files(t.account));
        assert_eq!(log.refused(&t.engine, t.account).await.unwrap(), []);
        run_for(5).await;
        let told = |filing: &Filing| Refused {
            filing: filing.clone(),
            threads: vec![threads[0]],
        };
        let refused = log.refused(&t.engine, t.account).await.unwrap();
        assert_eq!(refused, [told(&adding)]);
        assert_eq!(log.refused(&t.engine, t.account).await.unwrap(), []);

        // The same for a removal, and only the newest filing of a Message counts.
        refuse(false);
        filed(&t, &log, &threads[..1], &adding).await;
        run_for(5).await;
        refuse(true);
        let removing = travel(&t, folder, false);
        filed(&t, &log, &threads, &removing).await;
        run_for(5).await;
        let refused = log.refused(&t.engine, t.account).await.unwrap();
        assert_eq!(refused, [told(&removing)]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_undone_filing_is_not_a_refused_one() {
        let (t, threads, folder) = labels().await;
        let log = UndoLog::default();
        let adding = travel(&t, folder, true);
        let first = filed(&t, &log, &threads[..1], &adding).await;
        filed(&t, &log, &threads[1..], &travel(&t, folder, true)).await;
        log.undo(&t.engine, first).await.unwrap();
        // The person takes the other thread out again: its folder is gone, but no server refused.
        filed(&t, &log, &threads[1..], &travel(&t, folder, false)).await;
        run_for(5).await;
        assert_eq!(log.refused(&t.engine, t.account).await.unwrap(), []);
    }

    /// The steps are in memory only: the new start has none, and its mail stays where it is.
    #[tokio::test(start_paused = true)]
    async fn no_undo_after_a_restart() {
        let (t, threads) = inbox(1).await;
        let travel = t.folder_id("Travel").await;
        let number = moved(&t, &UndoLog::default(), &threads, travel).await;
        let restarted = UndoLog::default();
        restarted.undo(&t.engine, number).await.unwrap();
        assert_eq!(inside(&t, &threads, travel).await, 1);
    }

    /// The mail of an emptied Trash is gone, and so is the Undo of what put it there. The Undo of
    /// other mail stays.
    #[tokio::test(start_paused = true)]
    async fn no_undo_for_mail_that_is_gone_for_good() {
        let (t, threads) = inbox(3).await;
        let log = UndoLog::default();
        let (trash, travel) = (t.folder_id("Trash").await, t.folder_id("Travel").await);
        let gone = commands::trash_threads(&t.engine, threads[..2].to_vec()).await;
        let gone = log.keep(&t.engine, gone.undo, None).await;
        let other = moved(&t, &log, &threads[2..], travel).await;
        run_for(5).await;
        assert_eq!(log.forget_gone(&t.engine).await.unwrap(), Vec::<i32>::new());

        let all = FolderChange::DeleteForever;
        let emptied = t.engine.change_folder(t.account, trash, false, all).await;
        assert_eq!(emptied.unwrap().emails, 2);
        assert_eq!(log.forget_gone(&t.engine).await.unwrap(), [gone]);
        log.undo(&t.engine, gone).await.unwrap();
        log.undo(&t.engine, other).await.unwrap();
        assert_eq!(inside(&t, &threads[2..], travel).await, 0);
    }

    /// "Mark all as read" in the Inbox: the action has the number.
    async fn all_read(t: &Setup, log: &UndoLog) -> (i32, FolderChangeId) {
        let inbox = t.folder_id("INBOX").await;
        let mut done = commands::read_folders(&t.engine, vec![(t.account, inbox)]).await;
        let change = done.remove(0).unwrap().undo.expect("an undo");
        let number = log.keep(&t.engine, vec![change.into()], None).await;
        (number, change)
    }

    fn unread(t: &Setup) -> Vec<String> {
        let server = &t.fake.script().server;
        let unread = server.iter().filter(|(_, m)| !m.flags.seen);
        unread.map(|(id, _)| id.clone()).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn the_undo_of_a_read_folder_brings_back_only_what_was_unread() {
        let (t, threads) = inbox(3).await;
        commands::mark_thread(&t.engine, threads[1], commands::ThreadMark::Read)
            .await
            .unwrap();
        run_for(5).await;
        let before = unread(&t);
        assert_eq!(before.len(), 2);
        let log = UndoLog::default();
        let (number, change) = all_read(&t, &log).await;
        run_for(5).await;
        assert_eq!(unread(&t), Vec::<String>::new());
        assert!(!log.undid(change));

        log.undo(&t.engine, number).await.unwrap();
        run_for(5).await;
        assert_eq!(unread(&t), before);
        assert!(log.undid(change));
    }

    /// The engine has the list of a whole folder only as long as the log has its action.
    #[tokio::test(start_paused = true)]
    async fn the_engine_forgets_a_folder_with_an_action_that_is_too_old() {
        let (t, _) = inbox(2).await;
        let log = UndoLog::default();
        assert_eq!(log.keep(&t.engine, Vec::new(), None).await, 0);
        let (_, change) = all_read(&t, &log).await;
        for n in 1..KEPT as i64 {
            log.keep(&t.engine, step(n), None).await;
        }
        assert_eq!(t.engine.undo_folder_change(change).await.unwrap(), 2);
        // The engine forgets one after its Undo, so the same with a new one.
        let log = UndoLog::default();
        let (_, change) = all_read(&t, &log).await;
        for n in 0..KEPT as i64 {
            log.keep(&t.engine, step(n), None).await;
        }
        let forgotten = t.engine.undo_folder_change(change).await;
        assert!(
            matches!(forgotten, Err(Error::NotFound(_))),
            "{forgotten:?}"
        );
    }

    /// The Unified Inbox: each account at the same time, with one Undo for those that changed.
    #[tokio::test(start_paused = true)]
    async fn an_account_that_does_not_answer_stops_no_other() {
        let (t, _) = inbox(2).await;
        let id = t.engine.add_account(outlook_account()).await.unwrap();
        let inbox = t.folder_id("INBOX").await;
        let folders = vec![(id, FolderId(99)), (t.account, inbox)];
        let done = commands::read_folders(&t.engine, folders).await;
        assert!(matches!(done[0], Err(Error::Offline(_))), "{:?}", done[0]);
        let changed = done[1].as_ref().unwrap();
        assert_eq!(changed.emails, 2);
        run_for(5).await;
        assert_eq!(unread(&t).len(), 0);
        let log = UndoLog::default();
        let steps = vec![changed.undo.unwrap().into()];
        let number = log.keep(&t.engine, steps, None).await;
        log.undo(&t.engine, number).await.unwrap();
        run_for(5).await;
        assert_eq!(unread(&t).len(), 2);
    }
}
