//! The mail actions on a Thread, without Qt: the UI's bridge objects and the agents' tools both
//! call these, so an action takes one path (the store first, then the sync engine's queue; offline
//! it waits in the queue). Each returns the steps that undo exactly what it changed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use hyperbox_core::contract::model::{
    AccountId, FlagChanges, FolderId, FolderRole, MessageId, MessageMeta, ThreadId, ThreadRow,
};
use hyperbox_core::contract::{Error, Result};
use hyperbox_sync::{
    Change, Engine, FolderChange, FolderChangeId, FolderChanged, FolderList, Mark, Moved,
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

/// A Message with its read mark and its star before an action. `None`: the action did not change
/// it. An older version saved both.
type FlagsBefore = (i64, Option<bool>, Option<bool>);

/// A Message with the Folders that it left and got.
type MovedMessage = (i64, Vec<i64>, Vec<i64>);

/// One step that undoes an action. A list of them runs newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Undo {
    /// The marks that the action changed, as they were.
    Flags {
        messages: Vec<FlagsBefore>,
    },
    Archive {
        thread: i64,
    },
    /// From an older version, which saved no Messages with an archive.
    Unarchive {
        thread: i64,
    },
    /// Out of the archive, or an action that added or removed a Folder: each Message that it
    /// changed, with the Folders it left and got.
    Archived {
        messages: Vec<MovedMessage>,
    },
    /// The Folders that the Thread's Messages got or lost.
    Folders {
        thread: i64,
        add: Vec<i64>,
        remove: Vec<i64>,
    },
    /// Out of the Folder `to`: each Message that moved, with the Folders it left and got.
    Moved {
        to: i64,
        messages: Vec<MovedMessage>,
    },
    /// Out of the trash: each Message with the Folders it was in.
    Restore {
        messages: Vec<(i64, Vec<i64>)>,
    },
    /// A change of a whole Folder: the engine has the list of what it changed, until the app stops.
    WholeFolder {
        account: i64,
        change: i64,
    },
}

impl From<FolderChangeId> for Undo {
    fn from(change: FolderChangeId) -> Self {
        Self::WholeFolder {
            account: change.account.0,
            change: change.id,
        }
    }
}

impl Undo {
    /// The number of the change in the engine, for [`Undo::WholeFolder`].
    pub fn whole_folder(&self) -> Option<FolderChangeId> {
        match *self {
            Self::WholeFolder { account, change } => Some(FolderChangeId {
                account: AccountId(account),
                id: change,
            }),
            _ => None,
        }
    }
}

/// A mark for whole Threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadMark {
    /// Every Message.
    Read,
    /// The newest Message.
    Unread,
    /// The newest Message.
    Star,
    /// Every Message with a star.
    Unstar,
}

impl ThreadMark {
    fn changes(self) -> FlagChanges {
        let (seen, starred) = match self {
            Self::Read => (Some(true), None),
            Self::Unread => (Some(false), None),
            Self::Star => (None, Some(true)),
            Self::Unstar => (None, Some(false)),
        };
        FlagChanges {
            seen,
            starred,
            answered: None,
        }
    }

    /// Whether the row of a Thread says that no Message of it can change.
    fn done(self, row: &ThreadRow) -> bool {
        match self {
            Self::Read => !row.unread,
            Self::Unstar => !row.starred,
            Self::Unread | Self::Star => false,
        }
    }

    /// The Messages of a Thread, oldest first, that change.
    fn targets(self, messages: Vec<MessageMeta>) -> Vec<MessageMeta> {
        let skip = match self {
            Self::Read | Self::Unstar => 0,
            Self::Unread | Self::Star => messages.len().saturating_sub(1),
        };
        let changes = |m: &MessageMeta| match self {
            Self::Read => !m.flags.seen,
            Self::Unread => m.flags.seen,
            Self::Star => !m.flags.starred,
            Self::Unstar => m.flags.starred,
        };
        messages.into_iter().skip(skip).filter(changes).collect()
    }
}

/// What [`mark_threads`] did: how many Threads changed, the steps that undo them all, and why the
/// rest did not change.
#[derive(Debug, Default)]
pub struct MarkedThreads {
    pub changed: usize,
    pub undo: Vec<Undo>,
    pub error: Option<Error>,
}

/// How many Threads or Messages one read takes. A read loads the text of each Message too, and
/// the engine does nothing else during it.
pub const READ_SLICE: usize = 200;

/// Marks the Threads in one change. A Thread that is gone is left out; `Error::NotFound` when none
/// is left.
pub async fn mark_threads(
    engine: &Engine,
    threads: Vec<ThreadId>,
    mark: ThreadMark,
) -> Result<MarkedThreads> {
    let ids = threads.clone();
    let rows = engine.read(move |store| store.thread_rows(&ids)).await?;
    if rows.is_empty() && !threads.is_empty() {
        return Err(Error::NotFound("This thread is gone.".into()));
    }
    let open: HashSet<ThreadId> = rows
        .iter()
        .filter(|row| !mark.done(row))
        .map(|row| row.id)
        .collect();
    let threads: Vec<ThreadId> = threads.into_iter().filter(|t| open.contains(t)).collect();

    let mut marks = Vec::new();
    let mut thread_of = HashMap::new();
    for slice in threads.chunks(READ_SLICE) {
        let slice = slice.to_vec();
        let read = engine.read(move |store| {
            let mut found = Vec::new();
            for thread in slice {
                match store.thread(thread) {
                    Ok(messages) => {
                        let messages = messages.into_iter().map(|(meta, _)| meta).collect();
                        let targets = mark.targets(messages).into_iter();
                        found.extend(targets.map(|m| (thread, Mark::new(m, mark.changes()))));
                    }
                    Err(Error::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(found)
        });
        for (thread, message) in read.await? {
            thread_of.insert(message.message, thread);
            marks.push(message);
        }
    }
    if marks.is_empty() {
        return Ok(MarkedThreads::default());
    }
    let marked = engine.mark(marks).await?;
    let changed: HashSet<_> = marked.messages.iter().map(|m| thread_of.get(m)).collect();
    // The mark was the other one before: only a Message with the other one changed.
    let FlagChanges { seen, starred, .. } = mark.changes();
    let before = |id: &MessageId| (id.0, seen.map(|on| !on), starred.map(|on| !on));
    let messages: Vec<_> = marked.messages.iter().map(before).collect();
    Ok(MarkedThreads {
        changed: changed.len(),
        undo: if messages.is_empty() {
            Vec::new()
        } else {
            vec![Undo::Flags { messages }]
        },
        error: marked.error,
    })
}

/// [`mark_threads`] for one Thread.
pub async fn mark_thread(engine: &Engine, thread: ThreadId, mark: ThreadMark) -> Result<Vec<Undo>> {
    let marked = mark_threads(engine, vec![thread], mark).await?;
    marked.error.map_or(Ok(marked.undo), Err)
}

/// Marks every email of each Folder as read, also the ones that are not on this computer. The
/// Folders do not wait for each other, and the answers have their order.
pub async fn read_folders(
    engine: &Engine,
    folders: Vec<(AccountId, FolderId)>,
) -> Vec<Result<FolderChanged>> {
    let read = |(account, folder)| {
        let engine = engine.clone();
        async move {
            engine
                .change_folder(account, folder, true, FolderChange::Read)
                .await
        }
    };
    together(folders.into_iter().map(read)).await
}

/// Every email that each Folder has now, to change them later as one selection.
pub async fn list_folders(
    engine: &Engine,
    folders: Vec<(AccountId, FolderId)>,
) -> Vec<Result<FolderList>> {
    let list = |(account, folder)| {
        let engine = engine.clone();
        async move { engine.list_folder(account, folder).await }
    };
    together(folders.into_iter().map(list)).await
}

/// Listed Folders, each with the Threads that stay as they are.
type Listed = Vec<(Arc<FolderList>, Vec<ThreadId>)>;

/// Changes the emails of each list that are still in its Folder, as [`read_folders`] does.
pub async fn change_listed(
    engine: &Engine,
    lists: Listed,
    change: FolderChange,
) -> Vec<Result<FolderChanged>> {
    let work = |(list, without)| {
        let engine = engine.clone();
        async move { engine.change_listed(list, without, change).await }
    };
    together(lists.into_iter().map(work)).await
}

/// How many emails a delete for good takes from each list.
pub async fn count_listed(engine: &Engine, lists: Listed) -> Vec<Result<usize>> {
    let work = |(list, without)| {
        let engine = engine.clone();
        async move { engine.count_listed(list, without).await }
    };
    together(lists.into_iter().map(work)).await
}

/// Runs the work at the same time and gives the answers in order.
async fn together<T: Send + 'static>(
    work: impl Iterator<Item = impl Future<Output = Result<T>> + Send + 'static>,
) -> Vec<Result<T>> {
    let mut running = JoinSet::new();
    for (at, work) in work.enumerate() {
        running.spawn(async move { (at, work.await) });
    }
    let mut done = running.join_all().await;
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, answer)| answer).collect()
}

/// Gives each Message its marks back. One that is gone is left out; `Error::NotFound` when none is
/// left.
async fn undo_marks(engine: &Engine, messages: Vec<FlagsBefore>) -> Result<()> {
    let mut marks = Vec::new();
    for slice in messages.chunks(READ_SLICE) {
        let slice = slice.to_vec();
        let read = engine.read(move |store| {
            let mut found = Vec::new();
            for (id, seen, starred) in slice {
                let changes = FlagChanges {
                    seen,
                    starred,
                    answered: None,
                };
                match store.message(MessageId(id)) {
                    Ok((_, meta, _)) => found.push(Mark::new(meta, changes)),
                    Err(Error::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(found)
        });
        marks.extend(read.await?);
    }
    if marks.is_empty() {
        return Err(Error::NotFound("These messages are gone.".into()));
    }
    engine.mark(marks).await?.error.map_or(Ok(()), Err)
}

/// What an action on many Threads did: the Threads that changed, in order, the steps that undo
/// them all, and the first reason why another one did not change.
#[derive(Debug, Default)]
pub struct MovedThreads {
    pub threads: Vec<ThreadId>,
    pub undo: Vec<Undo>,
    pub error: Option<Error>,
    /// The Folder that the Threads got or left with "Add to folder…" or its remove button.
    pub filing: Option<Filing>,
}

/// One Folder more or less for Threads of one Account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filing {
    pub account: AccountId,
    pub folder: FolderId,
    /// The Folder's name for the person.
    pub name: String,
    pub added: bool,
}

/// Changes the Threads together, each one once. One that cannot change does not stop the others.
async fn change_threads(engine: &Engine, changes: Vec<(ThreadId, Change)>) -> MovedThreads {
    let mut done = MovedThreads::default();
    let undos: Vec<_> = changes.iter().map(|(t, c)| (*t, undo_of(c))).collect();
    let changes = changes.into_iter().map(|(_, change)| change).collect();
    let results = match engine.change(changes).await {
        Ok(results) => results,
        Err(e) => {
            done.error = Some(e);
            return done;
        }
    };
    for ((thread, undo), result) in undos.into_iter().zip(results) {
        match result {
            Ok(messages) if messages.is_empty() => {}
            Ok(messages) => {
                done.threads.push(thread);
                done.undo.push(undo(messages));
            }
            Err(e) => done.error = done.error.or(Some(e)),
        }
    }
    done
}

/// How the step that undoes `change` comes from what it did.
fn undo_of(change: &Change) -> Box<dyn Fn(Vec<Moved>) -> Undo + Send> {
    let ids = |folders: Vec<FolderId>| folders.into_iter().map(|f| f.0).collect::<Vec<_>>();
    let moved = move |messages: Vec<Moved>| -> Vec<MovedMessage> {
        let message = |m: Moved| (m.message.0, ids(m.left), ids(m.got));
        messages.into_iter().map(message).collect()
    };
    match change {
        Change::Trash(_) => Box::new(move |messages| {
            let message = |m: Moved| (m.message.0, ids(m.left));
            Undo::Restore {
                messages: messages.into_iter().map(message).collect(),
            }
        }),
        Change::Move { to, .. } => {
            let to = to.0;
            Box::new(move |messages| Undo::Moved {
                to,
                messages: moved(messages),
            })
        }
        _ => Box::new(move |messages| Undo::Archived {
            messages: moved(messages),
        }),
    }
}

/// Takes the Threads out of the Inbox.
pub async fn archive_threads(engine: &Engine, threads: Vec<ThreadId>) -> MovedThreads {
    let changes = threads.into_iter().map(|t| (t, Change::Archive(t)));
    change_threads(engine, changes.collect()).await
}

/// To the trash; the undo puts each Message back in the Folders it was in. A Message that was in
/// the trash before stays there.
pub async fn trash_threads(engine: &Engine, threads: Vec<ThreadId>) -> MovedThreads {
    let changes = threads.into_iter().map(|t| (t, Change::Trash(t)));
    change_threads(engine, changes.collect()).await
}

/// Moves each Thread to its Folder, out of the one after it. Without that one the engine finds
/// what each Message leaves.
pub async fn move_threads(
    engine: &Engine,
    moves: Vec<(ThreadId, FolderId, Option<FolderId>)>,
) -> MovedThreads {
    let change = |(thread, to, from)| (thread, Change::Move { thread, to, from });
    change_threads(engine, moves.into_iter().map(change).collect()).await
}

/// Adds the Threads to the Folder of `filing`, or takes them out of it. Out of the Inbox is
/// [`archive_threads`], so a server gets the same change and the Undo is the same.
pub async fn file_threads(engine: &Engine, threads: Vec<ThreadId>, filing: Filing) -> MovedThreads {
    let (account, folder) = (filing.account, filing.folder);
    let role = engine.read(move |store| {
        let folders = store.folders(account)?;
        Ok(folders.iter().find(|f| f.id == folder).and_then(|f| f.role))
    });
    let done = match role.await {
        Err(e) => MovedThreads {
            error: Some(e),
            ..Default::default()
        },
        Ok(Some(FolderRole::Inbox)) if !filing.added => archive_threads(engine, threads).await,
        Ok(_) => {
            let (add, remove) = match filing.added {
                true => (vec![folder], Vec::new()),
                false => (Vec::new(), vec![folder]),
            };
            let change = |thread| {
                let (add, remove) = (add.clone(), remove.clone());
                (
                    thread,
                    Change::Folders {
                        thread,
                        add,
                        remove,
                    },
                )
            };
            change_threads(engine, threads.into_iter().map(change).collect()).await
        }
    };
    MovedThreads {
        filing: Some(filing),
        ..done
    }
}

/// The undo steps of an action on one Thread; none when nothing changed.
fn alone(done: MovedThreads) -> Result<Vec<Undo>> {
    done.error.map_or(Ok(done.undo), Err)
}

/// [`archive_threads`] for one Thread.
pub async fn archive(engine: &Engine, thread: ThreadId) -> Result<Vec<Undo>> {
    alone(archive_threads(engine, vec![thread]).await)
}

pub async fn unarchive(engine: &Engine, thread: ThreadId) -> Result<Vec<Undo>> {
    engine.unarchive(thread).await?;
    Ok(vec![Undo::Archive { thread: thread.0 }])
}

/// [`move_threads`] for one Thread.
pub async fn move_thread(
    engine: &Engine,
    thread: ThreadId,
    to: FolderId,
    from: Option<FolderId>,
) -> Result<Vec<Undo>> {
    alone(move_threads(engine, vec![(thread, to, from)]).await)
}

/// [`trash_threads`] for one Thread.
pub async fn trash(engine: &Engine, thread: ThreadId) -> Result<Vec<Undo>> {
    alone(trash_threads(engine, vec![thread]).await)
}

/// Adds the Folders `add` to the Thread's Messages and takes `remove` away. The undo gives each
/// back only where the move changed it.
pub async fn move_to(
    engine: &Engine,
    thread: ThreadId,
    add: Vec<FolderId>,
    remove: Vec<FolderId>,
) -> Result<Vec<Undo>> {
    let before = folders_of(engine, thread).await?;
    let added: Vec<i64> = add
        .iter()
        .filter(|f| !before.iter().all(|m| m.contains(f)))
        .map(|f| f.0)
        .collect();
    let removed: Vec<i64> = remove
        .iter()
        .filter(|f| before.iter().any(|m| m.contains(f)))
        .map(|f| f.0)
        .collect();
    engine.move_to(thread, add, remove).await?;
    Ok(vec![Undo::Folders {
        thread: thread.0,
        add: removed,
        remove: added,
    }])
}

/// What undoes a step.
enum Back {
    Change(Change),
    Marks(Vec<FlagsBefore>),
    WholeFolder(FolderChangeId),
}

fn change_back(step: Undo) -> Back {
    let ids = |folders: Vec<i64>| folders.into_iter().map(FolderId).collect::<Vec<_>>();
    let moved = |messages: Vec<MovedMessage>| {
        let message = |(id, left, got)| Moved {
            message: MessageId(id),
            left: ids(left),
            got: ids(got),
        };
        messages.into_iter().map(message).collect()
    };
    Back::Change(match step {
        Undo::WholeFolder { account, change } => {
            return Back::WholeFolder(FolderChangeId {
                account: AccountId(account),
                id: change,
            });
        }
        Undo::Flags { messages } => return Back::Marks(messages),
        Undo::Archive { thread } => Change::Archive(ThreadId(thread)),
        Undo::Unarchive { thread } => Change::Unarchive(ThreadId(thread)),
        Undo::Archived { messages } => Change::Back {
            to: None,
            messages: moved(messages),
        },
        Undo::Folders {
            thread,
            add,
            remove,
        } => Change::Folders {
            thread: ThreadId(thread),
            add: ids(add),
            remove: ids(remove),
        },
        Undo::Moved { to, messages } => Change::Back {
            to: Some(FolderId(to)),
            messages: moved(messages),
        },
        Undo::Restore { messages } => {
            let message = |(id, folders)| (MessageId(id), ids(folders));
            Change::Restore {
                messages: messages.into_iter().map(message).collect(),
            }
        }
    })
}

/// Runs undo steps, newest first; stops at the first error.
pub async fn undo(engine: &Engine, steps: Vec<Undo>) -> Result<()> {
    for step in steps.into_iter().rev() {
        undo_each(engine, vec![step]).await?;
    }
    Ok(())
}

/// [`undo`] for the steps of one action on many Threads, together: a step that fails does not stop
/// the others. The first error comes back at the end.
pub async fn undo_each(engine: &Engine, steps: Vec<Undo>) -> Result<()> {
    let mut result = Ok(());
    let mut changes = Vec::new();
    let mut whole_folders = Vec::new();
    for step in steps {
        match change_back(step) {
            Back::Change(change) => changes.push(change),
            Back::Marks(messages) => result = result.and(undo_marks(engine, messages).await),
            Back::WholeFolder(change) => whole_folders.push(change),
        }
    }
    let undo = |change| {
        let engine = engine.clone();
        async move { engine.undo_folder_change(change).await }
    };
    for done in together(whole_folders.into_iter().map(undo)).await {
        result = result.and(done.map(drop));
    }
    for done in engine.change(changes).await? {
        result = result.and(done.map(drop));
    }
    result
}

/// Each Message's Folders.
async fn folders_of(engine: &Engine, thread: ThreadId) -> Result<Vec<Vec<FolderId>>> {
    engine
        .read(move |store| {
            Ok(store
                .thread(thread)?
                .into_iter()
                .map(|(m, _)| m.folders)
                .collect())
        })
        .await
}

#[cfg(test)]
mod tests {
    use hyperbox_conformance::engine::*;
    use hyperbox_conformance::mail::*;
    use hyperbox_core::contract::model::{Account, Flags, MailSemantics};

    use super::*;

    /// One Thread with a Message in each of `mail`.
    async fn thread(account: Account, mail: &[&[&str]]) -> (Setup, ThreadId) {
        let fake = Fake::new(imap_folders());
        let messages = (1..).zip(mail);
        let messages = messages.map(|(n, folders)| new(n, folders, Flags::default(), Some("t")));
        fake.page(messages.collect(), "c1", false);
        let t = setup(account, fake).await;
        t.start();
        run_for(1).await;
        let (thread, _) = t.find_remote("m1").await;
        (t, thread)
    }

    async fn sorted_folders(engine: &Engine, thread: ThreadId) -> Vec<Vec<FolderId>> {
        let mut messages = folders_of(engine, thread).await.unwrap();
        messages.iter_mut().for_each(|folders| folders.sort());
        messages
    }

    /// The steps are saved as text between a change and its undo.
    fn saved(steps: Vec<Undo>) -> Vec<Undo> {
        serde_json::from_str(&serde_json::to_string(&steps).unwrap()).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_saved_move_gives_each_message_its_own_folders_back() {
        for account in [imap_account(), gmail_account()] {
            let mail: [&[&str]; 3] = [&["INBOX"], &["Archive"], &["Sent"]];
            let (t, thread) = thread(account, &mail).await;
            let travel = t.folder_id("Travel").await;
            let before = sorted_folders(&t.engine, thread).await;

            let steps = move_thread(&t.engine, thread, travel, None).await.unwrap();
            assert_ne!(sorted_folders(&t.engine, thread).await, before);
            undo(&t.engine, saved(steps)).await.unwrap();
            assert_eq!(sorted_folders(&t.engine, thread).await, before);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_move_that_changes_nothing_has_no_step() {
        let (t, thread) = thread(imap_account(), &[&["Travel"]]).await;
        let travel = t.folder_id("Travel").await;
        let steps = move_thread(&t.engine, thread, travel, None).await.unwrap();
        assert_eq!(steps, []);
    }

    #[tokio::test(start_paused = true)]
    async fn a_thread_that_cannot_move_does_not_stop_the_next_ones() {
        let fake = Fake::new(imap_folders());
        let mail = [(1, "INBOX"), (2, "INBOX"), (3, "Travel")];
        let mail = mail.map(|(n, folder)| new(n, &[folder], Flags::default(), None));
        fake.page(mail.to_vec(), "c1", false);
        let t = setup(imap_account(), fake).await;
        t.start();
        run_for(1).await;
        let (first, _) = t.find_remote("m1").await;
        let (second, _) = t.find_remote("m2").await;
        let (there, _) = t.find_remote("m3").await;
        let travel = t.folder_id("Travel").await;
        let moves = vec![
            (ThreadId(99), travel, None),
            (first, FolderId(99), None),
            (second, travel, None),
            (there, travel, None),
        ];
        let moved = move_threads(&t.engine, moves).await;
        assert_eq!(moved.threads, [second]);
        assert_eq!(moved.undo.len(), 1);
        let error = moved.error;
        assert!(matches!(error, Some(Error::NotFound(_))), "{error:?}");
    }

    fn filing(t: &Setup, folder: FolderId, added: bool) -> Filing {
        Filing {
            account: t.account,
            folder,
            name: "A folder".into(),
            added,
        }
    }

    /// One email is in Travel already, and one is a sent answer.
    #[tokio::test(start_paused = true)]
    async fn the_undo_of_a_filing_gives_each_message_its_own_folders_back() {
        for added in [true, false] {
            let mail: [&[&str]; 3] = [&["INBOX"], &["INBOX", "Travel"], &["Sent"]];
            let (t, thread) = thread(gmail_account(), &mail).await;
            let travel = t.folder_id("Travel").await;
            let before = sorted_folders(&t.engine, thread).await;

            let filing = filing(&t, travel, added);
            let done = file_threads(&t.engine, vec![thread], filing.clone()).await;
            assert_eq!(done.threads, [thread]);
            assert_eq!(done.filing, Some(filing));
            let after = sorted_folders(&t.engine, thread).await;
            let inside = |m: &Vec<FolderId>| m.contains(&travel) == added;
            assert!(after.iter().all(inside), "{after:?}");
            undo(&t.engine, saved(done.undo)).await.unwrap();
            assert_eq!(sorted_folders(&t.engine, thread).await, before);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn out_of_the_inbox_is_an_archive() {
        let jmap = || Account {
            semantics: MailSemantics {
                many_folders: true,
                ..MailSemantics::folders()
            },
            ..imap_account()
        };
        for account in [gmail_account(), jmap()] {
            let mail: [&[&str]; 3] = [&["INBOX"], &["INBOX", "Travel"], &["Sent"]];
            let (t, thread) = thread(account, &mail).await;
            let inbox = t.folder_id("INBOX").await;
            let before = sorted_folders(&t.engine, thread).await;

            let archived = archive_threads(&t.engine, vec![thread]).await;
            let expected = sorted_folders(&t.engine, thread).await;
            undo(&t.engine, archived.undo.clone()).await.unwrap();

            let filing = filing(&t, inbox, false);
            let done = file_threads(&t.engine, vec![thread], filing).await;
            assert_eq!(done.undo, archived.undo);
            assert_eq!(sorted_folders(&t.engine, thread).await, expected);
            undo(&t.engine, done.undo).await.unwrap();
            assert_eq!(sorted_folders(&t.engine, thread).await, before);
        }
    }

    /// An archive of an older version saved the Thread alone.
    #[tokio::test(start_paused = true)]
    async fn an_archive_that_an_older_version_saved_comes_back() {
        let (t, thread) = thread(imap_account(), &[&["Archive"]]).await;
        let step = format!(r#"[{{"op":"unarchive","thread":{}}}]"#, thread.0);
        undo(&t.engine, serde_json::from_str(&step).unwrap())
            .await
            .unwrap();
        let inbox = t.folder_id("INBOX").await;
        assert_eq!(sorted_folders(&t.engine, thread).await, [[inbox]]);
    }

    /// A move of an older version saved the Folders of the whole Thread.
    #[tokio::test(start_paused = true)]
    async fn a_step_that_an_older_version_saved_still_runs() {
        let (t, thread) = thread(gmail_account(), &[&["Travel"]]).await;
        let (inbox, travel) = (t.folder_id("INBOX").await, t.folder_id("Travel").await);
        let (id, add, remove) = (thread.0, inbox.0, travel.0);
        let step =
            format!(r#"[{{"op":"folders","thread":{id},"add":[{add}],"remove":[{remove}]}}]"#);
        let steps = serde_json::from_str(&step).unwrap();
        undo(&t.engine, steps).await.unwrap();
        assert_eq!(sorted_folders(&t.engine, thread).await, [[inbox]]);
    }

    /// The read mark and the star of each Message of the Thread, oldest first.
    async fn marks(engine: &Engine, thread: ThreadId) -> Vec<(bool, bool)> {
        let messages = engine
            .read(move |store| store.thread(thread))
            .await
            .unwrap();
        let marks = messages
            .iter()
            .map(|(m, _)| (m.flags.seen, m.flags.starred));
        marks.collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_mark_changes_only_the_messages_that_need_it_and_its_undo_too() {
        const NEW: (bool, bool) = (false, false);
        const READ: (bool, bool) = (true, false);
        const STARRED: (bool, bool) = (true, true);
        let (t, thread) = thread(imap_account(), &[&["INBOX"], &["INBOX"], &["Sent"]]).await;
        let mut steps = Vec::new();
        for (mark, after) in [
            (ThreadMark::Read, [READ, READ, READ]),
            (ThreadMark::Star, [READ, READ, STARRED]),
            (ThreadMark::Unread, [READ, READ, (false, true)]),
            (ThreadMark::Unstar, [READ, READ, NEW]),
        ] {
            let before = marks(&t.engine, thread).await;
            let marked = mark_threads(&t.engine, vec![thread], mark).await.unwrap();
            assert_eq!(marks(&t.engine, thread).await, after, "{mark:?}");
            assert_eq!(marked.changed, 1, "threads, not messages");
            steps.push((marked.undo, before));
        }
        for (steps, before) in steps.into_iter().rev() {
            undo(&t.engine, saved(steps)).await.unwrap();
            assert_eq!(marks(&t.engine, thread).await, before);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_undo_gives_many_threads_their_mark_back_and_keeps_a_newer_star() {
        let fake = Fake::new(imap_folders());
        fake.page((1..=4).map(inbox).collect(), "c1", false);
        let t = setup(imap_account(), fake).await;
        t.start();
        run_for(1).await;
        let mut threads = Vec::new();
        for n in 1..=4 {
            threads.push(t.find(n).await.0);
        }
        mark_thread(&t.engine, threads[3], ThreadMark::Read)
            .await
            .unwrap();

        // The last one is read already, and one is gone.
        let mut ids = threads.clone();
        ids.push(ThreadId(99));
        let marked = mark_threads(&t.engine, ids.clone(), ThreadMark::Read)
            .await
            .unwrap();
        assert_eq!(marked.changed, 3);
        assert_eq!(marked.error, None);
        assert_eq!(marked.undo.len(), 1, "one step for all of them");
        for &thread in &threads {
            assert_eq!(marks(&t.engine, thread).await, [(true, false)]);
        }
        let again = mark_threads(&t.engine, ids, ThreadMark::Read)
            .await
            .unwrap();
        assert_eq!((again.changed, again.undo), (0, vec![]));

        mark_thread(&t.engine, threads[0], ThreadMark::Star)
            .await
            .unwrap();
        undo(&t.engine, saved(marked.undo)).await.unwrap();
        assert_eq!(marks(&t.engine, threads[0]).await, [(false, true)]);
        assert_eq!(marks(&t.engine, threads[1]).await, [(false, false)]);
        assert_eq!(marks(&t.engine, threads[3]).await, [(true, false)]);

        let gone = mark_threads(&t.engine, vec![ThreadId(99)], ThreadMark::Star).await;
        assert!(matches!(gone, Err(Error::NotFound(_))));
    }

    /// An older version saved the read mark and the star of a Message, also the one that the
    /// action did not change.
    #[tokio::test(start_paused = true)]
    async fn marks_that_an_older_version_saved_come_back() {
        let (t, thread) = thread(imap_account(), &[&["INBOX"]]).await;
        let message = t.message_id(1).await.0;
        let step = format!(r#"[{{"op":"flags","messages":[[{message},true,true]]}}]"#);
        undo(&t.engine, serde_json::from_str(&step).unwrap())
            .await
            .unwrap();
        assert_eq!(marks(&t.engine, thread).await, [(true, true)]);
    }
}
