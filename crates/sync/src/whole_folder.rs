//! One change of every email of a folder, also of the ones that are not on this computer.
//!
//! The server gives the list (`MailSource::folder_ids`), and the list and the change go into the
//! journal of the queue file in one transaction (`edits.rs`). From then on the list is fixed: one
//! job for each Message, as for any other change, so a restart goes on with it, and a page that
//! brings one of the Messages puts its job on top (`syncing::save`).
//!
//! A Message that the store has follows the same rules as a change of its Thread, with its state
//! in the store. For one that the store does not have ("absent"), its state is what the server's
//! lists say ([`Facts`]) with the changes that wait on top.
//!
//! What the Undo needs is in `folder_changes` and `folder_change_items`: for each Message, what it
//! left and got. The caller says when nobody can undo any more ([`Queue::forget_folder_change`]),
//! and a restart says it too. The jobs do not need these rows. The row of `folder_changes` also says
//! how far the change is, until it ended (`progress.rs`).
//!
//! The Undo reads the list of the place where the change put the Messages again, for the absent
//! ones whose job ended: one that is not there any more was changed by another device, and stays
//! as it is. That is one more list for each Undo and no request for each Message. An answer of the
//! server at the end of each job cannot say it: it is older than the change of the other device.

pub(crate) mod removing;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use hyperbox_core::contract::model::{
    AccountId, Address, FlagChanges, Flags, Folder, FolderId, FolderRole, MailBackend, MessageId,
    MessageMeta, ThreadId, Timestamp,
};
use hyperbox_core::contract::source::{Action, Change, SyncCursor};
use hyperbox_core::contract::store::Store;
use hyperbox_core::contract::{Error, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;

use crate::account::Worker;
use crate::db::State;
use crate::delta::{self, Places};
use crate::edits::Intent;
use crate::folder_list::{Chosen, Scope};
use crate::local::{self, Mailbox, Step};
use crate::progress;
use crate::queue::{Db, Queue, json, parse};

/// `undo`: an [`Undo`] (version 23 makes `folder_changes` again, [`progress::SCHEMA`]). `back`: a [`Back`]; NULL is the one of the change (`undo`), which nearly
/// every Message has. `message`: the store had it, so its row says its `remote_id` now.
pub const SCHEMA: &str = "
CREATE TABLE folder_changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account INTEGER NOT NULL, undo TEXT NOT NULL
);
CREATE TABLE folder_change_items (
    account INTEGER NOT NULL, remote_id TEXT NOT NULL, change INTEGER NOT NULL,
    message INTEGER, back TEXT,
    PRIMARY KEY (account, remote_id, change)
) WITHOUT ROWID;
";

/// Ids that one use of the store or the queue looks at: every Account waits for it.
const IDS: usize = 1000;
/// Threads that one use of the store loads, with their text.
pub(crate) const THREADS: usize = 200;
/// Messages in one page of [`Worker::each_page`].
const PAGE: usize = 200;

/// What [`crate::Engine::change_folder`] does with every Message of the Folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FolderChange {
    Read,
    Unread,
    Star,
    Unstar,
    /// Out of the Folder, to this one.
    Move(FolderId),
    /// The ones that are in the Inbox leave it.
    Archive,
    Trash,
    /// Each email to Trash, drafts too, and only its copy in this Folder: the Folder itself goes
    /// then (`folder_moves/groups.rs`).
    Empty,
    /// For good, with no Undo. Only from the trash, a Folder inside it, and Spam.
    DeleteForever,
}

/// Names a change for its Undo ([`crate::Engine::undo_folder_change`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FolderChangeId {
    pub account: AccountId,
    /// No other change of any account has this number, also after a restart.
    pub id: i64,
}

/// What [`crate::Engine::change_folder`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderChanged {
    /// The Messages that change.
    pub emails: usize,
    /// Those of them that are not on this computer.
    pub not_here: usize,
    /// `None`: nothing to undo.
    pub undo: Option<FolderChangeId>,
}

/// How the Undo of a change finds and changes the Messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Undo {
    /// The Folder whose Messages changed.
    from: FolderId,
    to: Goes,
    /// Of the Messages without an own one.
    back: Option<Back>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Goes {
    Flags(FlagChanges),
    /// The change put the Messages into this Folder. `None`: it only took them out of the Inbox.
    Folders(Option<FolderId>),
}

/// What the Undo of a change of Folders gives back to a Message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Back {
    Moved {
        left: Vec<FolderId>,
        got: Vec<FolderId>,
    },
    /// It was in these Folders before the trash.
    Folders(Vec<FolderId>),
}

struct Item {
    remote_id: String,
    message: Option<MessageId>,
    back: Option<Back>,
}

/// The change of one Message.
struct Planned {
    /// `None`: the store does not have it.
    message: Option<MessageId>,
    step: Step,
    back: Option<Back>,
    /// Of one that the store does not have: the Folders where the server has it now, as far as
    /// Hyperbox knows. Empty: the queue knows them.
    on_server: Vec<FolderId>,
}

enum Act {
    Flags(FlagChanges),
    Move {
        to: Folder,
        /// It leaves every Folder, not only this one: Fastmail shows a deleted Message in each
        /// Folder that it keeps.
        alone: bool,
        /// No Message leaves this Folder: the server fills it (Gmail's Sent and All Mail), or
        /// `to` is a label and the Message only gets that one.
        stays: bool,
    },
    Archive {
        inbox: Option<Folder>,
        to: Option<Folder>,
    },
    Trash,
    /// Out of this Folder, into the trash.
    Empty(Folder),
    Delete,
}

pub(crate) struct Rules {
    pub(crate) mailbox: Mailbox,
    pub(crate) from: Folder,
    unread_only: bool,
    act: Act,
}

impl Rules {
    pub(crate) fn new(
        mailbox: Mailbox,
        from: FolderId,
        unread_only: bool,
        change: FolderChange,
    ) -> Result<Self> {
        let from = mailbox.folder(from)?.clone();
        let semantics = &mailbox.account.semantics;
        let seen = |seen| FlagChanges {
            seen: Some(seen),
            ..FlagChanges::default()
        };
        let starred = |starred| FlagChanges {
            starred: Some(starred),
            ..FlagChanges::default()
        };
        let invalid = |text: &str| Err(Error::Invalid(text.into()));
        let act = match change {
            FolderChange::Read => Act::Flags(seen(true)),
            FolderChange::Unread => Act::Flags(seen(false)),
            FolderChange::Star => Act::Flags(starred(true)),
            FolderChange::Unstar => Act::Flags(starred(false)),
            FolderChange::Move(to) => {
                let to = mailbox.folder(to)?.clone();
                let stays = local::server_fills(&from, semantics.no_folder);
                if to.id == from.id {
                    return invalid("The mail is in this folder already. Choose another folder.");
                }
                if from.role == Some(FolderRole::Drafts) {
                    return invalid(
                        "Hyperbox cannot move a draft. It stays in Drafts until you send it.",
                    );
                }
                if stays && !semantics.no_folder {
                    return invalid("The server fills this folder. Move mail from another folder.");
                }
                let stays = stays || mailbox.labels().has(&to);
                Act::Move {
                    alone: mailbox.keeps_folders() && local::holds_deleted(&to),
                    to,
                    stays,
                }
            }
            FolderChange::Archive => Act::Archive {
                to: mailbox.archive()?.cloned(),
                inbox: mailbox.role(FolderRole::Inbox).cloned(),
            },
            FolderChange::Trash if from.role == Some(FolderRole::Trash) => {
                return invalid("The mail is in Trash already.");
            }
            FolderChange::Trash => Act::Trash,
            FolderChange::Empty => match mailbox.role(FolderRole::Trash) {
                Some(trash) if trash.id != from.id => Act::Empty(trash.clone()),
                _ => return invalid("This account has no Trash."),
            },
            FolderChange::DeleteForever if !mailbox.places().is_bin(&from) => {
                return invalid("Hyperbox deletes mail for good only from Trash and Spam.");
            }
            FolderChange::DeleteForever => Act::Delete,
        };
        Ok(Self {
            mailbox,
            from,
            unread_only,
            act,
        })
    }

    fn marks(&self, wanted: impl Fn(&FlagChanges) -> Option<bool>) -> Option<bool> {
        match &self.act {
            Act::Flags(changes) => wanted(changes),
            _ => None,
        }
    }

    /// The change of this Message, `None` when it has none: it is as the change makes it, or the
    /// person took it out of the Folder.
    fn change(&self, m: &MessageMeta, absent: bool) -> Option<Planned> {
        if !self.takes(m) {
            return None;
        }
        let moved = |step: Step| {
            let back = step.moved.as_ref().map(|moved| Back::Moved {
                left: moved.left.clone(),
                got: moved.got.clone(),
            });
            (step, back)
        };
        let folders = &self.mailbox.folders;
        let new = |f: &&Folder| !m.folders.contains(&f.id);
        let (step, back) = match &self.act {
            Act::Flags(changes) => (Step::flags(m, *changes)?, None),
            Act::Move { to, alone, stays } => {
                let labels = self.mailbox.labels();
                let own = local::own_folders(m, folders, labels);
                // A draft never moves.
                local::place(m, &own)?;
                // The mail of a label leaves the Folder that it is in, and keeps the label.
                let whole = *alone || (labels.has(&self.from) && !stays);
                let left = own
                    .into_iter()
                    .filter(|f| f.id != to.id && (whole || (f.id == self.from.id && !stays)));
                let left: Vec<&Folder> = left.collect();
                let got: Vec<&Folder> = [to].into_iter().filter(new).collect();
                if left.is_empty() && got.is_empty() {
                    return None;
                }
                moved(local::step(m, &got, &left))
            }
            Act::Archive { inbox, to } => {
                let inbox = inbox.as_ref().filter(|f| !new(f))?;
                let got = to.iter().filter(|f| is_all(f) || new(f));
                moved(local::step(m, &got.collect::<Vec<_>>(), &[inbox]))
            }
            Act::Trash => {
                let trash = self.mailbox.role(FolderRole::Trash);
                match trash {
                    // Its copies in other Folders are not known, so an Undo could not give them
                    // back: only the copy of this Folder goes.
                    Some(trash) if absent && self.mailbox.has_copies() => {
                        moved(local::step(m, &[trash], &[&self.from]))
                    }
                    _ => {
                        let step = local::trash_step(m, trash.map(|f| f.id));
                        let back = step
                            .moved
                            .is_some()
                            .then(|| Back::Folders(m.folders.clone()));
                        (step, back)
                    }
                }
            }
            Act::Empty(trash) => moved(local::step(m, &[trash], &[&self.from])),
            Act::Delete => return None,
        };
        Some(Planned {
            message: (!absent).then_some(m.id),
            step,
            back,
            on_server: Vec::new(),
        })
    }

    /// The Message is in the Folder, as the person sees it now.
    pub(crate) fn takes(&self, m: &MessageMeta) -> bool {
        self.lists(&m.folders) && !(self.unread_only && m.flags.seen)
    }

    /// Whether the Folder shows a Message that is in these Folders: a label of Gmail leaves out
    /// what is in the trash and Spam.
    fn lists(&self, folders: &[FolderId]) -> bool {
        let hides = self.mailbox.account.semantics.no_folder && !local::holds_deleted(&self.from);
        let bins = || (self.mailbox.folders.iter()).filter(|f| local::holds_deleted(f));
        folders.contains(&self.from.id) && !(hides && bins().any(|bin| folders.contains(&bin.id)))
    }

    /// How to undo it; `None` for a permanent delete.
    fn undo(&self) -> Option<Goes> {
        Some(match &self.act {
            Act::Flags(changes) => Goes::Flags(FlagChanges {
                seen: changes.seen.map(|on| !on),
                starred: changes.starred.map(|on| !on),
                answered: None,
            }),
            Act::Move { to, .. } => Goes::Folders(Some(to.id)),
            Act::Archive { to, .. } => {
                Goes::Folders(to.as_ref().filter(|f| !is_all(f)).map(|f| f.id))
            }
            Act::Trash => Goes::Folders(self.mailbox.role(FolderRole::Trash).map(|f| f.id)),
            Act::Empty(trash) => Goes::Folders(Some(trash.id)),
            Act::Delete => return None,
        })
    }
}

/// Every Message is in it, so none is only there and none leaves it.
fn is_all(folder: &Folder) -> bool {
    folder.role == Some(FolderRole::All)
}

impl Mailbox {
    /// A Message stays in its other Folders when it gets one more, and must be in one (Fastmail).
    fn keeps_folders(&self) -> bool {
        self.account.semantics.many_folders && !self.account.semantics.no_folder
    }

    /// Each Folder has its own copy of a Message (IMAP).
    fn has_copies(&self) -> bool {
        !self.account.semantics.no_folder
            && matches!(self.account.mail.backend, MailBackend::Imap(_))
    }
}

/// What the server says of the Messages that the store does not have, beside the list of the
/// Folder: enough to know what the change alters, and to give it back.
#[derive(Default)]
pub(crate) struct Facts {
    /// The Messages that are not in the list, but a waiting change puts them there
    /// ([`Worker::waiting`]), with their Folders on the server.
    waiting: HashMap<String, Vec<FolderId>>,
    /// The Messages of other Folders that the change touches.
    folders: Vec<(FolderId, HashSet<String>)>,
    unread: Option<HashSet<String>>,
    starred: Option<HashSet<String>>,
    /// The flags and all Folders of each Message of the Folder.
    states: Option<HashMap<String, (Flags, Vec<FolderId>)>>,
}

impl Facts {
    /// What the server has. `None`: the Message left the Folder during the reads.
    fn state(&self, rules: &Rules, id: &str) -> Option<(Flags, Vec<FolderId>)> {
        if let Some(states) = &self.states {
            return states.get(id).cloned();
        }
        let has = |ids: &Option<HashSet<String>>| ids.as_ref().is_some_and(|ids| ids.contains(id));
        let flags = Flags {
            seen: self.unread.is_some() && !has(&self.unread),
            starred: has(&self.starred),
            ..Flags::default()
        };
        let others = self.folders.iter().filter(|(_, ids)| ids.contains(id));
        let mut folders = match self.waiting.get(id) {
            Some(folders) => folders.clone(),
            None => vec![rules.from.id],
        };
        for (other, _) in others {
            if !folders.contains(other) {
                folders.push(*other);
            }
        }
        Some((flags, folders))
    }
}

/// A Message that the store does not have, as far as the rules of a change look at it.
fn absent(
    account: AccountId,
    remote_id: &str,
    flags: Flags,
    folders: Vec<FolderId>,
) -> MessageMeta {
    MessageMeta {
        id: MessageId(0),
        account,
        remote_id: remote_id.to_owned(),
        message_id: None,
        in_reply_to: None,
        references: Vec::new(),
        provider_thread: None,
        subject: String::new(),
        from: Address {
            name: None,
            email: String::new(),
        },
        reply_to: Vec::new(),
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        date: 0,
        snippet: String::new(),
        flags,
        folders,
        attachments: Vec::new(),
        automated: false,
        list_post: None,
        code: None,
        size: 0,
    }
}

impl Worker {
    /// The lock for a read that the person waits for: a background read of the Account yields. The
    /// store then has the paths of the server.
    pub(crate) async fn foreground_gate(&self) -> Result<OwnedMutexGuard<()>> {
        let guard = self.reads_now().await;
        self.sure_of_paths().await?;
        Ok(guard)
    }

    pub(crate) async fn reads_now(&self) -> OwnedMutexGuard<()> {
        // Join the fair lock queue before asking the background read to yield.
        let acquire = self.signals.reads.clone().lock_owned();
        tokio::pin!(acquire);
        tokio::select! {
            biased;
            guard = &mut acquire => guard,
            () = std::future::ready(()) => {
                self.signals.foreground_waiting.notify_one();
                acquire.await
            }
        }
    }

    /// Why the server gives no answer now, with the text for a missing sign-in.
    pub(crate) fn reachable(&self, sign_in: &str) -> Result<()> {
        match self.state() {
            Some(crate::AccountState::Offline(e) | crate::AccountState::Failed(e)) => Err(e),
            Some(crate::AccountState::SignInNeeded) => Err(Error::Auth(sign_in.into())),
            Some(crate::AccountState::Blocked { reason, help }) => {
                Err(Error::Blocked { reason, help })
            }
            _ => Ok(()),
        }
    }

    /// [`crate::Engine::change_folder`]. Also gives the Threads that the change archived or
    /// deleted.
    pub(crate) async fn change_folder(
        &self,
        folder: FolderId,
        scope: Scope,
        change: FolderChange,
    ) -> Result<(FolderChanged, Vec<ThreadId>)> {
        let account = self.account;
        let unread_only = matches!(scope, Scope::Unread);
        // Until the jobs are in the queue: no page and no job comes between the list and them.
        let _reads = self.foreground_gate().await?;
        let _changes = self.changes_too().await;
        let rules = self
            .db
            .read(move |s| Rules::new(Mailbox::of(s, account)?, folder, unread_only, change))
            .await?;
        // The loop that empties a Folder heard the server a moment ago, and its state can still be
        // the one from before.
        if change != FolderChange::Empty {
            self.reachable("Sign in to refresh this folder.")?;
        }
        let to_read = rules.marks(|c| c.seen);
        if unread_only && to_read == Some(false) {
            return Ok(Default::default());
        }
        let only_unread = unread_only || to_read == Some(true);
        let rules = Arc::new(rules);
        let (stored, others, facts) = self.seen(&rules, only_unread).await?;
        let (chosen, others) = self.chosen(&rules, scope, others).await?;
        if matches!(rules.act, Act::Delete) {
            let (chosen, others) = self.to_delete(rules, chosen, stored, others, facts).await?;
            return Ok((self.delete_all(folder, chosen, others).await?, Vec::new()));
        }

        let rule = Arc::clone(&rules);
        let ends = matches!(rules.act, Act::Archive { .. } | Act::Trash);
        let plan = move |thread, m: &MessageMeta| {
            let planned = (chosen.has(thread, m)).then(|| rule.change(m, false));
            planned.flatten().map(|p| (thread, p))
        };
        let (threads, mut plan): (Vec<ThreadId>, Vec<Planned>) =
            self.each_stored(stored, plan).await?.into_iter().unzip();
        let rule = Arc::clone(&rules);
        plan.extend(
            self.each_absent(others, facts, Arc::clone(&rules), move |m, on_server| {
                let planned = rule.change(m, true)?;
                Some(Planned {
                    on_server,
                    ..planned
                })
            })
            .await?,
        );
        let since = self.clock.now_ms() / 1000;
        let changed = self
            .db
            .call(move |s| save(s, account, &rules, change, since, plan))
            .await?;
        self.publish().await;
        Ok((changed, if ends { threads } else { Vec::new() }))
    }

    /// [`crate::Engine::count_deletable`].
    pub(crate) async fn count_deletable(&self, folder: FolderId, scope: Scope) -> Result<usize> {
        let account = self.account;
        // A delete that ends between the list and the store is in neither, and would count.
        let _reads = self.foreground_gate().await?;
        let _changes = self.changes_too().await;
        let all = FolderChange::DeleteForever;
        let rules = self
            .db
            .read(move |s| Rules::new(Mailbox::of(s, account)?, folder, false, all))
            .await?;
        self.reachable("Sign in to refresh this folder.")?;
        let rules = Arc::new(rules);
        let (stored, others, facts) = self.seen(&rules, false).await?;
        let (chosen, others) = self.chosen(&rules, scope, others).await?;
        let (chosen, others) = self.to_delete(rules, chosen, stored, others, facts).await?;
        Ok(chosen.len() + others.len())
    }

    /// [`crate::Engine::undo_folder_change`].
    pub(crate) async fn undo_folder_change(&self, id: FolderChangeId) -> Result<usize> {
        let account = self.account;
        let _reads = self.foreground_gate().await?;
        let _changes = self.changes_too().await;
        let (undo, items) = self.db.call(move |s| s.queue.folder_change(id)).await?;
        let mailbox = Arc::new(self.db.read(move |s| Mailbox::of(s, account)).await?);
        let mut plan = Vec::new();

        let (known, items): (Vec<Item>, Vec<Item>) =
            items.into_iter().partition(|item| item.message.is_some());
        let mut known = known.into_iter().peekable();
        while known.peek().is_some() {
            let part: Vec<Item> = known.by_ref().take(THREADS).collect();
            let (undo, mailbox) = (undo.clone(), Arc::clone(&mailbox));
            let read = move |s: &dyn Store| {
                let mut plan = Vec::new();
                for item in part {
                    let message = item.message.expect("known Messages");
                    match local::message(s, message) {
                        Ok(m) => plan.extend(undo.step(&mailbox, &m, item.back, false)?),
                        Err(Error::NotFound(_)) => {}
                        Err(e) => return Err(e),
                    }
                }
                Ok(plan)
            };
            plan.extend(self.db.read(read).await?);
        }

        let mut backs: HashMap<String, Option<Back>> =
            items.into_iter().map(|i| (i.remote_id, i.back)).collect();
        let (stored, others) = self.sort(backs.keys().cloned().collect()).await?;
        // Brought by a page since the change.
        let came: HashMap<String, Option<Back>> = stored
            .iter()
            .filter_map(|id| backs.remove_entry(id))
            .collect();
        let (rule, on) = (undo.clone(), Arc::clone(&mailbox));
        let step = move |_, m: &MessageMeta| {
            let back = came.get(&m.remote_id).cloned().flatten();
            rule.step(&on, m, back, false).transpose()
        };
        for step in self.each_stored(stored, step).await? {
            plan.push(step?);
        }

        let places = Arc::new(mailbox.places());
        let mut ended = Vec::new();
        for part in others.chunks(IDS) {
            let (part, places) = (part.to_vec(), Arc::clone(&places));
            let waiting = move |s: &mut State| {
                let states = waiting(&s.queue, account, &part, &places)?;
                Ok(part.into_iter().zip(states).collect::<Vec<_>>())
            };
            for (id, state) in self.db.call(waiting).await? {
                match state {
                    Waits::No => ended.push(id),
                    Waits::Deleted => {}
                    Waits::Changes(jobs, folders) => {
                        let back = backs.remove(&id).flatten();
                        let flags = delta::flags_after(undo.flags(), &jobs);
                        let m = absent(account, &id, flags, folders);
                        plan.extend(undo.step(&mailbox, &m, back, true)?);
                    }
                }
            }
        }
        if !ended.is_empty() {
            let stayed = self.stayed(&mailbox, &undo).await?;
            for id in ended.into_iter().filter(|id| stayed.has(id)) {
                let back = backs.remove(&id).flatten();
                let m = absent(account, &id, undo.flags(), undo.places(&back));
                let planned = undo.step(&mailbox, &m, back, true)?;
                plan.extend(planned.map(|planned| Planned {
                    on_server: m.folders,
                    ..planned
                }));
            }
        }

        let write = move |s: &mut State| {
            let again = |m: &MessageMeta, back| undo.step(&mailbox, m, back, false);
            let plan = fitting(s.store.as_ref(), account, plan, again)?;
            let changed = plan.len();
            write(s, account, plan, None)?;
            s.queue.leave_large_change(id)?;
            // A stop before this ends the Undo too: the next start removes it.
            s.queue.forget_folder_change(id)?;
            Ok(changed)
        };
        let changed = self.db.call(write).await?;
        self.publish().await;
        Ok(changed)
    }

    /// Which Messages without a waiting job are still where the change put them.
    async fn stayed(&self, mailbox: &Mailbox, undo: &Undo) -> Result<Stayed> {
        let place = match undo.to {
            Goes::Flags(_) => return Ok(Stayed::All),
            Goes::Folders(place) => place,
        };
        self.reachable("Sign in to refresh this folder.")?;
        if let Some(place) = place {
            let there = self.list(mailbox.folder(place)?, false).await?;
            return Ok(Stayed::In(there.into_iter().collect()));
        }
        let mut deleted = HashSet::new();
        for bin in mailbox.folders.iter().filter(|f| local::holds_deleted(f)) {
            deleted.extend(self.list(bin, false).await?);
        }
        Ok(Stayed::NotIn(deleted))
    }

    async fn list(&self, folder: &Folder, unread_only: bool) -> Result<Vec<String>> {
        self.source.folder_ids(&folder.remote_id, unread_only).await
    }

    /// The emails of the Folder now, on the server and in the waiting jobs: the ids that the store
    /// has, the others, and what is known about those.
    pub(crate) async fn seen(
        &self,
        rules: &Arc<Rules>,
        only_unread: bool,
    ) -> Result<(Vec<String>, Vec<String>, Facts)> {
        let mut ids = self.list(&rules.from, only_unread).await?;
        let mut waiting = self.waiting(rules, only_unread).await?;
        for id in &ids {
            waiting.remove(id);
        }
        let listed = ids.len();
        ids.extend(waiting.keys().cloned());
        let unread = (only_unread && !waiting.is_empty())
            .then(|| ids[..listed].iter().cloned().collect::<HashSet<_>>());
        let (stored, others) = self.sort(ids).await?;
        let facts = match others.is_empty() {
            true => Facts::default(),
            false => {
                let absent: HashSet<&String> = others.iter().collect();
                waiting.retain(|id, _| absent.contains(id));
                self.facts(rules, waiting, unread).await?
            }
        };
        Ok((stored, others, facts))
    }

    /// The emails that [`FolderChange::DeleteForever`] takes, of the ones [`Worker::seen`] gave.
    async fn to_delete(
        &self,
        rules: Arc<Rules>,
        chosen: Chosen,
        stored: Vec<String>,
        others: Vec<String>,
        facts: Facts,
    ) -> Result<(Vec<MessageId>, Vec<(AccountId, String, Intent)>)> {
        let account = self.account;
        let places = Arc::new(rules.mailbox.places());
        let goes = |rules: &Arc<Rules>| {
            let (rule, places) = (Arc::clone(rules), Arc::clone(&places));
            move |m: &MessageMeta| rule.takes(m) && places.deletes_from(&m.folders, &rule.from)
        };
        let goes_out = goes(&rules);
        let chosen =
            move |thread, m: &MessageMeta| (chosen.has(thread, m) && goes_out(m)).then_some(m.id);
        let chosen = self.each_stored(stored, chosen).await?;
        let goes_out = goes(&rules);
        let deletes = move |m: &MessageMeta, on_server| {
            let action = Action::Delete {
                remote_id: m.remote_id.clone(),
            };
            let intent = || Intent::of_server(action, on_server);
            goes_out(m).then(|| (account, m.remote_id.clone(), intent()))
        };
        let others = self.each_absent(others, facts, rules, deletes).await?;
        Ok((chosen, others))
    }

    /// The jobs of a saved change go in the queue.
    async fn publish(&self) {
        if let Err(e) = self.db.publish_edits().await {
            // The journal keeps the rest, and the next call publishes it.
            log::warn!("the jobs of a large change wait: {e}");
        }
        self.tell_progress(true).await;
    }

    /// The ids that the store has, and the others.
    async fn sort(&self, ids: Vec<String>) -> Result<(Vec<String>, Vec<String>)> {
        let account = self.account;
        let (mut stored, mut others) = (Vec::new(), Vec::new());
        for part in ids.chunks(IDS) {
            let part = part.to_vec();
            let read = move |s: &dyn Store| {
                let known: HashSet<String> =
                    s.existing_remote_ids(account, &part)?.into_iter().collect();
                Ok(part.into_iter().partition(|id| known.contains(id)))
            };
            let (known, rest): (Vec<String>, Vec<String>) = self.db.read(read).await?;
            stored.extend(known);
            others.extend(rest);
        }
        Ok((stored, others))
    }

    /// What `f` makes of each of these stored Messages.
    pub(crate) async fn each_stored<T: Send + 'static>(
        &self,
        ids: Vec<String>,
        f: impl Fn(ThreadId, &MessageMeta) -> Option<T> + Send + Sync + 'static,
    ) -> Result<Vec<T>> {
        let account = self.account;
        let mut threads = Vec::new();
        let mut known = HashSet::new();
        for part in ids.chunks(IDS) {
            let part = part.to_vec();
            let read = move |s: &dyn Store| s.threads_for_remote(account, &part);
            let found = self.db.read(read).await?;
            threads.extend(found.into_iter().filter(|thread| known.insert(*thread)));
        }
        let ids: Arc<HashSet<String>> = Arc::new(ids.into_iter().collect());
        let f = Arc::new(f);
        let mut made = Vec::new();
        for part in threads.chunks(THREADS) {
            let (part, ids, f) = (part.to_vec(), Arc::clone(&ids), Arc::clone(&f));
            let read = move |s: &dyn Store| {
                let mut made = Vec::new();
                for thread in part {
                    let messages = s.thread(thread)?.into_iter().map(|(m, _)| m);
                    let listed = messages.filter(|m| m.account == account);
                    let listed = listed.filter(|m| ids.contains(&m.remote_id));
                    made.extend(listed.filter_map(|m| f(thread, &m)));
                }
                Ok(made)
            };
            made.extend(self.db.read(read).await?);
        }
        Ok(made)
    }

    /// What `f` makes of each of these Messages of the list, which the store does not have, as the
    /// person sees it now, and of the Folders where the server has it. One that the person deleted
    /// for good is left out.
    pub(crate) async fn each_absent<T: Send + 'static>(
        &self,
        ids: Vec<String>,
        facts: Facts,
        rules: Arc<Rules>,
        f: impl Fn(&MessageMeta, Vec<FolderId>) -> Option<T> + Send + Sync + 'static,
    ) -> Result<Vec<T>> {
        let account = self.account;
        let places = rules.mailbox.places();
        let shared = Arc::new((facts, rules, places, f));
        let mut made = Vec::new();
        for part in ids.chunks(IDS) {
            let (part, shared) = (part.to_vec(), Arc::clone(&shared));
            let read = move |s: &mut State| {
                let (facts, rules, places, f) = &*shared;
                let remotes: Vec<&str> = part.iter().map(String::as_str).collect();
                let pending = s.queue.pending_actions(account, &remotes)?;
                let made = part.iter().filter_map(|id| {
                    let (mut flags, on_server) = facts.state(rules, id)?;
                    let mut folders = on_server.clone();
                    if let Some(jobs) = pending.get(id) {
                        if deletes(jobs) {
                            return None;
                        }
                        flags = delta::flags_after(flags, jobs);
                        folders = delta::folders_after(folders, jobs, places);
                    }
                    f(&absent(account, id, flags, folders), on_server)
                });
                Ok(made.collect::<Vec<T>>())
            };
            made.extend(self.db.call(read).await?);
        }
        Ok(made)
    }

    /// The Messages that a waiting change puts into the Folder, or makes unread there: the list
    /// of the server does not have them yet. With their Folders on the server.
    async fn waiting(
        &self,
        rules: &Arc<Rules>,
        only_unread: bool,
    ) -> Result<HashMap<String, Vec<FolderId>>> {
        let account = self.account;
        let places = Arc::new(rules.mailbox.places());
        let semantics = &rules.mailbox.account.semantics;
        let many = semantics.many_folders || semantics.no_folder;
        let mut found = HashMap::new();
        // Unread by a change in another Folder. This one can have them too.
        let mut unsure = Vec::new();
        let mut last = None;
        loop {
            let (rules, places, after) = (Arc::clone(rules), Arc::clone(&places), last);
            let read = move |s: &mut State| {
                let bases = s
                    .queue
                    .bases_after(account, after.as_deref().unwrap_or(""), IDS)?;
                let next = (bases.len() == IDS)
                    .then(|| bases.last().map(|(id, ..)| id.clone()))
                    .flatten();
                let ids: Vec<&str> = bases.iter().map(|(id, ..)| id.as_str()).collect();
                let pending = s.queue.pending_actions(account, &ids)?;
                let (mut there, mut unsure) = (Vec::new(), Vec::new());
                for (id, folders, whole) in bases {
                    let Some(jobs) = pending.get(&id).filter(|jobs| !deletes(jobs)) else {
                        continue;
                    };
                    let seen = Flags {
                        seen: true,
                        ..Flags::default()
                    };
                    let unread = only_unread && !delta::flags_after(seen, jobs).seen;
                    if rules.lists(&delta::folders_after(folders.clone(), jobs, &places)) {
                        if unread || !rules.lists(&folders) {
                            there.push((id, folders));
                        }
                    } else if unread && many && !whole {
                        unsure.push((id, folders));
                    }
                }
                Ok((there, unsure, next))
            };
            let (there, others, next) = self.db.call(read).await?;
            found.extend(there);
            unsure.extend(others);
            last = next;
            if last.is_none() {
                break;
            }
        }
        if !unsure.is_empty() {
            let all: HashSet<String> = self.list(&rules.from, false).await?.into_iter().collect();
            for (id, mut folders) in unsure.into_iter().filter(|(id, _)| all.contains(id)) {
                folders.push(rules.from.id);
                found.insert(id, folders);
            }
        }
        Ok(found)
    }

    /// Asks the server for what the list of the Folder does not say. Only the requests that this
    /// change needs: whole lists, never one request for each Message. `unread`: the list, when it
    /// has only the unread ones and some of `waiting` are not in it.
    async fn facts(
        &self,
        rules: &Rules,
        waiting: HashMap<String, Vec<FolderId>>,
        unread: Option<HashSet<String>>,
    ) -> Result<Facts> {
        let mut facts = Facts {
            unread,
            ..Facts::default()
        };
        // Where the server has the waiting ones now.
        let mut sources: Vec<&Folder> = Vec::new();
        for folders in waiting.values() {
            let on = || (rules.mailbox.folders.iter()).filter(|f| folders.contains(&f.id));
            let source = on().find(|f| local::holds_deleted(f)).or(on().next());
            let new = |f: &&Folder| f.id != rules.from.id && !sources.iter().any(|s| s.id == f.id);
            sources.extend(source.filter(new));
        }
        facts.waiting = waiting;
        let semantics = &rules.mailbox.account.semantics;
        let inbox = rules.mailbox.role(FolderRole::Inbox);
        // Gmail's list of a label leaves out what is in the trash and Spam.
        let mut read = [&rules.from].into_iter().chain(sources.iter().copied());
        let hidden = semantics.no_folder && read.any(local::holds_deleted);
        let mut others: Vec<&Folder> = Vec::new();
        match &rules.act {
            Act::Move { .. } | Act::Archive { .. } | Act::Trash if hidden => {
                facts.states = Some(self.states(rules, &sources).await?);
            }
            Act::Flags(changes) => {
                if changes.seen == Some(false) {
                    let unread = self.list(&rules.from, true).await?;
                    facts.unread = Some(unread.into_iter().collect());
                }
                if changes.starred.is_some() {
                    let starred = rules.mailbox.role(FolderRole::Starred);
                    match starred.filter(|_| semantics.no_folder && !hidden) {
                        Some(starred) => {
                            let ids = self.list(starred, false).await?;
                            facts.starred = Some(ids.into_iter().collect());
                        }
                        None => facts.states = Some(self.states(rules, &sources).await?),
                    }
                }
            }
            // It leaves every Folder.
            Act::Move { alone: true, .. } => others.extend(&rules.mailbox.folders),
            Act::Trash if rules.mailbox.keeps_folders() => {
                others.extend(&rules.mailbox.folders);
            }
            // Gmail takes the Message out of the Inbox and keeps the other labels.
            Act::Trash if semantics.no_folder => others.extend(inbox),
            Act::Move { to, .. } if semantics.many_folders => others.push(to),
            Act::Archive { to, .. } if semantics.many_folders => {
                others.extend(inbox);
                others.extend(to.as_ref().filter(|f| !is_all(f)));
            }
            // An email of a Folder inside Trash stays when it is in Trash or in another one there.
            Act::Delete if semantics.many_folders && !local::holds_deleted(&rules.from) => {
                let places = rules.mailbox.places();
                others.extend(rules.mailbox.folders.iter().filter(|f| places.is_bin(f)));
            }
            Act::Move { .. } | Act::Archive { .. } | Act::Trash | Act::Empty(_) | Act::Delete => {}
        }
        if let Some(unread) = &mut facts.unread {
            for source in &sources {
                unread.extend(self.list(source, true).await?);
            }
        }
        let others = others
            .into_iter()
            .filter(|f| f.holds_mail && f.id != rules.from.id);
        for folder in others {
            let ids = self.list(folder, false).await?;
            facts.folders.push((folder.id, ids.into_iter().collect()));
        }
        Ok(facts)
    }

    /// The flags and all Folders of each Message of the Folder and of `sources`, from their pages.
    async fn states(
        &self,
        rules: &Rules,
        sources: &[&Folder],
    ) -> Result<HashMap<String, (Flags, Vec<FolderId>)>> {
        let places = rules.mailbox.places();
        let mut states = HashMap::new();
        let state = |change| {
            let (id, flags, names) = match change {
                Change::New(m) => (m.remote_id, m.flags, m.folders),
                Change::Summary(m) => (m.remote_id, m.flags, m.folders),
                _ => return,
            };
            let on = names
                .iter()
                .filter_map(|name| places.ids.get(name).copied());
            states.insert(id, (flags, on.collect()));
        };
        let folders: Vec<&Folder> = [&rules.from]
            .into_iter()
            .chain(sources.iter().copied())
            .collect();
        self.each_page(&folders, state).await?;
        Ok(states)
    }

    /// Gives `f` every Message of these Folders, from the pages of the server.
    pub(crate) async fn each_page(
        &self,
        folders: &[&Folder],
        mut f: impl FnMut(Change),
    ) -> Result<()> {
        let account = self.account;
        let mut identity: Option<SyncCursor> = self.db.read(move |s| s.cursor(account)).await?;
        for folder in folders {
            let mut from = None;
            loop {
                let id = &folder.remote_id;
                let (page, new) = self
                    .source
                    .folder_page_with_state(id, from.as_ref(), PAGE, identity.as_ref())
                    .await?;
                identity = new.or(identity);
                page.changes.into_iter().for_each(&mut f);
                if !page.more {
                    break;
                }
                from = Some(page.cursor);
            }
        }
        Ok(())
    }

    async fn delete_all(
        &self,
        folder: FolderId,
        stored: Vec<MessageId>,
        others: Vec<(AccountId, String, Intent)>,
    ) -> Result<FolderChanged> {
        let not_here = others.len();
        let (account, since) = (self.account, self.clock.now_ms() / 1000);
        let deleted = self
            .db
            .call(move |s| {
                let State { store, queue } = s;
                let change = FolderChange::DeleteForever;
                let id = progress::start(&queue.conn, account, folder, change, since, None)?;
                let others: Vec<_> = (others.into_iter())
                    .map(|(account, remote, intent)| (account, remote, intent.of_change(id.id)))
                    .collect();
                let deleted = queue.delete_forever(store.as_mut(), &stored, &others, Some(id.id));
                if deleted.is_err() {
                    progress::drop_change(&queue.conn, id)?;
                }
                deleted
            })
            .await?;
        self.publish().await;
        let changed = FolderChanged {
            emails: deleted.count + not_here,
            not_here,
            undo: None,
        };
        deleted.error.map_or(Ok(changed), Err)
    }
}

enum Stayed {
    All,
    In(HashSet<String>),
    NotIn(HashSet<String>),
}

impl Stayed {
    fn has(&self, id: &str) -> bool {
        match self {
            Self::All => true,
            Self::In(there) => there.contains(id),
            Self::NotIn(gone) => !gone.contains(id),
        }
    }
}

/// The changes that wait for a Message that the store does not have.
enum Waits {
    No,
    /// One of them deletes it for good.
    Deleted,
    /// These, and its known Folders after them.
    Changes(Vec<Action>, Vec<FolderId>),
}

fn deletes(jobs: &[Action]) -> bool {
    jobs.iter().any(|job| matches!(job, Action::Delete { .. }))
}

fn waiting(
    queue: &Queue,
    account: AccountId,
    ids: &[String],
    places: &Places,
) -> Result<Vec<Waits>> {
    let remotes: Vec<&str> = ids.iter().map(String::as_str).collect();
    let mut pending = queue.pending_actions(account, &remotes)?;
    let state = |id: &String| {
        let Some(jobs) = pending.remove(id) else {
            return Ok(Waits::No);
        };
        if deletes(&jobs) {
            return Ok(Waits::Deleted);
        }
        let folders = queue.base_folders(account, id)?.unwrap_or_default();
        let folders = delta::folders_after(folders, &jobs, places);
        Ok(Waits::Changes(jobs, folders))
    };
    ids.iter().map(state).collect()
}

impl Undo {
    /// Flags that the change of an absent Message left, as far as the Undo looks at them.
    fn flags(&self) -> Flags {
        match self.to {
            Goes::Flags(set) => {
                let changed = FlagChanges {
                    seen: set.seen.map(|on| !on),
                    starred: set.starred.map(|on| !on),
                    answered: None,
                };
                delta::with_changes(Flags::default(), changed)
            }
            Goes::Folders(_) => Flags::default(),
        }
    }

    /// The Folders where the change of an absent Message left it, as far as Hyperbox knows.
    fn places(&self, back: &Option<Back>) -> Vec<FolderId> {
        let mut places = match back {
            Some(Back::Moved { left, got }) => {
                let stayed = Some(self.from).filter(|from| !left.contains(from));
                got.iter().copied().chain(stayed).collect()
            }
            Some(Back::Folders(_)) => Vec::new(),
            None => vec![self.from],
        };
        if let Goes::Folders(Some(place)) = self.to
            && !places.contains(&place)
        {
            places.push(place);
        }
        places
    }

    /// Takes the change of this Message back. `None`: something else changed it since.
    fn step(
        &self,
        mailbox: &Mailbox,
        m: &MessageMeta,
        back: Option<Back>,
        absent: bool,
    ) -> Result<Option<Planned>> {
        let step = match (&self.to, &back) {
            (Goes::Flags(set), _) => Step::flags(m, *set),
            // An email that was not here came out of a folder that only the server knew. It stays
            // where it is, because an email never has only labels.
            (Goes::Folders(_), Some(Back::Moved { left, got }))
                if only_labels(mailbox, &[self.from])
                    && only_labels(mailbox, left)
                    && !only_labels(mailbox, got) =>
            {
                None
            }
            (Goes::Folders(to), Some(Back::Moved { left, got })) => {
                local::back_step(mailbox, *to, m, left, got)?
            }
            (Goes::Folders(_), Some(Back::Folders(folders))) => {
                local::restore_step(mailbox, m, folders)?
            }
            (Goes::Folders(_), None) => None,
        };
        Ok(step.map(|step| Planned {
            message: (!absent).then_some(m.id),
            step,
            back,
            on_server: Vec::new(),
        }))
    }
}

/// Whether all of `folders` are labels of an account whose emails have a folder too.
fn only_labels(mailbox: &Mailbox, folders: &[FolderId]) -> bool {
    let labels = mailbox.labels();
    let mut named = mailbox.folders.iter().filter(|f| folders.contains(&f.id));
    named.all(|f| labels.has(f))
}

/// The plan, made again with `again` for each stored Message that changed since it was made.
fn fitting(
    store: &dyn Store,
    account: AccountId,
    plan: Vec<Planned>,
    again: impl Fn(&MessageMeta, Option<Back>) -> Result<Option<Planned>>,
) -> Result<Vec<Planned>> {
    let mut fits = Vec::with_capacity(plan.len());
    for planned in plan {
        let Some(id) = planned.message else {
            fits.push(planned);
            continue;
        };
        if planned.step.fits(store, account)? {
            fits.push(planned);
            continue;
        }
        match local::message(store, id) {
            Ok(m) => fits.extend(again(&m, planned.back)?),
            Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(fits)
}

fn save(
    s: &mut State,
    account: AccountId,
    rules: &Rules,
    change: FolderChange,
    since: Timestamp,
    plan: Vec<Planned>,
) -> Result<FolderChanged> {
    let again = |m: &MessageMeta, _| Ok(rules.change(m, false));
    let plan = fitting(s.store.as_ref(), account, plan, again)?;
    if plan.is_empty() {
        return Ok(FolderChanged::default());
    }
    let to = rules.undo();
    let undoes = to.is_some();
    let id = (s.queue).start_change(account, rules.from.id, change, since, to, &plan)?;
    let changed = FolderChanged {
        emails: plan.len(),
        not_here: plan.iter().filter(|p| p.message.is_none()).count(),
        undo: undoes.then_some(id),
    };
    if let Err(e) = write(s, account, plan, Some(id)) {
        s.queue.forget_folder_change(id)?;
        progress::drop_change(&s.queue.conn, id)?;
        return Err(e);
    }
    Ok(changed)
}

/// `change`: the large change that these are, which the Undo of one is not.
fn write(
    s: &mut State,
    account: AccountId,
    plan: Vec<Planned>,
    change: Option<FolderChangeId>,
) -> Result<()> {
    if plan.is_empty() {
        return Ok(());
    }
    let edits = plan.into_iter().map(|p| {
        let intent = match p.message {
            Some(_) => p.step.intent,
            None => p.step.intent.absent(p.on_server),
        };
        let intent = match change {
            Some(change) => intent.of_change(change.id),
            None => intent,
        };
        (p.step.remote_id, intent)
    });
    let edits = BTreeMap::from([(account, edits.collect())]);
    let (_, refused) = s.queue.write_edits(s.store.as_mut(), edits)?;
    refused.map_or(Ok(()), Err)
}

/// The Message has a new `remote_id`: its Undo follows it.
pub(crate) fn rename(conn: &Connection, account: AccountId, old: &str, new: &str) -> Result<()> {
    conn.prepare_cached(
        "UPDATE OR REPLACE folder_change_items SET remote_id = ?
         WHERE account = ? AND remote_id = ?",
    )
    .db()?
    .execute(params![new, account.0, old])
    .db()
    .map(drop)
}

impl Queue {
    /// The next Messages with waiting changes, by id, and their known Folders on the server.
    /// `true`: these are all of them.
    fn bases_after(
        &self,
        account: AccountId,
        after: &str,
        limit: usize,
    ) -> Result<Vec<(String, Vec<FolderId>, bool)>> {
        let rows: Vec<(String, Option<String>, bool)> = self
            .conn
            .prepare_cached(
                "SELECT remote_id, folders, flags IS NOT NULL FROM action_bases
                 WHERE account = ? AND remote_id > ? ORDER BY remote_id LIMIT ?",
            )
            .db()?
            .query_map(params![account.0, after, limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        let known = |folders: Option<String>| folders.map_or(Ok(Vec::new()), |f| parse(&f));
        rows.into_iter()
            .map(|(id, folders, whole)| Ok((id, known(folders)?, whole)))
            .collect()
    }

    /// Notes the change, with what its Undo needs when it has one.
    fn start_change(
        &mut self,
        account: AccountId,
        from: FolderId,
        change: FolderChange,
        since: Timestamp,
        to: Option<Goes>,
        plan: &[Planned],
    ) -> Result<FolderChangeId> {
        let Some(to) = to else {
            return progress::start(&self.conn, account, from, change, since, None);
        };
        // The Messages that are not here are the most in a large change.
        let back = plan.last().and_then(|p| p.back.clone());
        let undo = Undo { from, to, back };
        let tx = self.conn.transaction().db()?;
        let id = progress::start(&tx, account, from, change, since, Some(json(&undo)?))?;
        {
            let mut insert = tx
                .prepare_cached("INSERT INTO folder_change_items VALUES (?, ?, ?, ?, ?)")
                .db()?;
            // A Message that did not change its Folders (it was in the trash) stays with an Undo.
            let moves = matches!(undo.to, Goes::Folders(_));
            for planned in plan.iter().filter(|p| !moves || p.back.is_some()) {
                let own = planned
                    .back
                    .as_ref()
                    .filter(|b| Some(*b) != undo.back.as_ref());
                insert
                    .execute(params![
                        account.0,
                        planned.step.remote_id,
                        id.id,
                        planned.message.map(|m| m.0),
                        own.map(json).transpose()?
                    ])
                    .db()?;
            }
        }
        tx.commit().db()?;
        Ok(id)
    }

    fn folder_change(&self, id: FolderChangeId) -> Result<(Undo, Vec<Item>)> {
        let undo: Option<String> = self
            .conn
            .query_row(
                "SELECT undo FROM folder_changes WHERE id = ? AND account = ? AND undo IS NOT NULL",
                params![id.id, id.account.0],
                |r| r.get(0),
            )
            .optional()
            .db()?;
        let undo = undo.ok_or_else(|| Error::NotFound("This change is too old to undo.".into()))?;
        let undo: Undo = parse(&undo)?;
        let mut select = self
            .conn
            .prepare_cached(
                "SELECT remote_id, message, back FROM folder_change_items
                 WHERE account = ? AND change = ?",
            )
            .db()?;
        let mut rows = select.query(params![id.account.0, id.id]).db()?;
        let mut items = Vec::new();
        while let Some(r) = rows.next().db()? {
            let own: Option<String> = r.get(2).db()?;
            items.push(Item {
                remote_id: r.get(0).db()?,
                message: r.get::<_, Option<i64>>(1).db()?.map(MessageId),
                back: match own {
                    Some(own) => Some(parse(&own)?),
                    None => undo.back.clone(),
                },
            });
        }
        Ok((undo, items))
    }

    /// Nobody can undo the change any more. Its jobs go on, and its progress stays until they end.
    pub(crate) fn forget_folder_change(&mut self, id: FolderChangeId) -> Result<()> {
        let tx = self.conn.transaction().db()?;
        tx.execute("DELETE FROM folder_change_items WHERE change = ?", [id.id])
            .db()?;
        tx.execute(
            "UPDATE folder_changes SET undo = NULL WHERE id = ?",
            [id.id],
        )
        .db()?;
        tx.execute("DELETE FROM folder_changes WHERE id = ? AND ended", [id.id])
            .db()?;
        tx.commit().db()
    }
}
