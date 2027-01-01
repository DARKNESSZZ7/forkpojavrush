//! The demo mail source: the approved demo Accounts and threads
//! (`hyperbox_core::demo`, `fixtures/demo.json`) as a [`MailSource`] that serves RFC 5322 mail.
//! The app, its tests and the design captures run the whole pipeline (sync → MIME → store → UI)
//! with it and no real account. No network: everything is in memory.
//!
//! The mail is fixed in time: the newest row is at 09:41 on [`DEMO_NOW`]'s day, and a row that
//! shows a weekday is in the week before it. Each [`DemoSource`] serves one Account.

mod mail;

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use hyperbox_core::contract::model::{
    Account, AccountId, CredentialRef, Flags, FolderRole, GrantId, MailBackend, MailSemantics,
    ProfileId, ServiceConfig, SubmitBackend, Timestamp,
};
use hyperbox_core::contract::source::{
    Action, Applied, Change, Changes, DeltaKind, FolderRights, MailCapabilities, MailSource,
    MailSubmission, PushKind, RemoteFolder, RemoteMessage, SentCopy, SyncCursor,
};
use hyperbox_core::contract::{BoxFuture, Error, Result};
use hyperbox_core::demo::demo;
use hyperbox_core::{folder_path, new_folder};

use mail::DemoMessage;
pub use mail::{CONTRACT, LONG_THREAD, LONG_THREAD_LIST, QUOTED_IMAGES};

/// The "now" of the demo: 2026-11-10T10:00:00Z, a Tuesday. Tests and captures format the demo
/// dates against it.
pub const DEMO_NOW: Timestamp = 1_794_304_800;

/// The three demo Accounts of `demo.json` (tone, name, address), all Gmail, with
/// `settings: {"demo": true}`. Their ids are 0: the store gives the ids.
pub fn demo_accounts() -> Vec<Account> {
    demo().accounts.into_iter().map(account).collect()
}

fn account(a: hyperbox_core::mail::Account) -> Account {
    let mail = CredentialRef::OAuth {
        grant: GrantId::Mail,
    };
    Account {
        id: AccountId(0),
        address: a.address,
        name: a.name,
        tone: a.tone,
        profile: ProfileId::Google,
        identities: Vec::new(),
        mail: ServiceConfig::new(MailBackend::GmailRest, mail.clone()),
        submit: ServiceConfig::new(SubmitBackend::GmailRest, mail),
        calendar: None,
        semantics: MailSemantics::gmail(),
        settings: serde_json::json!({ "demo": true }),
    }
}

/// What the app asked a [`DemoSource`] to do, for tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recorded {
    pub actions: Vec<Action>,
    /// Current server draft copies, by their Message-ID.
    pub drafts: HashMap<String, Vec<u8>>,
    /// Each sent message and its provider thread.
    pub sent: Vec<(Vec<u8>, Option<String>)>,
    /// Each appended message: Folder, bytes and flags.
    pub appended: Vec<(String, Vec<u8>, Flags)>,
    /// The hidden Folders.
    pub hidden: HashSet<String>,
    /// The Folders that the person made.
    pub made: Vec<RemoteFolder>,
    /// The Folders with a new name.
    pub renamed: HashMap<String, String>,
    /// The Folders in another place, and that place: a Folder, or the top.
    pub moved: HashMap<String, Option<String>>,
    /// The deleted Folders.
    pub deleted: HashSet<String>,
    /// The Messages deleted for good.
    pub gone: HashSet<String>,
}

/// The demo server of one Account: its Folders and its mail, newest first.
pub struct DemoSource {
    mail: Mutex<Vec<DemoMessage>>,
    folders: Vec<RemoteFolder>,
    recorded: Mutex<Recorded>,
}

const SPAM: &str = "SPAM";

/// The Folders of the demo Account with `tone`, as the Gmail source lists labels: the system
/// labels, and the user labels of the sidebar artboards (Main). The first Account also
/// has Gmail's inbox categories.
fn folders(tone: u8) -> Vec<RemoteFolder> {
    let system = |remote_id: &str, name: &str, role| RemoteFolder {
        rights: FolderRights {
            add_mail: !matches!(role, Some(FolderRole::Sent | FolderRole::Drafts)),
            add_folder: false,
            rename: false,
            delete: false,
            ..FolderRights::all()
        },
        ..RemoteFolder::new(remote_id, name, role)
    };
    let user = |remote_id: &str, name: &str| RemoteFolder::new(remote_id, name, None);
    let mut list = vec![
        system(mail::INBOX, "Inbox", Some(FolderRole::Inbox)),
        system(mail::SENT, "Sent", Some(FolderRole::Sent)),
        system(mail::DRAFTS, "Drafts", Some(FolderRole::Drafts)),
        system(mail::TRASH, "Trash", Some(FolderRole::Trash)),
        system(SPAM, "Spam", Some(FolderRole::Spam)),
        system(mail::STARRED, "Starred", Some(FolderRole::Starred)),
        system("IMPORTANT", "Important", Some(FolderRole::Important)),
        user(mail::TRAVEL, "Travel"),
    ];
    match tone {
        1 => list.extend([
            system("CATEGORY_PROMOTIONS", "Promotions", None),
            system("CATEGORY_SOCIAL", "Social", None),
            system("CATEGORY_UPDATES", "Updates", None),
            system("CATEGORY_FORUMS", "Forums", None),
            user("Label_2", "Legal"),
            user("Label_3", "Receipts"),
            user("Label_4", "Travel/2026"),
        ]),
        3 => list.extend([
            user("Label_2", "Clients"),
            user("Label_3", "Clients/North"),
            user("Label_4", "Invoices"),
            user(mail::CONTRACTS, "Clients/North/Contracts"),
            user("Label_6", "Clients/North/Contracts/Renewals"),
            user("Label_7", "Clients/North/Contracts/Renewals/Q1"),
            user("Label_8", "Clients/North/Contracts/Renewals/Q1/Signed"),
            // As a mailbox that an IMAP server keeps only for the ones inside.
            RemoteFolder {
                holds_mail: false,
                ..user("Label_9", "Projects")
            },
            user("Label_10", "Projects/Website"),
            user("Label_11", "Clients/North/2026"),
            user("Label_12", "Invoices/2026"),
        ]),
        _ => {}
    }
    folder_path::nest(
        list.iter_mut()
            .filter(|f| f.remote_id.starts_with("Label_")),
    );
    list
}

/// The folders and labels of [`DemoSource::bridge`], with the label of the third demo Account
/// whose mail each one has.
const BRIDGE: [(&str, Option<&str>); 9] = [
    ("Folders/Clients", None),
    ("Folders/Clients/North", Some(mail::CONTRACTS)),
    ("Folders/Receipts", None),
    ("Labels/Invoices", None),
    ("Labels/Launch", Some("Label_11")),
    ("Labels/Legal", Some("Label_3")),
    ("Labels/Team", Some("Label_12")),
    ("Labels/Travel", Some(mail::TRAVEL)),
    ("Archive", None),
];

fn bridge_folders() -> Vec<RemoteFolder> {
    let mut list = folders(0);
    list.retain(|f| {
        !matches!(
            f.role,
            None | Some(FolderRole::Starred | FolderRole::Important)
        )
    });
    let parents = ["Folders", "Labels"].map(|name| RemoteFolder {
        holds_mail: false,
        ..RemoteFolder::new(name, name, None)
    });
    let from = list.len();
    list.extend(parents);
    list.extend(BRIDGE.iter().map(|(path, _)| {
        let role = (*path == "Archive").then_some(FolderRole::Archive);
        RemoteFolder::new(*path, *path, role)
    }));
    folder_path::nest(&mut list[from..]);
    // Bridge takes a new folder in no other place.
    for f in &mut list {
        f.rights.add_folder = f.remote_id.starts_with("Folders");
    }
    list
}

impl DemoSource {
    /// The source of the demo Account with `tone` (1 … 3). Panics for another tone: the demo
    /// has no such Account.
    pub fn new(tone: u8) -> Self {
        let demo = demo();
        let owner = demo
            .account(tone)
            .unwrap_or_else(|| panic!("the demo has no Account with tone {tone}"))
            .address
            .clone();
        Self {
            mail: Mutex::new(mail::mail(&demo, tone, &owner)),
            folders: folders(tone),
            recorded: Mutex::new(Recorded::default()),
        }
    }

    /// The Account's demo mail and a sign-in code that came two minutes ago.
    pub fn with_code(tone: u8) -> Self {
        let owner = demo().account(tone).map(|a| a.address.clone());
        let mut source = Self::new(tone);
        let mail = source
            .mail
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        mail.insert(0, mail::code(&owner.unwrap_or_default()));
        source
    }

    /// The mail of the third Account as Proton Mail Bridge gives it: an email is in one folder,
    /// and also in the mailbox of each of its labels.
    pub fn bridge() -> Self {
        let mut source = Self::new(3);
        source.folders = bridge_folders();
        let mail = source
            .mail
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for m in mail {
            for folder in &mut m.folders {
                let path = BRIDGE.iter().find(|(_, was)| *was == Some(folder.as_str()));
                if let Some((path, _)) = path {
                    *folder = (*path).into();
                }
            }
            if m.folders.iter().all(|f| f.starts_with("Labels/")) {
                m.folders.insert(0, "Archive".into());
            }
        }
        source
    }

    /// The Account's demo mail `copies` times, for speed checks of long lists: copy 0 is the
    /// approved mail; each later copy has its own ids (remote, thread and Message-ID), so every
    /// copy is its own Thread. The quoted images thread is in copy 0 only: it makes no Inbox row,
    /// and a copy of its photo for each of 625 copies held 25 MB.
    pub fn repeated(tone: u8, copies: usize) -> Self {
        let one = Self::new(tone)
            .mail
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        let mut mail = Vec::with_capacity(one.len() * copies);
        for copy in 0..copies {
            for m in &one {
                if copy == 0 {
                    mail.push(m.clone());
                    continue;
                }
                if mail::quoted_images(m) {
                    continue;
                }
                let tag = format!("c{copy}");
                mail.push(DemoMessage {
                    remote_id: format!("{}-{tag}", m.remote_id),
                    provider_thread: format!("{}-{tag}", m.provider_thread),
                    raw: replace(&m.raw, b"demo-", format!("demo{tag}-").as_bytes()),
                    ..m.clone()
                });
            }
        }
        Self {
            mail: Mutex::new(mail),
            folders: folders(tone),
            recorded: Mutex::new(Recorded::default()),
        }
    }

    /// The Account's demo mail, with a copy of it in the Trash and one in Spam.
    pub fn discarded(tone: u8, copies: usize) -> Self {
        let mut source = Self::repeated(tone, copies);
        let mail = source
            .mail
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for m in mail {
            for (copy, folder) in [("-c1", mail::TRASH), ("-c2", SPAM)] {
                if m.remote_id.ends_with(copy) {
                    m.folders = vec![folder.into()];
                }
            }
        }
        source
    }

    /// A copy of what the app asked this source to do.
    pub fn recorded(&self) -> Recorded {
        self.record().clone()
    }

    /// The server's copies of the Messages sent so far, from the `from`th on, as a sync gives
    /// them: read, in Sent, in the thread of the Message they answer. A new Message starts a
    /// thread of its own, as at Gmail. This source's own sync never gives them: the demo's
    /// stages choose when they come.
    pub fn sent_copies(&self, from: usize) -> Vec<RemoteMessage> {
        (self.record().sent.iter().enumerate().skip(from))
            .map(|(n, (raw, thread))| {
                let remote_id = sent_id(n);
                RemoteMessage {
                    provider_thread: Some(thread.clone().unwrap_or_else(|| remote_id.clone())),
                    remote_id,
                    folders: vec![mail::SENT.into()],
                    flags: Flags {
                        seen: true,
                        ..Flags::default()
                    },
                    received: None,
                    raw: raw.clone(),
                }
            })
            .collect()
    }

    /// The server's copies of the drafts that Hyperbox keeps there now (`mirror_draft`), by
    /// Message-ID, as a sync gives them: read drafts in Drafts. With no provider thread, a draft
    /// joins the thread of the Message it answers by its References.
    pub fn draft_copies(&self) -> Vec<RemoteMessage> {
        let mut drafts: Vec<(String, Vec<u8>)> = self.record().drafts.clone().into_iter().collect();
        drafts.sort();
        (drafts.into_iter())
            .map(|(message_id, raw)| RemoteMessage {
                remote_id: format!("demo-draft-{message_id}"),
                provider_thread: None,
                folders: vec![mail::DRAFTS.into()],
                flags: Flags {
                    seen: true,
                    draft: true,
                    ..Flags::default()
                },
                received: None,
                raw,
            })
            .collect()
    }

    /// The bytes of the server's copy of a sent Message, by the id `send` gave it.
    fn sent_copy(&self, remote_id: &str) -> Option<Vec<u8>> {
        let n: usize = remote_id.strip_prefix(SENT_PREFIX)?.parse().ok()?;
        let record = self.record();
        record
            .sent
            .get(n.checked_sub(1)?)
            .map(|(raw, _)| raw.clone())
    }

    fn record(&self) -> MutexGuard<'_, Recorded> {
        self.recorded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Deletes a Message for good, when it is in the trash or Spam. Returns whether it is gone.
    fn delete(&self, remote_id: &str) -> bool {
        let stays = self.messages().iter().any(|m| {
            m.remote_id == remote_id && !m.folders.iter().any(|f| f == mail::TRASH || f == SPAM)
        });
        if !stays {
            self.record().gone.insert(remote_id.to_owned());
        }
        !stays
    }

    /// The ids of the Messages that are gone for good.
    pub fn deleted(&self) -> HashSet<String> {
        self.record().gone.clone()
    }

    fn messages(&self) -> MutexGuard<'_, Vec<DemoMessage>> {
        self.mail.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The changes after the first `start` Messages. The cursor counts the Messages served.
    fn page(&self, start: usize, limit: usize) -> Changes {
        let mail = self.messages();
        let end = start.saturating_add(limit.max(1)).min(mail.len());
        let gone = self.record().gone.clone();
        let changes = mail[start..end]
            .iter()
            .map(|m| match gone.contains(&m.remote_id) {
                true => Change::Deleted {
                    remote_id: m.remote_id.clone(),
                },
                false => remote_change(m),
            })
            .collect();
        Changes {
            changes,
            cursor: SyncCursor(format!("demo:{end}")),
            more: end < mail.len(),
            unopened: Vec::new(),
        }
    }

    /// The number of Messages served before `cursor`, when it is a cursor of this source.
    fn served(&self, cursor: &SyncCursor) -> Result<usize> {
        cursor
            .0
            .strip_prefix("demo:")
            .and_then(|n| n.parse().ok())
            .filter(|&n| n <= self.messages().len())
            .ok_or_else(|| Error::CursorExpired("not a demo cursor".into()))
    }
}

fn remote_change(m: &DemoMessage) -> Change {
    Change::New(RemoteMessage {
        remote_id: m.remote_id.clone(),
        provider_thread: Some(m.provider_thread.clone()),
        folders: m.folders.clone(),
        flags: m.flags,
        received: Some(m.date),
        raw: m.raw.clone(),
    })
}

impl MailSource for DemoSource {
    /// The demo has no server: its ids never change, and it pages a list of changes.
    fn connect(&self) -> BoxFuture<'_, Result<MailCapabilities>> {
        Box::pin(std::future::ready(Ok(MailCapabilities {
            moves: true,
            object_ids: true,
            delta: DeltaKind::History,
            push: PushKind::None,
            server_search: false,
            draft_mirror: true,
            body_on_demand: true,
            hide_folder: true,
            create_folder: true,
        })))
    }

    fn folders(&self) -> BoxFuture<'_, Result<Vec<RemoteFolder>>> {
        let record = &*self.record();
        let folders = self
            .folders
            .iter()
            .chain(&record.made)
            .filter(|f| !record.deleted.contains(&f.remote_id))
            .cloned()
            .map(|f| RemoteFolder {
                hidden: record.hidden.contains(&f.remote_id),
                name: record.renamed.get(&f.remote_id).cloned().unwrap_or(f.name),
                parent: record.moved.get(&f.remote_id).cloned().unwrap_or(f.parent),
                ..f
            });
        Box::pin(std::future::ready(Ok(folders.collect())))
    }

    fn set_hidden<'a>(&'a self, folder: &'a str, hidden: bool) -> BoxFuture<'a, Result<()>> {
        let list = &mut self.record().hidden;
        if hidden {
            list.insert(folder.to_owned());
        } else {
            list.remove(folder);
        }
        Box::pin(std::future::ready(Ok(())))
    }

    fn create_folder<'a>(
        &'a self,
        parent: Option<&'a str>,
        name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteFolder>> {
        let is_it = move |f: &RemoteFolder| f.name == name && f.parent.as_deref() == parent;
        let make = move |_| async move {
            let made = &mut self.record().made;
            let folder = RemoteFolder {
                parent: parent.map(str::to_owned),
                ..RemoteFolder::new(format!("Made_{}", made.len()), name, None)
            };
            made.push(folder.clone());
            Ok(folder)
        };
        let list = move || self.folders();
        Box::pin(new_folder::create_once(parent, list, is_it, make))
    }

    fn move_folder<'a>(
        &'a self,
        folder: &'a str,
        parent: Option<&'a str>,
    ) -> BoxFuture<'a, Result<RemoteFolder>> {
        let send = move || async move {
            let moved = &mut self.record().moved;
            moved.insert(folder.to_owned(), parent.map(str::to_owned));
            // The id stays.
            Ok(folder.to_owned())
        };
        Box::pin(new_folder::move_once(
            folder,
            parent,
            || self.folders(),
            send,
        ))
    }

    fn rename_folder<'a>(
        &'a self,
        folder: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteFolder>> {
        let send = move || async move {
            let renamed = &mut self.record().renamed;
            renamed.insert(folder.to_owned(), name.to_owned());
            Ok(())
        };
        Box::pin(new_folder::rename_once(
            folder,
            name,
            || self.folders(),
            send,
        ))
    }

    /// The label goes with the ones inside, as in Gmail. Its mail stays.
    fn trash_folder<'a>(&'a self, folder: &'a str) -> BoxFuture<'a, Result<Option<RemoteFolder>>> {
        Box::pin(async move {
            let all = self.folders().await?;
            new_folder::deletable(&all, folder)?;
            let inside = |f: &&RemoteFolder| new_folder::is_inside(&all, &f.remote_id, folder);
            let ids = all.iter().filter(inside).map(|f| f.remote_id.clone());
            self.record().deleted.extend(ids);
            Ok(None)
        })
    }

    fn delete_folder<'a>(&'a self, folder: &'a str) -> BoxFuture<'a, Result<()>> {
        let send = move || async move {
            if !self.folder_ids(folder, false).await?.is_empty() {
                return Err(new_folder::not_empty());
            }
            self.record().deleted.insert(folder.to_owned());
            Ok(())
        };
        Box::pin(new_folder::delete_once(folder, || self.folders(), send))
    }

    /// A first sync serves the mail newest first, `limit` Messages a call. The demo mail never
    /// changes, so after the last page a sync has no changes.
    fn sync<'a>(
        &'a self,
        since: Option<&'a SyncCursor>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Changes>> {
        let start = since.map_or(Ok(0), |cursor| self.served(cursor));
        Box::pin(std::future::ready(
            start.map(|start| self.page(start, limit)),
        ))
    }

    fn folder_page<'a>(
        &'a self,
        folder: &'a str,
        from: Option<&'a SyncCursor>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Changes>> {
        Box::pin(async move {
            if !self.folders.iter().any(|f| f.remote_id == folder) {
                return Err(Error::NotFound("unknown demo folder".into()));
            }
            let gone = self.deleted();
            let mail = self.messages();
            let prefix = format!("demo:{folder}:");
            let start = match from {
                Some(cursor) => cursor
                    .0
                    .strip_prefix(&prefix)
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|&start| start <= mail.len())
                    .ok_or_else(|| Error::CursorExpired("invalid demo folder cursor".into()))?,
                None => 0,
            };
            // The offset belongs to the stable mail array: a move between requests
            // cannot shift the position of all the messages after it in the folder.
            let mut pending = mail
                .iter()
                .enumerate()
                .skip(start)
                .filter(|(_, m)| m.folders.iter().any(|f| f == folder))
                .filter(|(_, m)| !gone.contains(&m.remote_id));
            let mut next = start;
            let changes = pending
                .by_ref()
                .take(limit.max(1))
                .map(|(index, m)| {
                    next = index + 1;
                    remote_change(m)
                })
                .collect();
            Ok(Changes {
                changes,
                cursor: SyncCursor(format!("{prefix}{next}")),
                more: pending.next().is_some(),
                unopened: Vec::new(),
            })
        })
    }

    fn folder_ids<'a>(
        &'a self,
        folder: &'a str,
        unread_only: bool,
    ) -> BoxFuture<'a, Result<Vec<String>>> {
        let gone = self.deleted();
        let ids = (self.messages().iter())
            .filter(|m| m.folders.iter().any(|f| f == folder) && !gone.contains(&m.remote_id))
            .filter(|m| !(unread_only && m.flags.seen))
            .map(|m| m.remote_id.clone())
            .collect();
        Box::pin(std::future::ready(Ok(ids)))
    }

    fn body<'a>(&'a self, remote_id: &'a str) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            let mail = (self.messages().iter())
                .find(|m| m.remote_id == remote_id)
                .map(|m| m.raw.clone());
            mail.or_else(|| self.sent_copy(remote_id))
                .ok_or_else(|| Error::NotFound("no such demo message".into()))
        })
    }

    fn attachment<'a>(
        &'a self,
        remote_id: &'a str,
        part: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        let mail = (self.messages().iter())
            .find(|m| m.remote_id == remote_id)
            .and_then(|m| m.files.iter().find(|(p, _)| p == part))
            .map(|(_, data)| data.clone());
        let data = mail
            .or_else(|| hyperbox_mime::part(&self.sent_copy(remote_id)?, part))
            .ok_or_else(|| Error::NotFound("no such demo attachment".into()));
        Box::pin(std::future::ready(data))
    }

    /// The demo never renames a Message: the `remote_id` stays.
    fn apply<'a>(&'a self, action: &'a Action) -> BoxFuture<'a, Result<Applied>> {
        let (Action::Move { remote_id, .. }
        | Action::SetFlags { remote_id, .. }
        | Action::Trash { remote_id }
        | Action::Delete { remote_id }) = action;
        if let Some(m) = self
            .messages()
            .iter_mut()
            .find(|m| m.remote_id == *remote_id)
        {
            match action {
                Action::SetFlags { changes, .. } => {
                    if let Some(seen) = changes.seen {
                        m.flags.seen = seen;
                    }
                    if let Some(answered) = changes.answered {
                        m.flags.answered = answered;
                    }
                    if let Some(starred) = changes.starred {
                        m.flags.starred = starred;
                        m.folders.retain(|f| f != mail::STARRED);
                        if starred {
                            m.folders.push(mail::STARRED.into());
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
                    m.folders = vec![mail::TRASH.into()];
                }
                Action::Delete { .. } => {}
            }
        }
        let gone = matches!(action, Action::Delete { .. }) && self.delete(remote_id);
        self.record().actions.push(action.clone());
        let applied = if gone {
            Applied::Gone
        } else {
            Applied::Unchanged
        };
        Box::pin(std::future::ready(Ok(applied)))
    }

    fn mirror_draft<'a>(
        &'a self,
        draft: &'a hyperbox_core::contract::source::DraftMirror,
        raw: Option<&'a [u8]>,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        let mut recorded = self.record();
        if let Some(raw) = raw {
            recorded
                .drafts
                .insert(draft.message_id().to_owned(), raw.to_vec());
        } else {
            recorded.drafts.remove(draft.message_id());
        }
        Box::pin(std::future::ready(Ok(None)))
    }

    fn append<'a>(
        &'a self,
        folder: &'a str,
        raw: &'a [u8],
        flags: Flags,
    ) -> BoxFuture<'a, Result<()>> {
        self.record()
            .appended
            .push((folder.into(), raw.to_vec(), flags));
        Box::pin(std::future::ready(Ok(())))
    }
}

impl MailSubmission for DemoSource {
    /// Like Gmail, the server keeps the sent copy and names it ([`DemoSource::sent_copies`]).
    fn send<'a>(
        &'a self,
        raw: &'a [u8],
        thread: Option<&'a str>,
    ) -> BoxFuture<'a, Result<SentCopy>> {
        let mut recorded = self.record();
        let id = sent_id(recorded.sent.len());
        recorded.sent.push((raw.to_vec(), thread.map(String::from)));
        Box::pin(std::future::ready(Ok(SentCopy::ServerKept(Some(id)))))
    }
}

const SENT_PREFIX: &str = "demo-sent-";

/// The id of the server's copy of the `n`th sent Message (from 0): `demo-sent-1` is the first.
fn sent_id(n: usize) -> String {
    format!("{SENT_PREFIX}{}", n + 1)
}

/// `bytes` with every `from` replaced by `to`.
fn replace(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some(at) = rest.windows(from.len()).position(|w| w == from) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(to);
        rest = &rest[at + from.len()..];
    }
    out.extend_from_slice(rest);
    out
}
