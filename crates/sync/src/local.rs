//! Per-message actions are journaled before the corresponding mail-store write.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use hyperbox_core::archive;
use hyperbox_core::contract::model::{
    Account, AccountId, ArchiveMode, FlagChanges, Flags, Folder, FolderId, FolderRole, MailBackend,
    MessageId, MessageMeta, ThreadId,
};
use hyperbox_core::contract::source::Action;
use hyperbox_core::contract::store::Store;
use hyperbox_core::contract::{Error, Result};
use hyperbox_providers::Labels;

use crate::db::State;
use crate::delta::{self, Places};
use crate::edits::{Intent, Projection};

pub fn set_flags(s: &mut State, id: MessageId, changes: FlagChanges) -> Result<Changed> {
    let meta = message(s.store.as_ref(), id)?;
    let flags = delta::with_changes(meta.flags, changes);
    let action = Action::SetFlags {
        remote_id: meta.remote_id.clone(),
        changes,
    };
    let State { store, queue } = s;
    queue.edit(store.as_mut(), &meta, action, Projection::Flags(flags))?;
    Ok(Changed::all(meta.account))
}

/// A change of the flags of one Message, for [`crate::Engine::mark`]. The caller read the Message
/// before, so that this change does not read its body again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    pub message: MessageId,
    pub account: AccountId,
    pub remote_id: String,
    /// The Message-ID header.
    pub header: Option<String>,
    pub changes: FlagChanges,
}

impl Mark {
    pub fn new(meta: MessageMeta, changes: FlagChanges) -> Self {
        Self {
            message: meta.id,
            account: meta.account,
            remote_id: meta.remote_id,
            header: meta.message_id,
            changes,
        }
    }
}

/// What [`crate::Engine::mark`] did.
#[derive(Debug, Default)]
pub struct Marked {
    /// The Messages that changed. One that had the mark before is not here.
    pub messages: Vec<MessageId>,
    /// Why the Messages of an Account, and of the ones after it, did not change.
    pub error: Option<Error>,
}

/// Changes many Messages of any Accounts, each Account in one write of the store
/// ([`crate::queue::Queue::write_edits`]). Returns the Accounts that changed too. The flags count as they are now, not as they were when the caller
/// read the Message. A Message that is gone is left out; `Error::NotFound` when none is left.
pub fn mark(s: &mut State, marks: Vec<Mark>) -> Result<(Vec<AccountId>, Marked)> {
    let State { store, queue } = s;
    let store = store.as_mut();
    let asked = marks.len();
    let mut gone = 0;
    let mut now: HashMap<MessageId, Flags> = HashMap::new();
    let mut edits: BTreeMap<AccountId, Vec<(String, Intent)>> = BTreeMap::new();
    let mut messages: BTreeMap<AccountId, Vec<MessageId>> = BTreeMap::new();
    for mut mark in marks {
        let mut state = store.message_state(mark.account, &mark.remote_id)?;
        if state.is_none() {
            // A move can have given it another id at the server since.
            match message(store, mark.message) {
                Ok(meta) => {
                    state = Some((meta.flags, meta.folders.clone()));
                    mark = Mark::new(meta, mark.changes);
                }
                Err(Error::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
        let Some((flags, folders)) = state else {
            gone += 1;
            continue;
        };
        let flags = now.get(&mark.message).copied().unwrap_or(flags);
        let after = delta::with_changes(flags, mark.changes);
        if after == flags {
            continue;
        }
        let action = Action::SetFlags {
            remote_id: mark.remote_id.clone(),
            changes: mark.changes,
        };
        let intent = Intent::flags(action, after, mark.header, (flags, folders));
        let edits = edits.entry(mark.account).or_default();
        edits.push((mark.remote_id, intent));
        if now.insert(mark.message, after).is_none() {
            messages.entry(mark.account).or_default().push(mark.message);
        }
    }
    if asked > 0 && gone == asked {
        return Err(Error::NotFound("These messages are gone.".into()));
    }
    let (accounts, error) = queue.write_edits(store, edits)?;
    let changed = accounts.iter().filter_map(|a| messages.remove(a));
    let messages = changed.flatten().collect();
    Ok((accounts, Marked { messages, error }))
}

/// One change of the Folders of a Thread, for [`crate::Engine::change`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Takes the Thread's Messages that are in the Inbox out of it; the others (a Sent copy) stay
    /// as they are.
    Archive(ThreadId),
    /// Archived mail back to the Inbox. It does not know what one archive changed: that is
    /// [`Change::Back`].
    Unarchive(ThreadId),
    Trash(ThreadId),
    /// Adds Folders to each Message of the Thread, except a draft and deleted mail, and takes
    /// each Message out of the Folders of `remove`.
    Folders {
        thread: ThreadId,
        add: Vec<FolderId>,
        remove: Vec<FolderId>,
    },
    /// Moves the Thread to the Folder `to`, out of `from`, the Folder that the person looks at.
    Move {
        thread: ThreadId,
        to: FolderId,
        from: Option<FolderId>,
    },
    /// Undoes an archive, a move or a change of Folders: each Message leaves what it got and gets
    /// back what it left. `to` is the Folder that the person moved them to.
    Back {
        to: Option<FolderId>,
        messages: Vec<Moved>,
    },
    /// Undoes a trash: each Message goes back to exactly its own Folders.
    Restore {
        messages: Vec<(MessageId, Vec<FolderId>)>,
    },
}

/// What a [`Change`] did to one Message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub message: MessageId,
    /// The Folders it left.
    pub left: Vec<FolderId>,
    /// The Folders it got.
    pub got: Vec<FolderId>,
}

/// What a [`Change`] does to the Messages of its Thread. Nothing is written yet.
pub struct Plan {
    pub account: AccountId,
    steps: Vec<Step>,
}

impl Plan {
    /// The Messages that change.
    pub fn moved(&self) -> Vec<Moved> {
        self.steps.iter().filter_map(|s| s.moved.clone()).collect()
    }

    /// Whether each Message that changes is still as it was when the plan was made.
    fn fits(&self, store: &dyn Store) -> Result<bool> {
        for step in &self.steps {
            if !step.fits(store, self.account)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn sorted(folders: &[FolderId]) -> Vec<FolderId> {
    let mut folders = folders.to_vec();
    folders.sort_unstable();
    folders
}

/// Finds what each change does. An error is the change's own: it does not stop the others.
pub fn plan_all(store: &dyn Store, changes: &[Change]) -> Vec<Result<Plan>> {
    let mut mailboxes = Mailboxes::default();
    let plans = changes.iter().map(|c| plan(store, &mut mailboxes, c));
    plans.collect()
}

/// Writes the plans of many Threads, the ones of each Account in one write of the store
/// ([`crate::queue::Queue::write_edits`]). Returns the Accounts that changed, and for each change
/// what it did or why it did nothing. A plan that a change since made wrong is made again. No two
/// changes are for one Thread.
#[allow(clippy::type_complexity)]
pub fn write_all(
    s: &mut State,
    changes: &[Change],
    plans: Vec<Result<Plan>>,
) -> Result<(Vec<AccountId>, Vec<Result<Vec<Moved>>>)> {
    let State { store, queue } = s;
    let store = store.as_mut();
    let mut mailboxes = Mailboxes::default();
    let mut edits: BTreeMap<AccountId, Vec<(String, Intent)>> = BTreeMap::new();
    let mut done = Vec::with_capacity(changes.len());
    for (change, planned) in changes.iter().zip(plans) {
        let planned = match planned {
            Ok(p) if !p.fits(store)? => plan(store, &mut mailboxes, change),
            planned => planned,
        };
        done.push(planned.map(|p| {
            let moved = p.moved();
            if !p.steps.is_empty() {
                let steps = p.steps.into_iter().map(|s| (s.remote_id, s.intent));
                edits.entry(p.account).or_default().extend(steps);
            }
            (p.account, moved)
        }));
    }
    let asked: Vec<AccountId> = edits.keys().copied().collect();
    let (accounts, refused) = queue.write_edits(store, edits)?;
    let results = done.into_iter().map(|done| {
        let (account, moved) = done?;
        match &refused {
            Some(e) if asked.contains(&account) && !accounts.contains(&account) => Err(e.clone()),
            _ => Ok(moved),
        }
    });
    let results = results.collect();
    Ok((accounts, results))
}

/// Changes one Thread, its Messages in turn: a failure keeps the ones before it.
pub fn change(s: &mut State, change: &Change) -> Result<(Changed, Vec<Moved>)> {
    let plan = plan(s.store.as_ref(), &mut Mailboxes::default(), change)?;
    let moved = plan.moved();
    Ok((apply(s, plan)?, moved))
}

fn plan(store: &dyn Store, mailboxes: &mut Mailboxes, change: &Change) -> Result<Plan> {
    let mut load = |thread: &ThreadId| load(store, mailboxes, *thread);
    match change {
        Change::Archive(thread) => archive(&load(thread)?),
        Change::Unarchive(thread) => unarchive(&load(thread)?),
        Change::Trash(thread) => Ok(trash(&load(thread)?)),
        Change::Folders {
            thread,
            add,
            remove,
        } => folders(&load(thread)?, add, remove),
        Change::Move { thread, to, from } => move_thread(&load(thread)?, *to, *from),
        Change::Back { to, messages } => move_back(store, mailboxes, *to, messages),
        Change::Restore { messages } => restore(store, mailboxes, messages),
    }
}

/// [`Change::Archive`]. `ArchiveMode::RemoveInbox` (Gmail) removes the INBOX label.
/// `ArchiveMode::MoveToArchive` moves to the Folder the person chose, else to the Folder with
/// the Archive role, else to a Folder named "Archive", else to the Folder with the `All` role
/// (`[Gmail]/All Mail`). Without one, or when the chosen Folder left the server, it is
/// `Invalid` before any change: an IMAP Message cannot be in no mailbox, and mail never moves
/// to a Folder the person did not choose.
///
/// The `All` Folder is always in the action's `add`, also for a Message that is in it already:
/// the source counts a copy in a virtual mailbox as no copy, so the Inbox copy must move there.
///
/// Where a Message can be in several Folders (Fastmail), one that is in another Folder too needs
/// no archive: it only leaves the Inbox.
fn archive(t: &ThreadFacts) -> Result<Plan> {
    let Some(inbox) = t.role(FolderRole::Inbox) else {
        return Ok(t.plan(Vec::new()));
    };
    let in_inbox = t.messages.iter().filter(|m| m.folders.contains(&inbox.id));
    let stays = |m: &MessageMeta| {
        let own = own_folders(m, &t.mailbox.folders, t.mailbox.labels());
        own.iter().any(|f| f.id != inbox.id)
    };
    let archive = match t.mailbox.archive() {
        Err(_) if t.account().semantics.many_folders && in_inbox.clone().all(stays) => None,
        archive => archive?,
    };
    let add: Vec<&Folder> = archive.into_iter().collect();
    let always = archive.is_some_and(|f| f.role == Some(FolderRole::All));
    folder_change(t, in_inbox, &add, &[inbox], always)
}

/// [`Change::Unarchive`] (Undo of "Send and archive"). With an Archive Folder, its Messages move
/// back to the Inbox. Without one (Gmail's labels, or `All` as the archive), the Messages that
/// are not in Sent get the Inbox again: archive took the Inbox from those.
fn unarchive(t: &ThreadFacts) -> Result<Plan> {
    let inbox = t
        .role(FolderRole::Inbox)
        .ok_or_else(|| Error::Rejected("This account has no Inbox folder.".into()))?;
    let archive = match t.account().semantics.archive {
        ArchiveMode::RemoveInbox => None,
        ArchiveMode::MoveToArchive => t
            .archive_target()
            .folder()
            .filter(|f| f.role != Some(FolderRole::All)),
    };
    let sent = t.role(FolderRole::Sent).map(|f| f.id);
    let back = t.messages.iter().filter(|m| match archive {
        Some(a) => m.folders.contains(&a.id),
        None => sent.is_none_or(|id| !m.folders.contains(&id)),
    });
    let remove: Vec<&Folder> = archive.into_iter().collect();
    folder_change(t, back, &[inbox], &remove, false)
}

/// [`Change::Folders`]. Without labels (IMAP folders) a
/// Message must stay in a mailbox: a change that leaves one in none is `Rejected` before any
/// change. On Graph a Message is in exactly one Folder, so only the Messages in a removed
/// Folder move, as Outlook does; the others (a reply in Sent) stay where they are.
///
/// A draft and deleted mail change only when they leave a Folder of `remove`: a Folder that the
/// Thread gets is not for them, as in a move.
///
/// A label is no Folder to stay in: a change that leaves a Message with only labels is `Rejected`.
fn folders(t: &ThreadFacts, add: &[FolderId], remove: &[FolderId]) -> Result<Plan> {
    let find = |ids: &[FolderId]| {
        ids.iter()
            .map(|id| t.folder(*id))
            .collect::<Result<Vec<_>>>()
    };
    let (add, remove) = (find(add)?, find(remove)?);
    let one_folder = t.account().mail.backend == MailBackend::Graph;
    let labels = t.mailbox.labels();
    let gets = |m: &MessageMeta| {
        !one_folder && files(place(m, &own_folders(m, &t.mailbox.folders, labels)))
    };
    let leaves = |m: &MessageMeta| remove.iter().any(|f| m.folders.contains(&f.id));
    let messages = t.messages.iter().filter(|m| leaves(m) || gets(m));
    folder_change(t, messages, &add, &remove, false)
}

/// Where a Message is. Of a Thread that moves out of a search, only the Messages in the first
/// Place that has one move.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Place {
    /// The Inbox, Archive or a Folder of the person; on Gmail also All Mail alone.
    Kept,
    /// Trash or Spam, also when it is in another Folder too.
    Deleted,
    /// Sent alone.
    Sent,
}

/// The Folders that the Message leaves only when it moves.
pub(crate) fn own_folders<'a>(
    m: &MessageMeta,
    folders: &'a [Folder],
    labels: Labels,
) -> Vec<&'a Folder> {
    folders
        .iter()
        .filter(|f| m.folders.contains(&f.id) && is_own(f, labels))
        .collect()
}

/// All Mail, Starred and Important are views of the server, and a label stays with its Message
/// wherever that one goes.
fn is_own(folder: &Folder, labels: Labels) -> bool {
    use FolderRole::{All, Important, Starred};
    !matches!(folder.role, Some(All | Starred | Important)) && !labels.has(folder)
}

/// The Place of a Message in the Folders `own`; none for a draft, which never moves. A discarded
/// draft counts as deleted, so it comes back from Trash with its Thread.
pub(crate) fn place(m: &MessageMeta, own: &[&Folder]) -> Option<Place> {
    let has = |role| own.iter().any(|f| f.role == Some(role));
    if own.iter().any(|f| holds_deleted(f)) {
        Some(Place::Deleted)
    } else if has(FolderRole::Drafts) || (own.is_empty() && m.flags.draft) {
        None
    } else if has(FolderRole::Sent) && own.len() == 1 {
        Some(Place::Sent)
    } else {
        Some(Place::Kept)
    }
}

/// Mail in Trash or Spam: a server deletes it after some time.
pub(crate) fn holds_deleted(folder: &Folder) -> bool {
    matches!(folder.role, Some(FolderRole::Trash | FolderRole::Spam))
}

/// Whether a Message in this Place gets the Folders that its Thread gets.
fn files(place: Option<Place>) -> bool {
    matches!(place, Some(Place::Kept | Place::Sent))
}

/// The Folders that already hold each Message of a Thread that [`Change::Folders`] would add:
/// adding the Thread to one of them changes nothing for the person. `None` when the Thread can get
/// none: a Message of the Account is in one Folder and there is no label, or the Thread is no mail
/// to file (it is in Trash or Spam, or a draft).
pub fn filed<'a>(
    messages: impl IntoIterator<Item = &'a MessageMeta>,
    folders: &'a [Folder],
    account: &Account,
) -> Option<Vec<FolderId>> {
    let labels = Labels::of(account);
    if !account.semantics.many_folders && !folders.iter().any(|f| labels.has(f)) {
        return None;
    }
    let mail = placed(messages, folders, labels);
    let any = |place| mail.iter().any(|(.., p)| *p == place);
    if any(Place::Deleted) && !any(Place::Kept) {
        return None;
    }
    let mail: Vec<_> = mail.iter().filter(|(.., p)| files(Some(*p))).collect();
    if mail.is_empty() {
        return None;
    }
    let sent = |own: &[&Folder]| own.iter().any(|f| f.role == Some(FolderRole::Sent));
    let held = |f: &&Folder| {
        let inside = |m: &MessageMeta| m.folders.contains(&f.id);
        // A sent answer is in no Inbox, and its Thread is still in the Inbox.
        let whole = |own: &[&Folder]| f.role == Some(FolderRole::Inbox) && sent(own);
        mail.iter().any(|(m, ..)| inside(m))
            && mail.iter().all(|(m, own, _)| inside(m) || whole(own))
    };
    Some(folders.iter().filter(held).map(|f| f.id).collect())
}

/// [`Change::Move`]: the Messages in `from`, or without one (a search) those of the first [`Place`]. A `from` that no Message can leave,
/// such as Gmail's Sent, counts as none.
///
/// They leave `from`, else Trash and Spam, else the Inbox; on IMAP and Outlook also the one Folder
/// that a Message is in. An IMAP Message with copies outside the Inbox gets one more, so no mail
/// is lost. On Gmail and Fastmail the rest of the Thread gets `to` too, except deleted mail.
///
/// A label as `from` counts as none too: each Message leaves the Folder that it is in and keeps the
/// label. A label as `to` only adds the label.
fn move_thread(t: &ThreadFacts, to: FolderId, from: Option<FolderId>) -> Result<Plan> {
    let to = t.folder(to)?;
    let labels = t.mailbox.labels();
    if labels.has(to) {
        return folders(t, &[to.id], &[]);
    }
    let from = from.map(|id| t.folder(id)).transpose()?;
    let many = t.account().semantics.many_folders;
    let no_folder = t.account().semantics.no_folder;
    // Fastmail shows a deleted Message in each folder that it keeps, so it keeps none, as in
    // `Action::Trash`. A Gmail Message keeps its labels: "Not spam" must find them again.
    let alone = many && !no_folder && holds_deleted(to);

    let mail = placed(&t.messages, &t.mailbox.folders, labels);
    if mail.is_empty() {
        return Err(Error::Invalid(
            "Hyperbox cannot move a draft. It stays in Drafts until you send it.".into(),
        ));
    }
    let is_in = |own: &[&Folder], folder: &Folder| own.iter().any(|f| f.id == folder.id);
    let from = from
        .filter(|f| !server_fills(f, no_folder) && mail.iter().any(|(_, own, _)| is_in(own, f)));
    let first = mail.iter().map(|(.., place)| *place).min();

    let mut steps = Vec::new();
    for (m, own, place) in &mail {
        let moves = from.map_or(Some(*place) == first, |f| is_in(own, f));
        let leaves = |f: &Folder| match from {
            _ if alone => true,
            Some(from) => f.id == from.id,
            None if *place == Place::Deleted => holds_deleted(f),
            None => f.role == Some(FolderRole::Inbox) || (!many && own.len() == 1),
        };
        let gets = moves || (many && !alone && *place != Place::Deleted);
        let left: Vec<&Folder> = own
            .iter()
            .copied()
            .filter(|f| moves && f.id != to.id && leaves(f))
            .collect();
        let got: Vec<&Folder> = [to]
            .into_iter()
            .filter(|f| gets && !m.folders.contains(&f.id))
            .collect();
        if left.is_empty() && got.is_empty() {
            continue;
        }
        steps.push(step(m, &got, &left));
    }
    Ok(t.plan(steps))
}

/// The Messages that a move can take, with their own Folders and their Place.
fn placed<'a>(
    messages: impl IntoIterator<Item = &'a MessageMeta>,
    folders: &'a [Folder],
    labels: Labels,
) -> Vec<(&'a MessageMeta, Vec<&'a Folder>, Place)> {
    let with_place = |m| {
        let own = own_folders(m, folders, labels);
        place(m, &own).map(|place| (m, own, place))
    };
    messages.into_iter().filter_map(with_place).collect()
}

/// A Message of a Thread that [`Change::Move`] can take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Movable {
    /// A move without a `from` takes it.
    pub first: bool,
    /// The Folders that hold it and that can be the `from` of a move.
    pub folders: Vec<FolderId>,
}

/// The Messages of a Thread that [`Change::Move`] can take; none of them is a draft.
pub fn movable<'a>(
    messages: impl IntoIterator<Item = &'a MessageMeta>,
    folders: &'a [Folder],
    account: &Account,
) -> Vec<Movable> {
    let no_folder = account.semantics.no_folder;
    let mail = placed(messages, folders, Labels::of(account));
    let first = mail.iter().map(|(.., place)| *place).min();
    mail.into_iter()
        .map(|(_, own, place)| Movable {
            first: Some(place) == first,
            folders: own
                .into_iter()
                .filter(|f| !server_fills(f, no_folder))
                .map(|f| f.id)
                .collect(),
        })
        .collect()
}

/// [`Change::Back`]. A Message that left `to` since, or what it got, or was deleted, stays where it
/// is, and one that is gone is left out; when all are gone it is `NotFound`.
fn move_back(
    store: &dyn Store,
    mailboxes: &mut Mailboxes,
    to: Option<FolderId>,
    messages: &[Moved],
) -> Result<Plan> {
    let found = still_stored(store, messages, |m| m.message)?;
    let Some((first, _)) = found.first() else {
        return Err(Error::NotFound("The moved messages are gone.".into()));
    };
    let mailbox = mailboxes.get(store, first.account)?;
    let mut steps = Vec::new();
    for (meta, moved) in &found {
        steps.extend(back_step(&mailbox, to, meta, &moved.left, &moved.got)?);
    }
    Ok(Plan {
        account: first.account,
        steps,
    })
}

/// [`move_back`] of one Message. `None`: it stays where it is.
pub(crate) fn back_step(
    mailbox: &Mailbox,
    to: Option<FolderId>,
    meta: &MessageMeta,
    left: &[FolderId],
    got: &[FolderId],
) -> Result<Option<Step>> {
    let all = &mailbox.folders;
    let mut others = all
        .iter()
        .filter(|f| Some(f.id) != to && meta.folders.contains(&f.id));
    let mut there = to.iter().chain(got);
    if !there.all(|f| meta.folders.contains(f)) || others.any(holds_deleted) {
        return Ok(None);
    }
    let pick = |ids: &[FolderId], inside: bool| {
        let mine = all.iter().filter(|f| ids.contains(&f.id));
        mine.filter(|f| meta.folders.contains(&f.id) == inside)
            .collect::<Vec<_>>()
    };
    let (back, mut taken) = (pick(left, false), pick(got, true));
    // All Mail holds each Message: no Message leaves it.
    taken.retain(|f| f.role != Some(FolderRole::All));
    if back.is_empty() && taken.is_empty() {
        return Ok(None);
    }
    let step = step(meta, &back, &taken);
    let homeless = step.after.is_empty() && !mailbox.account.semantics.no_folder;
    if homeless || (!taken.is_empty() && mailbox.only_labels(&step.after)) {
        return Err(Error::Rejected(
            "The folder that the message left is gone. Move the message to another folder.".into(),
        ));
    }
    Ok(Some(step))
}

/// [`Change::Trash`]: locally the Message is only in the Trash Folder (in no Folder when the Account
/// has none); the server decides when it is gone.
fn trash(t: &ThreadFacts) -> Plan {
    let trash = t.role(FolderRole::Trash).map(|f| f.id);
    t.plan(t.messages.iter().map(|m| trash_step(m, trash)).collect())
}

pub(crate) fn trash_step(m: &MessageMeta, trash: Option<FolderId>) -> Step {
    let action = Action::Trash {
        remote_id: m.remote_id.clone(),
    };
    let mut step = Step::new(m, trash.into_iter().collect(), action);
    if trash.is_some_and(|id| m.folders.contains(&id)) {
        // An undo leaves it in the trash.
        step.moved = None;
    }
    step
}

/// One server draft to the trash, and the Folders it was in, for [`restore`]. The other Messages
/// of its Thread stay. `Invalid` when it is no draft any more: sent, moved or trashed elsewhere.
pub fn trash_draft(s: &mut State, id: MessageId) -> Result<(AccountId, Vec<FolderId>)> {
    let meta = message(s.store.as_ref(), id)?;
    let folders = s.store.folders(meta.account)?;
    let role = |role| folders.iter().find(|f| f.role == Some(role)).map(|f| f.id);
    let is_in = |f: Option<FolderId>| f.is_some_and(|f| meta.folders.contains(&f));
    let trash = role(FolderRole::Trash);
    if !is_in(role(FolderRole::Drafts)) || is_in(trash) {
        return Err(Error::Invalid(
            "This draft is not in Drafts any more.".into(),
        ));
    }
    let action = Action::Trash {
        remote_id: meta.remote_id.clone(),
    };
    let plan = Plan {
        account: meta.account,
        steps: vec![Step::new(&meta, trash.into_iter().collect(), action)],
    };
    apply(s, plan)?;
    Ok((meta.account, meta.folders.clone()))
}

/// [`Change::Restore`], for `messages` of one Account. A Message that left the trash since stays where it is, and one that is gone is left
/// out; when all are gone it is `NotFound`.
fn restore(
    store: &dyn Store,
    mailboxes: &mut Mailboxes,
    messages: &[(MessageId, Vec<FolderId>)],
) -> Result<Plan> {
    let found = still_stored(store, messages, |(id, _)| *id)?;
    let Some((first, _)) = found.first() else {
        return Err(Error::NotFound("The deleted messages are gone.".into()));
    };
    let mailbox = mailboxes.get(store, first.account)?;
    let mut steps = Vec::new();
    for (meta, (_, folders)) in &found {
        steps.extend(restore_step(&mailbox, meta, folders)?);
    }
    Ok(Plan {
        account: first.account,
        steps,
    })
}

/// [`restore`] of one Message. `None`: it stays where it is.
pub(crate) fn restore_step(
    mailbox: &Mailbox,
    meta: &MessageMeta,
    folders: &[FolderId],
) -> Result<Option<Step>> {
    let trash = mailbox.role(FolderRole::Trash);
    let in_trash = match trash {
        Some(t) => meta.folders.contains(&t.id),
        None => meta.folders.is_empty(),
    };
    if !in_trash {
        return Ok(None);
    }
    let all = mailbox.folders.iter();
    let back: Vec<&Folder> = all.filter(|f| folders.contains(&f.id)).collect();
    let no_folder = mailbox.account.semantics.no_folder;
    let mut add: Vec<&Folder> = back
        .iter()
        .copied()
        .filter(|f| !server_fills(f, no_folder))
        .collect();
    if add.is_empty() && !no_folder {
        // Only in a virtual mailbox: the server still needs a target.
        add.clone_from(&back);
    }
    // The server takes the Message out of the trash only for a Folder, and the labels come after.
    let labels = mailbox.labels();
    add.sort_by_key(|f| labels.has(f));
    if add.first().is_none_or(|f| labels.has(f)) && !no_folder {
        return Err(Error::Rejected(
            "The folder of the deleted message is gone. Move the message from Trash.".into(),
        ));
    }
    let action = Action::Move {
        remote_id: meta.remote_id.clone(),
        add: add.iter().map(|f| f.remote_id.clone()).collect(),
        remove: trash.iter().map(|f| f.remote_id.clone()).collect(),
    };
    let mut after: Vec<FolderId> = back.iter().map(|f| f.id).collect();
    if no_folder {
        // Gmail keeps the labels of a Message in the trash, also those that `folders` lacks.
        let labels = meta.folders.iter().copied();
        after.extend(labels.filter(|f| !folders.contains(f) && trash.is_none_or(|t| t.id != *f)));
    }
    Ok(Some(Step::new(meta, after, action)))
}

/// Folders that the server fills itself, so a move must not name them: Gmail's Sent, Drafts and
/// All Mail labels (`no_folder`), and the virtual mailboxes of an IMAP server.
pub(crate) fn server_fills(folder: &Folder, no_folder: bool) -> bool {
    match folder.role {
        Some(FolderRole::All) => true,
        Some(FolderRole::Sent | FolderRole::Drafts) => no_folder,
        Some(FolderRole::Starred | FolderRole::Important) => !no_folder,
        _ => false,
    }
}

/// With `add_always`, the action names every `add` Folder, also one the Message is in already.
fn folder_change<'a>(
    t: &ThreadFacts,
    messages: impl Iterator<Item = &'a MessageMeta>,
    add: &[&Folder],
    remove: &[&Folder],
    add_always: bool,
) -> Result<Plan> {
    let mut steps = Vec::new();
    for m in messages {
        let added: Vec<&Folder> = add
            .iter()
            .copied()
            .filter(|f| !m.folders.contains(&f.id))
            .collect();
        let removed: Vec<&Folder> = remove
            .iter()
            .copied()
            .filter(|f| m.folders.contains(&f.id))
            .collect();
        if added.is_empty() && removed.is_empty() {
            continue;
        }
        let step = step(m, if add_always { add } else { &added }, &removed);
        let homeless = step.after.is_empty() && !t.account().semantics.no_folder;
        if homeless || (!removed.is_empty() && t.mailbox.only_labels(&step.after)) {
            return Err(Error::Rejected(
                "An IMAP message must stay in a folder. Choose a folder to move it to.".into(),
            ));
        }
        steps.push(step);
    }
    Ok(t.plan(steps))
}

/// The change of one Message.
pub(crate) struct Step {
    pub remote_id: String,
    flags: Flags,
    before: Vec<FolderId>,
    after: Vec<FolderId>,
    /// With the action that puts it there.
    pub intent: Intent,
    /// What an undo takes back.
    pub moved: Option<Moved>,
}

impl Step {
    fn new(m: &MessageMeta, after: Vec<FolderId>, action: Action) -> Self {
        let without = |a: &[FolderId], b: &[FolderId]| -> Vec<FolderId> {
            a.iter().copied().filter(|f| !b.contains(f)).collect()
        };
        let (left, got) = (without(&m.folders, &after), without(&after, &m.folders));
        let moved = Moved {
            message: m.id,
            left,
            got,
        };
        Self {
            remote_id: m.remote_id.clone(),
            flags: m.flags,
            before: m.folders.clone(),
            intent: Intent::new(m, action, Projection::Folders(after.clone())),
            after,
            moved: (!moved.left.is_empty() || !moved.got.is_empty()).then_some(moved),
        }
    }

    /// A change of its flags. `None`: it has them already.
    pub fn flags(m: &MessageMeta, changes: FlagChanges) -> Option<Self> {
        let after = delta::with_changes(m.flags, changes);
        if after == m.flags {
            return None;
        }
        let action = Action::SetFlags {
            remote_id: m.remote_id.clone(),
            changes,
        };
        Some(Self {
            remote_id: m.remote_id.clone(),
            flags: m.flags,
            before: m.folders.clone(),
            intent: Intent::new(m, action, Projection::Flags(after)),
            after: m.folders.clone(),
            moved: None,
        })
    }

    /// Whether the Message is still as it was when the step was made.
    pub fn fits(&self, store: &dyn Store, account: AccountId) -> Result<bool> {
        let now = store.message_state(account, &self.remote_id)?;
        Ok(now.is_some_and(|(flags, folders)| {
            flags == self.flags && sorted(&folders) == sorted(&self.before)
        }))
    }
}

pub(crate) fn step(m: &MessageMeta, add: &[&Folder], remove: &[&Folder]) -> Step {
    let mut folders = m.folders.clone();
    folders.retain(|id| !remove.iter().any(|f| f.id == *id));
    for f in add {
        if !folders.contains(&f.id) {
            folders.push(f.id);
        }
    }
    let remote = |list: &[&Folder]| list.iter().map(|f| f.remote_id.clone()).collect();
    let action = Action::Move {
        remote_id: m.remote_id.clone(),
        add: remote(add),
        remove: remote(remove),
    };
    Step::new(m, folders, action)
}

/// A local action that changed the store: its Account, and the error that stopped it after
/// some Messages (those keep their change and their job).
pub struct Changed {
    pub account: AccountId,
    pub error: Option<Error>,
}

impl Changed {
    fn all(account: AccountId) -> Self {
        Self {
            account,
            error: None,
        }
    }
}

/// For each Message in turn: queues its action and sets its Folders. A failure at the first
/// Message is an error; a later one is a part-way [`Changed`].
fn apply(s: &mut State, plan: Plan) -> Result<Changed> {
    let State { store, queue } = s;
    let account = plan.account;
    for (i, step) in plan.steps.into_iter().enumerate() {
        let done = queue.edit_one(store.as_mut(), account, step.remote_id, step.intent);
        match done {
            Ok(()) => {}
            Err(e) if i == 0 => return Err(e),
            Err(e) => {
                return Ok(Changed {
                    account,
                    error: Some(e),
                });
            }
        }
    }
    Ok(Changed::all(account))
}

/// An Account and its Folders.
#[derive(Clone)]
pub(crate) struct Mailbox {
    pub account: Account,
    pub folders: Vec<Folder>,
}

impl Mailbox {
    pub fn of(store: &dyn Store, id: AccountId) -> Result<Self> {
        Ok(Self {
            account: account(store, id)?,
            folders: store.folders(id)?,
        })
    }

    pub fn labels(&self) -> Labels {
        Labels::of(&self.account)
    }

    /// Whether a Message with a label would have no Folder in `after`: the label is no place to
    /// stay in.
    fn only_labels(&self, after: &[FolderId]) -> bool {
        let labels = self.labels();
        let mut there = self.folders.iter().filter(|f| after.contains(&f.id));
        there.clone().any(|f| labels.has(f)) && !there.any(|f| is_own(f, labels))
    }

    pub fn places(&self) -> Places {
        Places::new(&self.folders, self.account.semantics.no_folder)
    }

    pub fn role(&self, role: FolderRole) -> Option<&Folder> {
        self.folders.iter().find(|f| f.role == Some(role))
    }

    pub fn folder(&self, id: FolderId) -> Result<&Folder> {
        self.folders.iter().find(|f| f.id == id).ok_or_else(|| {
            Error::Invalid("The folder is not in this account. Choose another folder.".into())
        })
    }

    /// Where archive moves to: the Folder the person chose, else the Archive role, else a
    /// Folder named "Archive", else `All` (`hyperbox_core::archive`). `None`: archive only takes
    /// the Message out of the Inbox.
    pub fn archive(&self) -> Result<Option<&Folder>> {
        match self.account.semantics.archive {
            ArchiveMode::RemoveInbox => Ok(None),
            ArchiveMode::MoveToArchive => {
                let target = archive::target(&self.account.settings, &self.folders);
                let refused = || Error::Invalid(target.problem().unwrap_or_default().into());
                target.folder().map(Some).ok_or_else(refused)
            }
        }
    }
}

/// The ones that a change of many Threads needs, each read once.
#[derive(Default)]
struct Mailboxes(HashMap<AccountId, Rc<Mailbox>>);

impl Mailboxes {
    fn get(&mut self, store: &dyn Store, id: AccountId) -> Result<Rc<Mailbox>> {
        if let Some(known) = self.0.get(&id) {
            return Ok(Rc::clone(known));
        }
        let mailbox = Rc::new(Mailbox::of(store, id)?);
        self.0.insert(id, Rc::clone(&mailbox));
        Ok(mailbox)
    }
}

/// A Thread's Messages and where they are.
struct ThreadFacts {
    mailbox: Rc<Mailbox>,
    messages: Vec<MessageMeta>,
}

impl ThreadFacts {
    fn account(&self) -> &Account {
        &self.mailbox.account
    }

    fn plan(&self, steps: Vec<Step>) -> Plan {
        Plan {
            account: self.account().id,
            steps,
        }
    }

    fn role(&self, role: FolderRole) -> Option<&Folder> {
        self.mailbox.role(role)
    }

    fn folder(&self, id: FolderId) -> Result<&Folder> {
        self.mailbox.folder(id)
    }

    fn archive_target(&self) -> archive::Target<'_> {
        archive::target(&self.account().settings, &self.mailbox.folders)
    }
}

fn load(store: &dyn Store, mailboxes: &mut Mailboxes, thread: ThreadId) -> Result<ThreadFacts> {
    let messages: Vec<MessageMeta> = store.thread(thread)?.into_iter().map(|(m, _)| m).collect();
    let first = messages
        .first()
        .ok_or_else(|| Error::NotFound(format!("thread {}", thread.0)))?;
    Ok(ThreadFacts {
        mailbox: mailboxes.get(store, first.account)?,
        messages,
    })
}

pub fn account(store: &dyn Store, id: AccountId) -> Result<Account> {
    store
        .accounts()?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| Error::NotFound(format!("account {}", id.0)))
}

pub fn message(store: &dyn Store, id: MessageId) -> Result<MessageMeta> {
    store.message(id).map(|(_, meta, _)| meta)
}

/// The Messages of an undo that are still stored, each with its item.
fn still_stored<'a, T>(
    store: &dyn Store,
    items: &'a [T],
    id: impl Fn(&T) -> MessageId,
) -> Result<Vec<(MessageMeta, &'a T)>> {
    let mut found = Vec::new();
    for item in items {
        match message(store, id(item)) {
            Ok(meta) => found.push((meta, item)),
            Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

/// The stored Message with this id of the server.
pub fn by_remote_id(
    store: &dyn Store,
    account: AccountId,
    remote_id: &str,
) -> Result<Option<MessageMeta>> {
    for thread in store.threads_for_remote(account, &[remote_id.to_owned()])? {
        let mut messages = store.thread(thread)?.into_iter().map(|(meta, _)| meta);
        let found = messages.find(|m| m.account == account && m.remote_id == remote_id);
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}
