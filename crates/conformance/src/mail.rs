//! A scripted in-memory `MailSource` and fixture mail (example.com addresses only).
//! No network, no real accounts.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use hyperbox_core::bins::Bins;
use hyperbox_core::contract::model::{Flags, FolderRole, Timestamp};
use hyperbox_core::contract::query::Query;
use hyperbox_core::contract::source::{
    Action, Applied, Change, Changes, DeltaKind, MailCapabilities, MailSource, MailSubmission,
    Priority, Progress, PushKind, RemoteFolder, RemoteMessage, RemoteSummary, SearchPage, SentCopy,
    SyncCursor,
};
use hyperbox_core::contract::{BoxFuture, Error, Result};
use hyperbox_core::groups::{one_by_one, split};
use hyperbox_core::new_folder;
use tokio::time::Instant;

use crate::lanes::History;

/// What another device does before the next call of this name ([`Script::before`]).
pub struct Before {
    pub call: &'static str,
    pub change: Box<dyn FnOnce(&mut Script) + Send>,
}

/// How the server names a Message after a move or trash. With `Copyuid` and `Unknown` the ids
/// are mailbox UIDs: a move or trash of a gone id is `Applied::Unknown`, as `hyperbox-imap`
/// answers it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Ids {
    /// The id stays, and `apply` says so (`Applied::Unchanged`).
    #[default]
    Stable,
    /// The id stays, but `apply` cannot tell (`Applied::Unknown`).
    Silent,
    /// IMAP with UIDPLUS: a new UID, and `apply` gives it (COPYUID, `Applied::Renamed`).
    Copyuid,
    /// IMAP without UIDPLUS: a new UID, and `apply` cannot tell it (`Applied::Unknown`).
    Unknown,
}

/// A Message as the fake server has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub raw: Vec<u8>,
    pub flags: Flags,
    pub folders: Vec<String>,
    pub thread: Option<String>,
}

impl Remote {
    pub(crate) fn as_new(&self, id: &str) -> Change {
        Change::New(RemoteMessage {
            remote_id: id.to_owned(),
            provider_thread: self.thread.clone(),
            folders: self.folders.clone(),
            flags: self.flags,
            received: None,
            raw: self.raw.clone(),
        })
    }
}

/// What the fake server answers, and what it was asked.
#[derive(Default)]
pub struct Script {
    pub mirror_hold: Option<Arc<tokio::sync::Notify>>,
    /// Answers to `mirror_draft`, in order; `Ok` when none is left.
    pub mirror_answers: VecDeque<Result<()>>,
    /// `connect` says the server keeps no draft copies (JMAP), and `mirror_draft`
    /// refuses as the contract's default does.
    pub no_draft_mirror: bool,
    pub mirrored: Vec<(i64, Option<Vec<u8>>)>,
    /// The server's Messages by `remote_id`. `Fake::page` and `Fake::seed` fill it; `apply`
    /// changes it.
    pub server: BTreeMap<String, Remote>,
    pub ids: Ids,
    /// The server has labels (Gmail): a delete takes the whole Message, with its other labels, and
    /// `trash_folder` removes the label for good.
    /// Else (IMAP, JMAP) a copy in another Folder stays.
    pub labels: bool,
    /// A Message in the trash keeps its labels, except the Inbox, as on Gmail. A label does not
    /// list what is in the trash or Spam.
    pub trash_keeps_labels: bool,
    /// `connect` says the server can only diff (`DeltaKind::FullDiff`).
    pub full_diff: bool,
    /// `connect` says that it is an IMAP server (`DeltaKind::Qresync`): `engine::setup` sets it for
    /// an IMAP Account. Else it has a history.
    pub imap: bool,
    /// Moves that gave a Message a new id: (old, new).
    pub renames: Vec<(String, String)>,
    next_uid: u32,
    /// `apply` waits this long before it acts (an action in flight).
    pub apply_delay: Option<Duration>,
    /// The server did a change (`apply`, or a request of a group), and its answer needs this long.
    pub answer_delay: Option<Duration>,
    /// One request changes many Messages (contract v26), and the server refuses it as a whole
    /// when it cannot change one of them. Each request is one `apply_all` in `calls`.
    pub groups: bool,
    /// The changes and the priority of each `apply_all`.
    pub group_sizes: Vec<(usize, Priority)>,
    /// The next `apply_all` gives only this many results (a bug in a source).
    pub short_answer: Option<usize>,
    /// `folders` panics (a bug in a source).
    pub panic_on_folders: bool,
    /// `folders` reads the list, then waits this long before it answers.
    pub folders_delay: Option<Duration>,
    /// Answers to `set_hidden`, in order; `Ok` when none is left. The `apply` delays and
    /// `lose_next_answer` count for it too.
    pub hide_answers: VecDeque<Result<()>>,
    /// The connection ends in the next `set_hidden`: these Folders are hidden, and not the one
    /// that it names (IMAP, when the first hide makes the server count the subscriptions).
    pub cut_hide: Option<Vec<String>>,
    /// Every `set_hidden` that the server got.
    pub hides: Vec<(String, bool)>,
    /// Answers to `create_folder`, in order; `Ok` when none is left. The `apply` delay counts for
    /// it too.
    pub create_answers: VecDeque<Result<()>>,
    /// Every `create_folder` that the server got.
    pub creates: Vec<(Option<String>, String)>,
    /// Answers to `rename_folder`, in order; a rename when none is left. `Ok(false)`: it began and
    /// was cut off. The `apply` delay counts for it too.
    pub rename_answers: VecDeque<Result<bool>>,
    /// Every `rename_folder` that the server got.
    pub folder_renames: Vec<(String, String)>,
    /// Answers to `move_folder`, in order; `Ok` when none is left. The `apply` delay, the
    /// `answer_delay` and `lose_next_answer` count for it too.
    pub move_answers: VecDeque<Result<()>>,
    /// Every `move_folder` that the server got.
    pub folder_moves: Vec<(String, Option<String>)>,
    /// As `move_answers`, for `trash_folder`.
    pub trash_answers: VecDeque<Result<()>>,
    /// The next refusal of `trash_folder` comes after the server took these Folders away.
    pub cut_trash: Vec<String>,
    /// Every `trash_folder` that the server got.
    pub trashed: Vec<String>,
    /// As `move_answers`, for `delete_folder`.
    pub removal_answers: VecDeque<Result<()>>,
    /// Every `delete_folder` that the server got.
    pub removals: Vec<String>,
    /// Runs once, before the server does a call of this name: the change of another device.
    pub before: Option<Before>,
    /// This many `folders` lists do not have the made Folders yet.
    pub late_lists: usize,
    /// The next `apply` acts, then answers `Offline` (the answer was lost).
    pub lose_next_answer: bool,
    /// Answers to `sync` for one cursor, before `pages`.
    pub by_cursor: Vec<(SyncCursor, Changes)>,
    pub folders: Vec<RemoteFolder>,
    /// Answers to `sync`, in order. When none is left: no changes, the same cursor.
    pub pages: VecDeque<Result<Changes>>,
    /// The next `sync` answers with its moves and the Messages for which this is true, as the
    /// server has them when it answers.
    pub sync_now: Option<fn(&Remote) -> bool>,
    /// Else a sync answers with what happened at the server since its cursor, and a recheck with
    /// the Messages as they are.
    pub history: Option<History>,
    /// While set, every call fails with this error (offline, sign-in expired).
    pub down: Option<Error>,
    /// `sync` waits this long before it answers (a slow server).
    pub sync_delay: Option<Duration>,
    /// `send` takes the Message (it is in `sent`), then waits this long before it answers:
    /// a send in progress.
    pub send_delay: Option<Duration>,
    /// Answers to `apply`, `send` and `append`, in order; `Ok` when none is left (`send`:
    /// `send_keeps_copy` decides the Sent copy).
    pub apply_answers: VecDeque<Result<()>>,
    /// `apply` of an action on these Messages always fails with this error (a Message the
    /// server cannot change), after `apply_answers`.
    pub apply_errors: HashMap<String, Error>,
    pub send_answers: VecDeque<Result<SentCopy>>,
    pub append_answers: VecDeque<Result<()>>,
    /// Attachment bytes by `(remote_id, part)`.
    pub files: BTreeMap<(String, String), Vec<u8>>,
    /// `fetch_attachment` sends each file in four steps, this long apart.
    pub file_step: Duration,
    /// `fetch_attachment` fails with this after half of the file (offline mid-download).
    pub file_cut: Option<Error>,
    /// `fetch_attachment` never ends after half of the file (the app quits meanwhile).
    pub file_stall: bool,
    /// A background `fetch_attachment` finds the connection busy (IMAP).
    pub file_busy: bool,
    /// The priority of each `fetch_attachment` that started.
    pub file_priorities: Vec<Priority>,
    /// The server keeps the Sent copy and names it (Gmail); else the engine appends one (SMTP).
    pub send_keeps_copy: bool,

    /// Contract v8. The whole messages that `body` gives, by `remote_id` (`Fake::summaries`
    /// fills it). A Message that is not here is gone from the server.
    pub bodies: BTreeMap<String, Vec<u8>>,
    /// `body` waits this long before it answers.
    pub body_delay: Option<Duration>,
    /// Another command owns the background connection until this instant.
    pub prefetch_busy_until: Option<Instant>,
    /// While set, `body` fails with this error (and nothing else does).
    pub body_down: Option<Error>,
    /// `body` of these Messages always fails with this error.
    pub body_errors: HashMap<String, Error>,
    /// The `remote_id` of every `body` call, in order.
    pub body_ids: Vec<String>,
    /// Includes requests that a folder switch cancels before a response.
    pub body_started: Vec<String>,
    pub total: Option<u64>,
    pub window: Option<u32>,
    /// Answers to `older`, in order. When none is left: no older mail.
    pub older_pages: VecDeque<Result<Changes>>,
    pub older_cursors: Vec<Option<SyncCursor>>,
    pub search_page: Vec<RemoteSummary>,
    /// The query of each `search` call, in order.
    pub searches: Vec<Query>,
    pub search_headers: Vec<String>,
    pub folder_pages: VecDeque<Result<Changes>>,
    /// IDLE-style push (contract v14c): a notify per Folder that `watch` reports. Empty: no
    /// push.
    pub folder_push: HashMap<String, Arc<tokio::sync::Notify>>,
    /// The push watches several Folders at once (`PushKind::Idle { many }`); else the first.
    pub push_many: bool,
    /// The push is one stream for the account (`PushKind::EventSource`).
    pub push_stream: bool,
    /// The Folders of each `watch` call, in order.
    pub watched: Vec<Vec<String>>,
    /// How many times a person asked to refresh (`refresh`).
    pub refreshes: usize,
    /// The Folder and `unread_only` of each `folder_ids` call.
    pub lists: Vec<(String, bool)>,
    /// `folder_ids` fails with these errors first, in order.
    pub list_errors: VecDeque<Error>,
    pub list_delay: Option<Duration>,
    pub rechecks: Vec<Vec<String>>,
    pub rechecked_changes: Vec<Change>,
    /// `recheck_members` fails with these errors first, in order.
    pub recheck_errors: VecDeque<Error>,
    pub recheck_delay: Option<Duration>,
    pub folder_reads: Vec<(String, Option<SyncCursor>)>,

    /// Every call: its name and tokio time.
    pub calls: Vec<(&'static str, Instant)>,
    pub sync_cursors: Vec<Option<SyncCursor>>,
    pub applied: Vec<Action>,
    pub sent: Vec<(Vec<u8>, Option<String>)>,
    pub appended: Vec<(String, Vec<u8>, Flags)>,
}

#[derive(Default)]
pub struct Fake(Mutex<Script>);

impl Fake {
    pub fn new(folders: Vec<RemoteFolder>) -> Arc<Self> {
        let fake = Self::default();
        fake.script().folders = folders;
        Arc::new(fake)
    }

    pub fn script(&self) -> MutexGuard<'_, Script> {
        self.0.lock().unwrap()
    }

    /// A sync answer; its changes also happen on the server.
    pub fn page(&self, changes: Vec<Change>, cursor: &str, more: bool) {
        self.seed(&changes);
        self.script().pages.push_back(Ok(Changes {
            changes,
            cursor: SyncCursor(cursor.into()),
            more,
            unopened: Vec::new(),
        }));
    }

    /// Changes on the server, without a sync answer.
    pub fn seed(&self, changes: &[Change]) {
        let mut s = self.script();
        s.note_history();
        for change in changes {
            match change {
                Change::New(m) => {
                    s.server.insert(
                        m.remote_id.clone(),
                        Remote {
                            raw: m.raw.clone(),
                            flags: m.flags,
                            folders: m.folders.clone(),
                            thread: m.provider_thread.clone(),
                        },
                    );
                }
                Change::Summary(m) => {
                    s.server.insert(
                        m.remote_id.clone(),
                        Remote {
                            raw: m.headers.clone(),
                            flags: m.flags,
                            folders: m.folders.clone(),
                            thread: m.provider_thread.clone(),
                        },
                    );
                }
                Change::Flags { remote_id, flags } => {
                    if let Some(m) = s.server.get_mut(remote_id) {
                        m.flags = *flags;
                    }
                }
                Change::Folders { remote_id, folders } => {
                    if let Some(m) = s.server.get_mut(remote_id) {
                        m.folders = folders.clone();
                    }
                }
                Change::Deleted { remote_id } => {
                    s.server.remove(remote_id);
                    s.bodies.remove(remote_id);
                }
            }
        }
    }

    /// Message `n` (remote id `m<n>`) in the Inbox without its body, received at `at`
    /// (Unix seconds; it has no Date header). Its whole message is ready for `body`.
    pub fn summary(&self, n: u32, at: Timestamp) -> Change {
        let whole = raw(n);
        let text = String::from_utf8(whole.clone()).unwrap();
        let (head, _) = text.split_once("\r\n\r\n").unwrap();
        let headers: String = head
            .split("\r\n")
            .filter(|line| !line.starts_with("Date:"))
            .map(|line| format!("{line}\r\n"))
            .collect();
        self.script().bodies.insert(format!("m{n}"), whole.clone());
        Change::Summary(RemoteSummary {
            arrived: false,
            remote_id: format!("m{n}"),
            provider_thread: None,
            folders: vec!["INBOX".into()],
            flags: Flags::default(),
            received: Some(at),
            headers: format!("{headers}\r\n").into_bytes(),
            snippet: format!("The gate moved to B{n}."),
            size: whole.len() as u64,
        })
    }

    /// The Message on the server.
    pub fn remote(&self, remote_id: &str) -> Option<Remote> {
        self.script().server.get(remote_id).cloned()
    }

    /// Every Message on the server with its Folders: `"m1: INBOX, Travel"`.
    pub fn listing(&self) -> Vec<String> {
        let server = &self.script().server;
        let mut rows: Vec<String> = server
            .iter()
            .map(|(id, m)| row(id, m.folders.iter().map(String::as_str)))
            .collect();
        rows.sort();
        rows
    }

    /// A sync answer that reports the renames so far: the old id deleted, the new one new.
    pub fn rename_page(&self, cursor: &str) {
        let changes = self.script().rename_changes();
        self.page(changes, cursor, false);
    }

    /// A full sync answer: every Message on the server as new.
    pub fn full_page(&self, cursor: &str) {
        let changes = self.script().messages(|_| true);
        self.page(changes, cursor, false);
    }

    pub fn calls(&self, name: &str) -> Vec<Instant> {
        self.script()
            .calls
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, t)| *t)
            .collect()
    }

    /// Every IMAP-style id on the server changes (a new UIDVALIDITY).
    pub fn renumber(&self) {
        let mut s = self.script();
        let old = std::mem::take(&mut s.server);
        for (id, m) in old {
            s.server.insert(format!("{id}-v2"), m);
        }
    }

    /// One request that does the changes of all these Messages, or of none.
    async fn request(&self, actions: &[Action]) -> Result<Vec<Applied>> {
        let delay = self.call("apply_all")?.apply_delay;
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        let (applied, lost, delay) = {
            let mut s = self.script();
            s.apply_answers.pop_front().unwrap_or(Ok(()))?;
            let bad = actions.iter().find_map(|a| s.apply_errors.get(target(a)));
            if let Some(error) = bad {
                return Err(error.clone());
            }
            let mailbox_uids = matches!(s.ids, Ids::Copyuid | Ids::Unknown);
            let gone = |a: &Action| {
                let refused = match a {
                    Action::SetFlags { .. } => true,
                    Action::Move { .. } | Action::Trash { .. } => !mailbox_uids,
                    Action::Delete { .. } => false,
                };
                refused && !s.server.contains_key(target(a))
            };
            if actions.iter().any(gone) {
                return Err(Error::NotFound("no such message".into()));
            }
            let mut applied = Vec::with_capacity(actions.len());
            for action in actions {
                applied.push(s.act(action)?);
                s.applied.push(action.clone());
            }
            (
                applied,
                std::mem::take(&mut s.lose_next_answer),
                s.answer_delay,
            )
        };
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        if lost {
            return Err(Error::Offline("connection lost".into()));
        }
        Ok(applied)
    }

    fn call(&self, name: &'static str) -> Result<MutexGuard<'_, Script>> {
        let mut s = self.script();
        s.calls.push((name, Instant::now()));
        if let Some(before) = s.before.take_if(|before| before.call == name) {
            (before.change)(&mut s);
        }
        match &s.down {
            Some(e) => Err(e.clone()),
            None => Ok(s),
        }
    }
}

impl Script {
    /// The Messages of the server for which `wanted` is true, as new.
    fn messages(&self, wanted: impl Fn(&Remote) -> bool) -> Vec<Change> {
        let server = self.server.iter().filter(|(_, m)| wanted(m));
        server.map(|(id, m)| m.as_new(id)).collect()
    }

    /// The renames so far as changes (old id deleted, new id new), as an IMAP server reports a
    /// move in its next sync.
    fn rename_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.renames)
            .into_iter()
            .flat_map(|(old, new)| {
                let moved = self.server.get(&new).map(|m| m.as_new(&new));
                [Some(Change::Deleted { remote_id: old }), moved]
            })
            .flatten()
            .collect()
    }

    fn trash(&mut self, folder: &str) -> Result<Option<RemoteFolder>> {
        new_folder::deletable(&self.folders, folder)?;
        if self.labels {
            let all = self.folders.clone();
            self.folders
                .retain(|f| !new_folder::is_inside(&all, &f.remote_id, folder));
            return Ok(None);
        }
        let trash = self
            .folders
            .iter()
            .find(|f| f.role == Some(FolderRole::Trash));
        let trash = trash.expect("the fake has a Trash").remote_id.clone();
        let near = |f: &&RemoteFolder| f.parent.as_ref() == Some(&trash) && f.remote_id != folder;
        let names: Vec<String> = (self.folders.iter().filter(near))
            .map(|f| f.name.clone())
            .collect();
        let found = self.folders.iter_mut().find(|f| f.remote_id == folder);
        let found = found.expect("`deletable` found it");
        if names.contains(&found.name) {
            found.name.push_str(" 2");
        }
        found.parent = Some(trash);
        Ok(Some(found.clone()))
    }

    fn remove_folder(&mut self, folder: &str) -> Result<()> {
        if self.folders.iter().all(|f| f.remote_id != folder) {
            return Ok(());
        }
        new_folder::deletable(&self.folders, folder)?;
        let child = |f: &RemoteFolder| f.parent.as_deref() == Some(folder);
        let holds = |m: &Remote| m.folders.iter().any(|f| f == folder);
        if self.folders.iter().any(child) || self.server.values().any(holds) {
            return Err(new_folder::not_empty());
        }
        self.folders.retain(|f| f.remote_id != folder);
        Ok(())
    }

    fn note_history(&mut self) {
        if let Some(history) = &mut self.history {
            history.note(&self.server);
        }
    }

    /// Does the action on the server Message, as an IMAP or Gmail server would.
    pub fn act(&mut self, action: &Action) -> Result<Applied> {
        self.note_history();
        let id = match action {
            Action::SetFlags { remote_id, .. }
            | Action::Move { remote_id, .. }
            | Action::Trash { remote_id } => remote_id.clone(),
            Action::Delete { remote_id } => return Ok(self.delete(remote_id)),
        };
        let mailbox_uids = matches!(self.ids, Ids::Copyuid | Ids::Unknown);
        let mut m = match self.server.remove(&id) {
            Some(m) => m,
            None if mailbox_uids && !matches!(action, Action::SetFlags { .. }) => {
                return Ok(Applied::Unknown);
            }
            None => return Err(Error::NotFound("no such message".into())),
        };
        match action {
            Action::SetFlags { changes, .. } => {
                for (flag, change) in [
                    (&mut m.flags.seen, changes.seen),
                    (&mut m.flags.starred, changes.starred),
                    (&mut m.flags.answered, changes.answered),
                ] {
                    if let Some(on) = change {
                        *flag = on;
                    }
                }
            }
            Action::Move { add, remove, .. } => {
                m.folders.retain(|f| !remove.contains(f));
                for f in add {
                    if !m.folders.contains(f) {
                        m.folders.push(f.clone());
                    }
                }
            }
            Action::Trash { .. } => {
                let trash = self
                    .folders
                    .iter()
                    .find(|f| f.role == Some(FolderRole::Trash));
                let trash = trash.map(|f| f.remote_id.clone());
                if self.trash_keeps_labels {
                    m.folders
                        .retain(|f| f != "INBOX" && Some(f) != trash.as_ref());
                } else {
                    m.folders.clear();
                }
                m.folders.extend(trash);
            }
            Action::Delete { .. } => unreachable!("answered above"),
        }
        let renamed = !matches!(action, Action::SetFlags { .. })
            && matches!(self.ids, Ids::Copyuid | Ids::Unknown);
        let new_id = if renamed {
            self.next_uid += 1;
            format!("u{}", self.next_uid)
        } else {
            id.clone()
        };
        self.server.insert(new_id.clone(), m);
        if renamed {
            self.renames.push((id, new_id.clone()));
        }
        Ok(match self.ids {
            _ if matches!(action, Action::SetFlags { .. }) => Applied::Unchanged,
            Ids::Stable => Applied::Unchanged,
            Ids::Copyuid => Applied::Renamed(new_id),
            Ids::Silent | Ids::Unknown => Applied::Unknown,
        })
    }

    fn is_bin(&self, folder: &str) -> bool {
        self.folders.iter().any(|known| {
            known.remote_id == folder
                && matches!(known.role, Some(FolderRole::Trash | FolderRole::Spam))
        })
    }

    fn is_deleted(&self, m: &Remote) -> bool {
        m.folders.iter().any(|f| self.is_bin(f))
    }

    /// `Action::Delete`: only what is in the trash, in Spam or in one Folder inside the trash now.
    fn delete(&mut self, id: &str) -> Applied {
        let Some(mut m) = self.server.get(id).cloned() else {
            return match self.ids {
                Ids::Copyuid | Ids::Unknown => Applied::Unknown,
                Ids::Stable | Ids::Silent => Applied::Gone,
            };
        };
        let bins = Bins::of(&self.folders);
        let leaves = bins.leaves(m.folders.iter().map(String::as_str));
        if leaves.is_empty() {
            return Applied::Unchanged;
        }
        let leaves: Vec<String> = leaves.into_iter().map(str::to_owned).collect();
        m.folders.retain(|f| !leaves.contains(f));
        if self.labels || m.folders.is_empty() {
            self.server.remove(id);
            return Applied::Gone;
        }
        self.server.insert(id.to_string(), m);
        Applied::Unchanged
    }
}

impl MailSource for Fake {
    fn connect(&self) -> BoxFuture<'_, Result<MailCapabilities>> {
        let r = self.call("connect").map(|s| MailCapabilities {
            moves: true,
            object_ids: matches!(s.ids, Ids::Stable | Ids::Silent),
            delta: if s.full_diff {
                DeltaKind::FullDiff
            } else if s.imap {
                DeltaKind::Qresync
            } else {
                DeltaKind::History
            },
            push: if !s.folder_push.is_empty() && s.push_stream {
                PushKind::EventSource
            } else if !s.folder_push.is_empty() {
                PushKind::Idle { many: s.push_many }
            } else {
                PushKind::None
            },
            server_search: true,
            draft_mirror: !s.no_draft_mirror,
            body_on_demand: true,
            hide_folder: true,
            create_folder: true,
        });
        Box::pin(std::future::ready(r))
    }

    fn folders(&self) -> BoxFuture<'_, Result<Vec<RemoteFolder>>> {
        let r = self.call("folders").map(|mut s| {
            let mut folders = s.folders.clone();
            if s.late_lists > 0 {
                s.late_lists -= 1;
                folders.retain(|f| !f.remote_id.starts_with("made:"));
            }
            (folders, s.panic_on_folders, s.folders_delay)
        });
        Box::pin(async move {
            let (folders, panic, delay) = r?;
            assert!(!panic, "the fake source fails on purpose");
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            Ok(folders)
        })
    }

    fn set_hidden<'a>(&'a self, folder: &'a str, hidden: bool) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let delay = self.call("set_hidden")?.apply_delay;
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let (lost, delay) = {
                let mut s = self.script();
                s.hides.push((folder.to_owned(), hidden));
                s.hide_answers.pop_front().unwrap_or(Ok(()))?;
                let cut = s.cut_hide.take();
                let changed = cut.clone().unwrap_or_else(|| vec![folder.to_owned()]);
                let mut found = false;
                for f in &mut s.folders {
                    if changed.contains(&f.remote_id) {
                        f.hidden = hidden;
                        found = true;
                    }
                }
                if !found && cut.is_none() {
                    return Err(Error::NotFound("unknown folder".into()));
                }
                let lost = std::mem::take(&mut s.lose_next_answer);
                (lost || cut.is_some(), s.answer_delay)
            };
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            if lost {
                return Err(Error::Offline("connection lost".into()));
            }
            Ok(())
        })
    }

    fn create_folder<'a>(
        &'a self,
        parent: Option<&'a str>,
        name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteFolder>> {
        Box::pin(async move {
            let delay = self.call("create_folder")?.apply_delay;
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let mut s = self.script();
            s.creates.push((parent.map(str::to_owned), name.to_owned()));
            s.create_answers.pop_front().unwrap_or(Ok(()))?;
            let made = RemoteFolder {
                parent: parent.map(str::to_owned),
                ..folder(&format!("made:{}", s.creates.len()), name, None)
            };
            s.folders.push(made.clone());
            Ok(made)
        })
    }

    fn rename_folder<'a>(
        &'a self,
        folder: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteFolder>> {
        Box::pin(async move {
            let delay = self.call("rename_folder")?.apply_delay;
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let mut s = self.script();
            s.folder_renames.push((folder.to_owned(), name.to_owned()));
            let done = s.rename_answers.pop_front().unwrap_or(Ok(true))?;
            let found = s.folders.iter_mut().find(|f| f.remote_id == folder);
            let found = found.ok_or_else(|| Error::NotFound("unknown folder".into()))?;
            if done {
                found.name = name.to_owned();
            }
            Ok(found.clone())
        })
    }

    fn move_folder<'a>(
        &'a self,
        folder: &'a str,
        parent: Option<&'a str>,
    ) -> BoxFuture<'a, Result<RemoteFolder>> {
        Box::pin(async move {
            let delay = self.call("move_folder")?.apply_delay;
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let (moved, lost, delay) = {
                let mut s = self.script();
                let place = parent.map(str::to_owned);
                s.folder_moves.push((folder.to_owned(), place.clone()));
                s.move_answers.pop_front().unwrap_or(Ok(()))?;
                new_folder::movable(&s.folders, folder, parent)?;
                let found = s.folders.iter_mut().find(|f| f.remote_id == folder);
                let found = found.expect("`movable` found it");
                found.parent = place;
                let moved = found.clone();
                (
                    moved,
                    std::mem::take(&mut s.lose_next_answer),
                    s.answer_delay,
                )
            };
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            if lost {
                return Err(Error::Offline("connection lost".into()));
            }
            Ok(moved)
        })
    }

    fn trash_folder<'a>(&'a self, folder: &'a str) -> BoxFuture<'a, Result<Option<RemoteFolder>>> {
        Box::pin(async move {
            let delay = self.call("trash_folder")?.apply_delay;
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let (trashed, lost, delay) = {
                let mut s = self.script();
                s.trashed.push(folder.to_owned());
                if let Some(Err(refusal)) = s.trash_answers.pop_front() {
                    let cut = std::mem::take(&mut s.cut_trash);
                    s.folders.retain(|f| !cut.contains(&f.remote_id));
                    return Err(refusal);
                }
                let trashed = s.trash(folder)?;
                (
                    trashed,
                    std::mem::take(&mut s.lose_next_answer),
                    s.answer_delay,
                )
            };
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            if lost {
                return Err(Error::Offline("connection lost".into()));
            }
            Ok(trashed)
        })
    }

    fn search<'a>(
        &'a self,
        query: &'a Query,
        limit: usize,
        _cursor: Option<&'a SyncCursor>,
        stored: &'a dyn hyperbox_core::contract::source::StoredMessages,
    ) -> BoxFuture<'a, Result<SearchPage>> {
        Box::pin(async move {
            let (mut messages, more) = {
                let mut script = self.call("search")?;
                script.searches.push(query.clone());
                (
                    script
                        .search_page
                        .iter()
                        .take(limit)
                        .cloned()
                        .collect::<Vec<_>>(),
                    script.search_page.len() > limit,
                )
            };
            let remote_ids = messages
                .iter()
                .map(|m| m.remote_id.clone())
                .collect::<Vec<_>>();
            let known = stored.existing(&remote_ids).await?;
            messages.retain(|m| !known.contains(&m.remote_id));
            self.script()
                .search_headers
                .extend(messages.iter().map(|m| m.remote_id.clone()));
            Ok(SearchPage {
                remote_ids,
                messages,
                more,
                identity_state: None,
            })
        })
    }

    fn sync<'a>(
        &'a self,
        since: Option<&'a SyncCursor>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Changes>> {
        Box::pin(async move {
            let delay = self.script().sync_delay;
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let way = {
                let mut s = self.script();
                let history = s.history.as_mut().map(|h| (h.way(), h.way()));
                history.filter(|_| s.sync_now.is_none())
            };
            if let Some((there, back)) = way {
                tokio::time::sleep(there).await;
                let answer = {
                    let mut s = self.call("sync")?;
                    let s = &mut *s;
                    let history = s.history.as_mut().expect("a history");
                    history.answer(&s.server, since)
                };
                tokio::time::sleep(back).await;
                return answer;
            }
            let mut s = self.call("sync")?;
            s.sync_cursors.push(since.cloned());
            if let Some(i) = s.by_cursor.iter().position(|(c, _)| Some(c) == since) {
                return Ok(s.by_cursor.remove(i).1);
            }
            if let Some(wanted) = s.sync_now.take() {
                let moved = s.rename_changes();
                let messages = s.messages(wanted).into_iter();
                let others = messages.filter(|m| !moved.contains(m));
                return Ok(Changes {
                    changes: moved.iter().cloned().chain(others).collect(),
                    cursor: since.cloned().unwrap_or(SyncCursor("now".into())),
                    more: false,
                    unopened: Vec::new(),
                });
            }
            // With no scripted answer, the server reports its moves (and nothing else).
            s.pages.pop_front().unwrap_or_else(|| {
                Ok(Changes {
                    changes: s.rename_changes(),
                    cursor: since.cloned().unwrap_or(SyncCursor("empty".into())),
                    more: false,
                    unopened: Vec::new(),
                })
            })
        })
    }

    fn attachment<'a>(
        &'a self,
        remote_id: &'a str,
        part: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        let r = self.call("attachment").and_then(|s| {
            s.files
                .get(&(remote_id.to_string(), part.to_string()))
                .cloned()
                .ok_or_else(|| Error::NotFound("attachment".into()))
        });
        Box::pin(std::future::ready(r))
    }

    fn fetch_attachment<'a>(
        &'a self,
        remote_id: &'a str,
        part: &'a str,
        priority: Priority,
        progress: &'a Progress,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            let (bytes, step, cut, stall) = {
                let mut s = self.call("fetch_attachment")?;
                if s.file_busy && priority == Priority::Background {
                    return Ok(None);
                }
                s.file_priorities.push(priority);
                let bytes = s
                    .files
                    .get(&(remote_id.to_string(), part.to_string()))
                    .cloned()
                    .ok_or_else(|| Error::NotFound("attachment".into()))?;
                (bytes, s.file_step, s.file_cut.clone(), s.file_stall)
            };
            let total = bytes.len() as u64;
            for quarter in 1..=4u64 {
                tokio::time::sleep(step).await;
                progress(total * quarter / 4, total);
                if quarter == 2 {
                    if let Some(e) = cut {
                        return Err(e);
                    }
                    if stall {
                        std::future::pending::<()>().await;
                    }
                }
            }
            Ok(Some(bytes))
        })
    }

    fn body<'a>(&'a self, remote_id: &'a str) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            let delay = {
                let mut s = self.script();
                s.body_started.push(remote_id.to_owned());
                s.body_delay
            };
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let mut s = self.call("body")?;
            s.body_ids.push(remote_id.to_string());
            if let Some(e) = s.body_down.as_ref().or(s.body_errors.get(remote_id)) {
                return Err(e.clone());
            }
            s.bodies
                .get(remote_id)
                .cloned()
                .ok_or_else(|| Error::NotFound("no such message".into()))
        })
    }

    fn prefetch_body<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            let busy_until = self.call("prefetch")?.prefetch_busy_until;
            if let Some(until) = busy_until {
                tokio::time::sleep_until(until).await;
            }
            self.body(id).await
        })
    }

    fn try_prefetch_body<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            let busy_until = self.call("prefetch")?.prefetch_busy_until;
            if busy_until.is_some_and(|until| until > Instant::now()) {
                return Ok(None);
            }
            self.body(id).await.map(Some)
        })
    }

    fn sync_total(&self) -> BoxFuture<'_, Result<Option<u64>>> {
        let r = self.call("sync_total").map(|s| s.total);
        Box::pin(async move { r })
    }

    fn sync_window(&self) -> Option<u32> {
        self.script().window
    }

    fn recheck_members<'a>(&'a self, ids: &'a [String]) -> BoxFuture<'a, Result<Vec<Change>>> {
        Box::pin(async move {
            let (delay, way) = {
                let mut s = self.script();
                s.rechecks.push(ids.to_vec());
                let way = s.history.as_mut().map(|h| (h.way(), h.way()));
                (s.recheck_delay, way)
            };
            if let Some((there, back)) = way {
                tokio::time::sleep(there).await;
                let now = |s: &Script| {
                    let now = |id: &String| match s.server.get(id) {
                        Some(m) => m.as_new(id),
                        None => Change::Deleted {
                            remote_id: id.clone(),
                        },
                    };
                    ids.iter().map(now).collect()
                };
                let answer = self.call("recheck").map(|s| now(&s));
                tokio::time::sleep(back).await;
                return answer;
            }
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            let mut s = self.script();
            match s.recheck_errors.pop_front() {
                Some(error) => Err(error),
                None => Ok(std::mem::take(&mut s.rechecked_changes)),
            }
        })
    }

    fn watch<'a>(
        &'a self,
        folders: &'a [String],
        changed: &'a (dyn Fn(&str) + Send + Sync),
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let pushes: Vec<(String, Arc<tokio::sync::Notify>)> = {
                let mut s = self.script();
                if s.folder_push.is_empty() {
                    return Ok(());
                }
                s.watched.push(folders.to_vec());
                let room = if s.push_many { folders.len() } else { 1 };
                (folders.iter().take(room))
                    .filter_map(|f| s.folder_push.get(f).map(|n| (f.clone(), n.clone())))
                    .collect()
            };
            loop {
                let mut waits: Vec<_> = pushes
                    .iter()
                    .map(|(folder, push)| (folder, Box::pin(push.notified())))
                    .collect();
                let folder = std::future::poll_fn(|cx| {
                    for (folder, wait) in &mut waits {
                        if wait.as_mut().poll(cx).is_ready() {
                            return std::task::Poll::Ready(*folder);
                        }
                    }
                    std::task::Poll::Pending
                })
                .await;
                changed(folder);
            }
        })
    }

    fn refresh(&self) {
        self.script().refreshes += 1;
    }

    fn folder_page<'a>(
        &'a self,
        folder: &'a str,
        from: Option<&'a SyncCursor>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Changes>> {
        Box::pin(async move {
            let mut script = self.call("folder_page")?;
            script.folder_reads.push((folder.to_owned(), from.cloned()));
            if let Some(page) = script.folder_pages.pop_front() {
                return page;
            }
            let at: usize = from.map_or(0, |c| c.0.parse().expect("a cursor of this fake"));
            let mail: Vec<(&String, &Remote)> = (script.server.iter())
                .filter(|(_, m)| m.folders.iter().any(|f| f == folder))
                .collect();
            let page = mail.iter().skip(at).take(limit).map(|(id, m)| m.as_new(id));
            Ok(Changes {
                changes: page.collect(),
                cursor: SyncCursor((at + limit).to_string()),
                more: at + limit < mail.len(),
                unopened: Vec::new(),
            })
        })
    }

    fn delete_folder<'a>(&'a self, folder: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let delay = self.call("delete_folder")?.apply_delay;
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let mut s = self.script();
            s.removals.push(folder.to_owned());
            s.removal_answers.pop_front().unwrap_or(Ok(()))?;
            s.remove_folder(folder)?;
            if std::mem::take(&mut s.lose_next_answer) {
                return Err(Error::Offline("connection lost".into()));
            }
            Ok(())
        })
    }

    fn folder_ids<'a>(
        &'a self,
        folder: &'a str,
        unread_only: bool,
    ) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            let (listed, delay) = {
                let mut s = self.call("folder_ids")?;
                s.lists.push((folder.to_owned(), unread_only));
                if let Some(error) = s.list_errors.pop_front() {
                    return Err(error);
                }
                let hidden =
                    |m: &Remote| s.trash_keeps_labels && !s.is_bin(folder) && s.is_deleted(m);
                let stars = s
                    .folders
                    .iter()
                    .any(|f| f.remote_id == folder && f.role == Some(FolderRole::Starred));
                let mail = s.server.iter().filter(|(_, m)| {
                    let on = m.folders.iter().any(|f| f == folder) || (stars && m.flags.starred);
                    let there = on && !hidden(m);
                    there && !(unread_only && m.flags.seen)
                });
                let ids = mail.map(|(id, _)| id.clone()).collect();
                (ids, s.list_delay)
            };
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            Ok(listed)
        })
    }

    fn older<'a>(
        &'a self,
        from: Option<&'a SyncCursor>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Changes>> {
        let r = self.call("older").and_then(|mut s| {
            s.older_cursors.push(from.cloned());
            s.older_pages.pop_front().unwrap_or_else(|| {
                Ok(Changes {
                    changes: Vec::new(),
                    cursor: SyncCursor("older-end".into()),
                    more: false,
                    unopened: Vec::new(),
                })
            })
        });
        Box::pin(async move { r })
    }

    fn apply<'a>(&'a self, action: &'a Action) -> BoxFuture<'a, Result<Applied>> {
        Box::pin(async move {
            let delay = self.call("apply")?.apply_delay;
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            let (applied, lost, delay) = {
                let mut s = self.script();
                s.apply_answers.pop_front().unwrap_or(Ok(()))?;
                if let Some(error) = s.apply_errors.get(target(action)) {
                    return Err(error.clone());
                }
                let applied = s.act(action)?;
                s.applied.push(action.clone());
                (
                    applied,
                    std::mem::take(&mut s.lose_next_answer),
                    s.answer_delay,
                )
            };
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            if lost {
                return Err(Error::Offline("connection lost".into()));
            }
            Ok(applied)
        })
    }

    fn apply_all<'a>(
        &'a self,
        actions: &'a [Action],
        priority: Priority,
    ) -> BoxFuture<'a, Vec<Result<Applied>>> {
        Box::pin(async move {
            let (groups, short) = {
                let mut s = self.script();
                s.group_sizes.push((actions.len(), priority));
                let messages: HashSet<&str> = actions.iter().map(target).collect();
                assert_eq!(
                    messages.len(),
                    actions.len(),
                    "one message twice in a group"
                );
                (s.groups, s.short_answer.take())
            };
            let mut results = if groups {
                split(actions, |part| self.request(part)).await
            } else {
                one_by_one(self, actions).await
            };
            results.truncate(short.unwrap_or(actions.len()));
            results
        })
    }

    fn mirror_draft<'a>(
        &'a self,
        draft: &'a hyperbox_core::contract::source::DraftMirror,
        raw: Option<&'a [u8]>,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let (refused, hold) = {
                let script = self.call("mirror")?;
                (script.no_draft_mirror, script.mirror_hold.clone())
            };
            if refused {
                return Err(Error::Rejected(
                    "Draft sync is unavailable for this account.".into(),
                ));
            }
            if let Some(hold) = hold {
                hold.notified().await;
            }
            let mut script = self.script();
            script.mirror_answers.pop_front().unwrap_or(Ok(()))?;
            script
                .mirrored
                .push((draft.revision(), raw.map(ToOwned::to_owned)));
            Ok(Some(format!("remote-{}", draft.revision())))
        })
    }
    fn append<'a>(
        &'a self,
        folder: &'a str,
        raw: &'a [u8],
        flags: Flags,
    ) -> BoxFuture<'a, Result<()>> {
        let r = self.call("append").and_then(|mut s| {
            let answer = s.append_answers.pop_front().unwrap_or(Ok(()));
            if answer.is_ok() {
                s.appended.push((folder.to_string(), raw.to_vec(), flags));
            }
            answer
        });
        Box::pin(async move { r })
    }
}

/// The Message of an action.
pub fn target(action: &Action) -> &str {
    let (Action::SetFlags { remote_id, .. }
    | Action::Move { remote_id, .. }
    | Action::Trash { remote_id }
    | Action::Delete { remote_id }) = action;
    remote_id
}

impl MailSubmission for Fake {
    fn send<'a>(
        &'a self,
        raw: &'a [u8],
        thread: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SentCopy>> {
        let r = self.call("send").map(|mut s| {
            let answer = s
                .send_answers
                .pop_front()
                .unwrap_or(Ok(if s.send_keeps_copy {
                    SentCopy::ServerKept(Some("sent-copy".into()))
                } else {
                    SentCopy::AppendNeeded
                }));
            if answer.is_ok() {
                s.sent.push((raw.to_vec(), thread.map(str::to_string)));
            }
            (answer, s.send_delay)
        });
        Box::pin(async move {
            let (answer, delay) = r?;
            if let Some(d) = delay {
                tokio::time::sleep(d).await;
            }
            answer
        })
    }
}

/// One line of a listing: the Message and its Folders in order.
pub(crate) fn row<'a>(remote_id: &str, folders: impl Iterator<Item = &'a str>) -> String {
    let mut on: Vec<&str> = folders.collect();
    on.sort();
    format!("{remote_id}: {}", on.join(", "))
}

pub fn folder(remote_id: &str, name: &str, role: Option<FolderRole>) -> RemoteFolder {
    RemoteFolder::new(remote_id, name, role)
}

pub fn gmail_folders() -> Vec<RemoteFolder> {
    vec![
        folder("INBOX", "Inbox", Some(FolderRole::Inbox)),
        folder("SENT", "Sent", Some(FolderRole::Sent)),
        folder("TRASH", "Trash", Some(FolderRole::Trash)),
        folder("Label_1", "Travel", None),
    ]
}

pub fn imap_folders() -> Vec<RemoteFolder> {
    vec![
        folder("INBOX", "Inbox", Some(FolderRole::Inbox)),
        folder("Sent", "Sent", Some(FolderRole::Sent)),
        folder("Trash", "Trash", Some(FolderRole::Trash)),
        folder("Archive", "Archive", Some(FolderRole::Archive)),
        folder("Travel", "Travel", None),
    ]
}

/// A small personal message. `n` makes the Message-ID and the subject.
pub fn raw(n: u32) -> Vec<u8> {
    format!(
        "From: Lina Haddad <lina@example.com>\r\n\
         To: Omar Nasser <omar@example.org>\r\n\
         Subject: Gate change {n}\r\n\
         Date: Mon, 09 Nov 2026 09:{:02}:00 +0000\r\n\
         Message-ID: <msg-{n}@mail.example.com>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         The gate moved to B{n}.\r\n",
        n % 60
    )
    .into_bytes()
}

/// A reply from Omar to message `parent`, as his Sent copy.
pub fn reply_raw(n: u32, parent: u32) -> Vec<u8> {
    format!(
        "From: Omar Nasser <omar@example.org>\r\n\
         To: Lina Haddad <lina@example.com>\r\n\
         Subject: Re: Gate change {parent}\r\n\
         Date: Mon, 09 Nov 2026 10:{:02}:00 +0000\r\n\
         Message-ID: <msg-{n}@mail.example.org>\r\n\
         In-Reply-To: <msg-{parent}@mail.example.com>\r\n\
         References: <msg-{parent}@mail.example.com>\r\n\
         \r\n\
         Thanks.\r\n",
        n % 60
    )
    .into_bytes()
}

/// `Change::New` for message `n` with remote id `m<n>`.
pub fn new(n: u32, folders: &[&str], flags: Flags, thread: Option<&str>) -> Change {
    Change::New(RemoteMessage {
        remote_id: format!("m{n}"),
        provider_thread: thread.map(str::to_string),
        folders: folders.iter().map(|f| f.to_string()).collect(),
        flags,
        received: None,
        raw: raw(n),
    })
}

pub fn inbox(n: u32) -> Change {
    new(n, &["INBOX"], Flags::default(), None)
}
