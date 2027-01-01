//! `Mailboxes`: what the sidebar lists, with the counts from the
//! store's count call (contract v9), so no count pages through rows. Read off the GUI thread,
//! and again after the engine changes the store (at most a few times a second during a sync).
//!
//! `json`: `{ unified, drafts, outbox: { count, failed, scheduled }, accounts: [{ id, name, tone,
//! address, provider, unread, new, unified, listed, rows: [{ key, id, folder, remoteId, label,
//! icon, depth, count, unread, parent, path, holdsMail, hidden, reads, menu, empties, unopened,
//! category }] }] }`. The top
//! `unified` is the Unified Inbox's unread count, `drafts` its local and distinct server drafts,
//! both without the Accounts that are out of the unified mailboxes (an Account's `unified` is
//! false). `provider` is the name of who answers for the mail: the provider's, or the Account's for
//! a server without one. `unread` is an Account's Inbox unread count, and `listed` says that the
//! store has its list of Folders. A row of a Folder has its `id`, its name (`folder`) and the
//! server's own ID for it (`remoteId`, the same on every computer); a mailbox has a `key`, and its
//! `id` is -1. `parent` is the row that a row is inside of: the `key` of a mailbox or the `id` of a
//! Folder, "" at the top level. `path` has the names from the top level to the row. A `hidden`
//! Folder is not in the list of its provider: the row stays here, and the sidebar puts it behind a
//! line. One inside Trash is `inTrash`: its mail goes for good with "Delete forever". `reads`, `menu` and `empties` are what `folder_menu` gives for the row. A Folder that only
//! has Folders inside has no `holdsMail`, one that the last sync could not open is `unopened` (also
//! on its mailbox), and a `category` is one of Gmail's. A row's `count` is -1 when the row shows no count
//! (`mailbox::Counted::None`), and its `unread` is the number behind "Mark all as read", 0 without
//! `reads`.
//!
//! `new` is the sidebar's count (notifications.md "Counts", C1 and C3): Inbox threads with an
//! unread Message from people that arrived since the person last looked at that Inbox. The marks
//! (`setMarks`, seconds per Account) are the app's; an Account without a mark counts nothing.

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(QString, json, READ, NOTIFY)]
        type Mailboxes = super::MailboxesRust;

        /// `{ "<account id>": <seconds> }`: when the person last looked at each Inbox.
        #[qinvokable]
        #[cxx_name = "setMarks"]
        fn set_marks(self: &Mailboxes, marks: &QString);
    }

    impl cxx_qt::Initialize for Mailboxes {}
    impl cxx_qt::Threading for Mailboxes {}
}

use std::collections::{HashMap, HashSet};
use std::pin::Pin;

use cxx_qt::{CxxQtType, Threading};
use cxx_qt_lib::QString;
use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::{
    Account, AccountId, Folder, FolderId, FolderRole, MailBackend, Timestamp,
};
use hyperbox_core::contract::query::{Clause, Query, State, Term};
use hyperbox_core::contract::source::DraftMirror;
use hyperbox_core::contract::store::Store;
use hyperbox_core::folder_path::Paths;
use hyperbox_sync::{DeleteWay, Event, OutboxItem, OutboxState, delete_way};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;

use crate::folder_menu;
use crate::mailbox::{self, Counted, Mailbox};
use crate::service::{Service, service};

type Marks = HashMap<AccountId, Timestamp>;

pub struct MailboxesRust {
    json: QString,
    marks: watch::Sender<Marks>,
}

impl Default for MailboxesRust {
    fn default() -> Self {
        Self {
            json: QString::from(
                r#"{"unified":0,"drafts":0,"outbox":{"count":0,"failed":false,"scheduled":0},"accounts":[]}"#,
            ),
            marks: watch::Sender::new(Marks::new()),
        }
    }
}

/// The marks from QML; a malformed entry is left out (that Account counts nothing).
fn parse_marks(json: &str) -> Marks {
    let Ok(Value::Object(map)) = serde_json::from_str(json) else {
        return Marks::new();
    };
    map.iter()
        .filter_map(|(id, at)| Some((AccountId(id.parse().ok()?), at.as_i64()?)))
        .collect()
}

/// New mail since `mark` in the Account's Inbox: unread, not Automated (C1, "Mail from people").
fn new_since(account: AccountId, mark: Timestamp) -> Query {
    let mut q = mailbox::query(&Mailbox::Inbox, Some(account), None);
    q.clauses.extend([
        Clause {
            negated: false,
            term: Term::After(mark),
        },
        Clause {
            negated: false,
            term: Term::Is(State::Unread),
        },
        Clause {
            negated: true,
            term: Term::Is(State::Automated),
        },
    ]);
    q
}

/// The sign that an IMAP server has between a Folder and the one inside it, as its ids show it: no
/// name can have it. `None` when no Folder shows it, and for "/", which makes a path anyway. A
/// Folder whose move waits has its old id in its new place, so the name must follow the sign.
fn separator(account: &Account, folders: &[Folder]) -> Option<char> {
    if !matches!(account.mail.backend, MailBackend::Imap(_)) {
        return None;
    }
    let sign = |f: &Folder| {
        let parent = folders.iter().find(|p| Some(p.id) == f.parent)?;
        let mut rest = f.remote_id.strip_prefix(&parent.remote_id)?.chars();
        let sign = rest.next()?;
        let name = rest.as_str();
        // The server has these names in another encoding.
        let encoded = !f.name.is_ascii() || f.name.contains('&');
        let follows = name == f.name || encoded && name.contains('&') && !name.contains(sign);
        follows.then_some(sign)
    };
    folders.iter().find_map(sign).filter(|&c| c != '/')
}

/// The Folder that has all Folders of the person, where the provider takes a new one in no other
/// place (`Folders` of Proton).
fn root(account: &Account, folders: &[Folder]) -> Option<i64> {
    let name = hyperbox_providers::folder_root(account)?.trim_end_matches('/');
    let found = folders
        .iter()
        .find(|f| f.parent.is_none() && f.name == name)?;
    Some(found.id.0)
}

/// Whether a Folder can get another place. The labels of Proton have none: only what is in its
/// one folder moves.
fn moves(account: &Account, folder: &Folder) -> bool {
    hyperbox_providers::folder_root(account).is_none_or(|root| {
        let path = folder.remote_id.trim_start_matches(char::is_control);
        path.starts_with(root)
    })
}

/// The most characters in a name. Gmail counts the whole path.
fn name_limit(account: &Account) -> u32 {
    match account.mail.backend {
        MailBackend::GmailRest => 225,
        _ => 255,
    }
}

/// What the servers let a person do with the folder list.
#[derive(Default)]
struct Can {
    /// The Accounts whose provider can hide a Folder.
    hides: HashSet<AccountId>,
    /// The Accounts that take a new Folder at the top level.
    creates: HashSet<AccountId>,
    /// The Accounts whose server refused a Folder in Trash.
    refuses_in_trash: HashSet<AccountId>,
    /// The Folders that Hyperbox deletes for good now: nothing shows them.
    deleted: HashSet<FolderId>,
}

/// The sidebar's mailboxes and counts, from the store.
fn read(
    store: &dyn Store,
    accounts: &[Account],
    marks: &Marks,
    mut drafts: HashMap<AccountId, u32>,
    copies: &[(AccountId, String, String)],
    unopened: &HashSet<FolderId>,
    can: &Can,
) -> Result<Value> {
    for (account, count) in store.draft_counts(copies)? {
        *drafts.entry(account).or_default() += count;
    }
    let total = |q: &Query| store.count(q).map(|c| c.threads);
    let unread = |q: &Query| store.count(q).map(|c| c.unread);
    let avatar_dir = crate::service::started().map(|s| s.avatar_dir());
    let mut list = Vec::with_capacity(accounts.len());
    for account in accounts {
        let mut folders = store.folders(account.id)?;
        folders.retain(|f| !can.deleted.contains(&f.id));
        let paths = Paths::new(&folders);
        let bins = hyperbox_sync::bins(&folders);
        let mut rows = Vec::new();
        let mut inbox = 0;
        let archive = mailbox::archive_folder(account, &folders);
        let deletes = folders.iter().any(|f| f.role == Some(FolderRole::Trash));
        let refuses = can.refuses_in_trash.contains(&account.id);
        let delete_way = |folder: &Folder| match delete_way(account, &folders, folder, refuses) {
            DeleteWay::Move => "move",
            DeleteWay::Groups => "groups",
            DeleteWay::Label => "label",
        };
        let forever = folder_menu::deletes_forever(account);
        let shown = mailbox::rows(&folders);
        for (at, row) in shown.iter().enumerate() {
            let q = mailbox::row_query(row, account, &folders);
            let count = match row.counted {
                Counted::Unread => i64::from(unread(&q)?),
                Counted::Total if row.key == "drafts" => {
                    i64::from(*drafts.get(&account.id).unwrap_or(&0))
                }
                Counted::Total => i64::from(total(&q)?),
                Counted::None => -1,
            };
            if row.key == "inbox" {
                inbox = count;
            }
            let reads = folder_menu::read(row, &folders, archive);
            let to_read = match row.counted {
                _ if reads.is_none() => 0,
                Counted::Unread => count,
                _ => i64::from(unread(&q)?),
            };
            let mut menu = folder_menu::commands(
                &shown,
                at,
                true,
                row.folder.is_some_and(|f| moves(account, f)),
                can.hides.contains(&account.id),
                deletes,
            );
            menu.extend(folder_menu::delete_forever(&shown, at, forever));
            rows.push(json!({
                "key": row.key,
                "id": row.folder.map_or(-1, |f| f.id.0),
                "folder": row.folder.map_or_else(String::new, |f| paths.of(f)),
                "remoteId": row.folder.map_or("", |f| &f.remote_id),
                "label": row.label,
                "icon": row.icon,
                "depth": row.depth,
                "parent": row.parent.map_or_else(String::new, mailbox::Parent::row),
                "path": row.path,
                "holdsMail": row.folder.is_none_or(|f| f.holds_mail),
                "hidden": row.hidden,
                "menu": menu,
                // What a delete does: "move" into Trash, "groups" when only the emails can go there
                // (QML asks first), or "label".
                "deleteWay": row.folder.map_or("", delete_way),
                "inTrash": row.folder.is_some_and(|f| bins.is_in_trash(&f.remote_id)),
                "place": folder_menu::place(&shown, at, &folders).map_or(-1, |id| id.0),
                "unopened": mailbox::folder_of(row, &folders).is_some_and(|f| unopened.contains(&f.id)),
                "empties": folder_menu::empty(row, &folders),
                "category": row.folder.is_some_and(mailbox::is_category),
                "count": count,
                "reads": reads,
                "unread": to_read,
            }));
        }
        let new = match marks.get(&account.id) {
            Some(&mark) => total(&new_since(account.id, mark))?,
            None => 0,
        };
        let (icon, icon_path, letter) = crate::account_icons::mark(account);
        let provider = match hyperbox_providers::of_account(account).name {
            "" => &account.name,
            name => name,
        };
        let (avatar, _) = crate::account_avatar::urls(account, avatar_dir.as_deref());
        list.push(json!({
            "id": account.id.0,
            "name": account.name,
            "tone": account.tone,
            "icon": icon,
            "iconPath": icon_path,
            "letter": letter,
            "avatar": avatar,
            "address": account.address,
            "provider": provider,
            "unread": inbox,
            "new": new,
            "unified": mailbox::in_unified(account),
            "listed": !folders.is_empty(),
            "labels": account.semantics.no_folder,
            "creates": can.creates.contains(&account.id),
            "separator": separator(account, &folders).map_or_else(String::new, String::from),
            "nameLimit": name_limit(account),
            "root": root(account, &folders),
            "rows": rows,
        }));
    }
    Ok(json!({
        "unified": unread(&mailbox::unified_query(&Mailbox::Inbox, accounts))?,
        "drafts": accounts
            .iter()
            .filter(|a| mailbox::in_unified(a))
            .filter_map(|a| drafts.get(&a.id))
            .copied()
            .sum::<u32>(),
        "accounts": list,
    }))
}

impl cxx_qt::Initialize for qobject::Mailboxes {
    fn initialize(self: Pin<&mut Self>) {
        let qt = self.qt_thread();
        let s = service();
        let mut events = s.engine.events();
        let mut accounts = s.watch_accounts();
        let mut marks = self.rust().marks.subscribe();
        s.spawn(async move {
            loop {
                let _ = accounts.borrow_and_update();
                let now = marks.borrow_and_update().clone();
                let json = load(s, now).await;
                if qt.queue(move |model| model.set(json)).is_err() {
                    return;
                }
                // Wait for a change or new marks; a burst of changes is one reload.
                loop {
                    tokio::select! {
                        changed = accounts.changed() => match changed {
                            Ok(()) => break,
                            Err(_) => return,
                        },
                        event = events.recv() => match event {
                            Ok(
                                Event::ThreadsChanged { .. }
                                | Event::Account { .. }
                                | Event::Outbox { .. }
                                | Event::DraftsChanged { .. },
                            )
                            | Err(RecvError::Lagged(_)) => break,
                            Ok(_) => continue,
                            Err(RecvError::Closed) => return,
                        },
                        changed = marks.changed() => match changed {
                            Ok(()) => break,
                            Err(_) => return,
                        },
                    }
                }
                tokio::time::sleep(Service::BUSY).await;
                while events.try_recv().is_ok() {}
            }
        });
    }
}

/// The sidebar JSON; empty when the read failed (the sidebar keeps the last one).
async fn load(s: &'static Service, marks: Marks) -> String {
    let accounts = s.accounts();
    let mut value = match async {
        let local = s.engine.editor_counts().await?.into_iter().collect();
        let copies: Vec<_> = s
            .engine
            .owned_draft_locations()
            .await?
            .into_iter()
            .map(|p| {
                (
                    p.account,
                    if p.key.is_empty() {
                        String::new()
                    } else {
                        DraftMirror::message_id_of(&p.key)
                    },
                    p.location,
                )
            })
            .collect();
        let unopened = s.engine.unopened();
        let of = |can: &dyn Fn(AccountId) -> bool| -> HashSet<_> {
            accounts
                .iter()
                .map(|a| a.id)
                .filter(|&id| can(id))
                .collect()
        };
        let can = Can {
            hides: of(&|id| s.engine.hides_folders(id)),
            creates: of(&|id| s.engine.creates_folders(id)),
            refuses_in_trash: s.engine.without_folders_in_trash().await?,
            deleted: s
                .engine
                .folders_being_deleted(accounts.iter().map(|a| a.id).collect())
                .await?,
        };
        s.read(move |store| read(store, &accounts, &marks, local, &copies, &unopened, &can))
            .await
    }
    .await
    {
        Ok(value) => value,
        Err(e) => {
            log::warn!("the mailbox counts did not load: {e}");
            return String::new();
        }
    };
    value["outbox"] = outbox_counts(&s.engine.outbox().await.unwrap_or_default());
    value.to_string()
}

/// The Outbox entry's count (mail that waits for the undo window or the network) and the
/// Scheduled entry's: a scheduled Message is only in Scheduled until its time.
fn outbox_counts(outbox: &[OutboxItem]) -> Value {
    let (scheduled, waiting): (Vec<_>, Vec<_>) = outbox
        .iter()
        .filter(|m| !matches!(m.state, OutboxState::Sent | OutboxState::Undone))
        .partition(|m| m.scheduled);
    json!({
        "count": waiting.len(),
        "failed": waiting.iter().any(|m| matches!(m.state, OutboxState::Failed(_))),
        "scheduled": scheduled.len(),
    })
}

impl qobject::Mailboxes {
    fn set_marks(&self, marks: &QString) {
        let marks = parse_marks(&marks.to_string());
        self.rust().marks.send_if_modified(|old| {
            let changed = *old != marks;
            *old = marks;
            changed
        });
    }

    fn set(mut self: Pin<&mut Self>, json: String) {
        let json = QString::from(json.as_str());
        if json.is_empty() || self.json == json {
            return;
        }
        self.as_mut().rust_mut().json = json;
        self.json_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperbox_core::contract::model::{MailSemantics, ProfileId};
    use hyperbox_core::contract::source::RemoteFolder;
    use hyperbox_store::SqliteStore;

    #[test]
    fn scheduled_mail_counts_in_scheduled_and_not_in_the_outbox() {
        let item = |id, state, scheduled| OutboxItem {
            id: hyperbox_sync::OutboxId(id),
            account: AccountId(1),
            message_id: String::new(),
            reply: None,
            subject: String::new(),
            to: Vec::new(),
            send_at: 0,
            send_at_ms: 0,
            undo_window: false,
            held_ms: None,
            sent_date: None,
            state,
            scheduled,
            cancel_on_reply: false,
        };
        let counts = outbox_counts(&[
            item(1, OutboxState::Queued, true),
            item(2, OutboxState::Queued, true),
            item(3, OutboxState::Queued, false),
            item(4, OutboxState::Failed("refused".into()), false),
        ]);
        assert_eq!(counts, json!({"count": 2, "failed": true, "scheduled": 2}));
        let only_scheduled = outbox_counts(&[item(1, OutboxState::Queued, true)]);
        assert_eq!(
            only_scheduled,
            json!({"count": 0, "failed": false, "scheduled": 1})
        );
    }

    #[test]
    fn marks_from_qml_leave_out_what_is_malformed() {
        let marks = parse_marks(r#"{"3": 1700000000, "x": 5, "4": "soon"}"#);
        assert_eq!(marks, Marks::from([(AccountId(3), 1_700_000_000)]));
        assert!(parse_marks("not json").is_empty());
    }

    #[test]
    fn new_mail_is_unread_people_mail_in_the_inbox_since_the_mark() {
        let mut store = SqliteStore::in_memory().unwrap();
        let mut account = crate::service::gmail_api_account("me@example.com", "Work", 1);
        account.id = store.add_account(&account).unwrap();
        let inbox = store
            .set_folders(
                account.id,
                &[RemoteFolder::new("INBOX", "Inbox", Some(FolderRole::Inbox))],
            )
            .unwrap()[0]
            .id;
        let add = |store: &mut SqliteStore, id: &str, date, automated| {
            let raw = format!("From: A <a@example.com>\r\nSubject: {id}\r\n\r\nMail");
            let (mut meta, body) =
                hyperbox_mime::parse(raw.as_bytes(), account.id, id, Some(1)).unwrap();
            meta.folders = vec![inbox];
            meta.provider_thread = Some(id.into());
            meta.date = date;
            meta.automated = automated;
            store.upsert_message(&meta, &body).unwrap();
        };
        add(&mut store, "before", 100, false);
        add(&mut store, "after", 200, false);
        add(&mut store, "receipt", 210, true);
        let new = |store: &SqliteStore| store.count(&new_since(account.id, 150)).unwrap().threads;
        assert_eq!(new(&store), 1, "only the unread people mail after the mark");
        // C3: mail you read before you look is not new.
        let flags = hyperbox_core::contract::model::Flags {
            seen: true,
            ..Default::default()
        };
        store.set_flags(account.id, "after", flags).unwrap();
        assert_eq!(new(&store), 0);
    }

    #[test]
    fn a_delete_needs_a_trash() {
        let mut store = SqliteStore::in_memory().unwrap();
        let account = crate::service::gmail_api_account("me@example.com", "Work", 1);
        let account = store.add_account(&account).unwrap();
        let mut list = vec![RemoteFolder::new("Label_1", "Travel", None)];
        for deletes in [false, true] {
            store.set_folders(account, &list).unwrap();
            let read = read(
                &store,
                &store.accounts().unwrap(),
                &Marks::new(),
                HashMap::new(),
                &[],
                &HashSet::new(),
                &Can::default(),
            )
            .unwrap();
            let rows = read["accounts"][0]["rows"].as_array().unwrap();
            let travel = rows.iter().find(|r| r["label"] == "Travel").unwrap();
            let menu = travel["menu"].as_array().unwrap();
            assert_eq!(menu.iter().any(|c| c["id"] == "delete"), deletes);
            list.push(RemoteFolder::new("TRASH", "Trash", Some(FolderRole::Trash)));
        }
    }

    #[test]
    fn a_folder_that_hyperbox_deletes_for_good_is_in_no_row() {
        let mut store = SqliteStore::in_memory().unwrap();
        let mut account = crate::service::gmail_api_account("me@example.com", "Work", 1);
        account.mail.backend = MailBackend::Graph;
        let account = store.add_account(&account).unwrap();
        let inside = |id: &str, parent: &str| RemoteFolder {
            parent: Some(parent.into()),
            ..RemoteFolder::new(id, id, None)
        };
        let list = [
            RemoteFolder::new("Trash", "Trash", Some(FolderRole::Trash)),
            inside("Old", "Trash"),
            inside("June", "Old"),
            RemoteFolder::new("Travel", "Travel", None),
        ];
        let folders = store.set_folders(account, &list).unwrap();
        let rows = |deleted: HashSet<FolderId>| {
            let can = Can {
                deleted,
                ..Can::default()
            };
            let read = read(
                &store,
                &store.accounts().unwrap(),
                &Marks::new(),
                HashMap::new(),
                &[],
                &HashSet::new(),
                &can,
            );
            read.unwrap()["accounts"][0]["rows"]
                .as_array()
                .unwrap()
                .clone()
        };
        let row = |rows: &[Value], name: &str| rows.iter().find(|r| r["label"] == name).cloned();
        let all = rows(HashSet::new());
        let has = |name| {
            let row = row(&all, name).unwrap();
            let mut menu = row["menu"].as_array().unwrap().iter();
            (
                row["inTrash"] == true,
                menu.any(|c| c["id"] == "deleteForever"),
            )
        };
        assert_eq!((has("Old"), has("June")), ((true, true), (true, true)));
        assert_eq!(
            (has("Trash"), has("Travel")),
            ((false, false), (false, false))
        );

        let old = folders[1..3].iter().map(|f| f.id).collect();
        let left = rows(old);
        assert_eq!((row(&left, "Old"), row(&left, "June")), (None, None));
        assert!(row(&left, "Travel").is_some());
    }

    #[test]
    fn a_row_shows_the_own_name_of_a_label_and_gives_its_complete_name() {
        let mut store = SqliteStore::in_memory().unwrap();
        let account = crate::service::gmail_api_account("me@example.com", "Work", 1);
        let account = store.add_account(&account).unwrap();
        let clients = RemoteFolder {
            parent: Some("Label_1".into()),
            ..RemoteFolder::new("Label_2", "Clients", None)
        };
        let work = RemoteFolder::new("Label_1", "Work", None);
        store.set_folders(account, &[clients, work]).unwrap();
        let accounts = store.accounts().unwrap();
        let read = read(
            &store,
            &accounts,
            &Marks::new(),
            HashMap::new(),
            &[],
            &HashSet::new(),
            &Can::default(),
        )
        .unwrap();
        let rows = read["accounts"][0]["rows"].as_array().unwrap();
        let own: Vec<_> = rows[mailbox::MAILBOXES.len()..]
            .iter()
            .map(|r| json!([r["label"], r["folder"], r["depth"], r["path"]]))
            .collect();
        assert_eq!(
            own,
            [
                json!(["Work", "Work", 0, ["Work"]]),
                json!(["Clients", "Work/Clients", 1, ["Work", "Clients"]])
            ]
        );
        assert_eq!(rows[7]["parent"], "");
        assert_eq!(rows[8]["parent"], rows[7]["id"].to_string());
        assert_eq!(rows[8]["holdsMail"], true);
        assert_eq!(rows[8]["category"], false);
        assert_eq!(read["accounts"][0]["listed"], true);
    }

    #[test]
    fn two_folders_with_one_name_have_their_own_rows_and_numbers() {
        let mut store = SqliteStore::in_memory().unwrap();
        for (address, folders) in [
            ("me@example.com", vec![("Work/2026", 2), ("Home/2026", 1)]),
            ("other@example.com", vec![("2026", 3)]),
        ] {
            let account = crate::service::google_account(address.into(), "Work".into(), 1);
            let account = store.add_account(&account).unwrap();
            let remote: Vec<_> = folders
                .iter()
                .map(|(path, _)| RemoteFolder::new(*path, "2026", None))
                .collect();
            let saved = store.set_folders(account, &remote).unwrap();
            for (path, unread) in folders {
                let folder = saved.iter().find(|f| f.remote_id == path).unwrap();
                for n in 0..unread {
                    let id = format!("{path}/{n}");
                    let raw = format!("From: a@example.com\r\nSubject: {id}\r\n\r\nMail");
                    let (mut meta, body) =
                        hyperbox_mime::parse(raw.as_bytes(), account, &id, Some(1)).unwrap();
                    meta.folders = vec![folder.id];
                    store.upsert_message(&meta, &body).unwrap();
                }
            }
        }
        let accounts = store.accounts().unwrap();
        let read = read(
            &store,
            &accounts,
            &Marks::new(),
            HashMap::new(),
            &[],
            &HashSet::new(),
            &Can::default(),
        )
        .unwrap();
        let mut shown = Vec::new();
        for account in read["accounts"].as_array().unwrap() {
            let folders = store
                .folders(AccountId(account["id"].as_i64().unwrap()))
                .unwrap();
            for row in account["rows"].as_array().unwrap() {
                let folder = folders.iter().find(|f| Some(f.id.0) == row["id"].as_i64());
                assert_eq!(folder.is_some(), row["key"] == "", "{row}");
                if let Some(folder) = folder {
                    assert_eq!(
                        (&row["folder"], &row["label"]),
                        (&json!("2026"), &json!("2026"))
                    );
                    assert_eq!(row["remoteId"], *folder.remote_id);
                    shown.push((folder.remote_id.clone(), row["count"].as_i64().unwrap()));
                }
            }
        }
        shown.sort();
        let expected = [("2026", 3), ("Home/2026", 1), ("Work/2026", 2)];
        assert_eq!(shown, expected.map(|(path, n)| (path.to_owned(), n)));
    }

    #[test]
    fn a_row_that_shows_no_number_knows_its_unread_mail() {
        let mut store = SqliteStore::in_memory().unwrap();
        let account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        let account = store.add_account(&account).unwrap();
        let remote = [
            RemoteFolder::new("Spam", "Spam", Some(FolderRole::Spam)),
            RemoteFolder::new("Drafts", "Drafts", Some(FolderRole::Drafts)),
            RemoteFolder::new("Travel", "Travel", None),
        ];
        for folder in store.set_folders(account, &remote).unwrap() {
            let raw = b"From: a@example.com\r\nSubject: Offer\r\n\r\nMail";
            let (mut meta, body) =
                hyperbox_mime::parse(raw, account, &folder.remote_id, Some(1)).unwrap();
            meta.folders = vec![folder.id];
            store.upsert_message(&meta, &body).unwrap();
        }
        let accounts = store.accounts().unwrap();
        let read = read(
            &store,
            &accounts,
            &Marks::new(),
            HashMap::new(),
            &[],
            &HashSet::new(),
            &Can::default(),
        )
        .unwrap();
        let rows = read["accounts"][0]["rows"].as_array().unwrap().iter();
        let rows = rows.filter(|r| r["reads"] != Value::Null);
        let rows = rows.map(|r| json!([r["label"], r["count"], r["unread"]]));
        assert_eq!(
            rows.collect::<Vec<_>>(),
            [json!(["Spam", -1, 1]), json!(["Travel", 1, 1])]
        );
    }

    #[test]
    fn a_folder_that_did_not_open_says_so_on_its_row() {
        let mut store = SqliteStore::in_memory().unwrap();
        let account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        let account = store.add_account(&account).unwrap();
        let remote = [
            RemoteFolder::new("Sent", "Sent", Some(FolderRole::Sent)),
            RemoteFolder::new("Travel", "Travel", None),
            RemoteFolder::new("Legal", "Legal", None),
        ];
        let saved = store.set_folders(account, &remote).unwrap();
        let closed = saved.iter().filter(|f| f.name != "Legal").map(|f| f.id);
        let accounts = store.accounts().unwrap();
        let (marks, closed) = (Marks::new(), closed.collect());
        let read = read(
            &store,
            &accounts,
            &marks,
            HashMap::new(),
            &[],
            &closed,
            &Can::default(),
        )
        .unwrap();
        let entry = &read["accounts"][0];
        assert_eq!(entry["provider"], "Gmail");
        let rows = entry["rows"].as_array().unwrap();
        let unopened: Vec<_> = rows.iter().filter(|r| r["unopened"] == true).collect();
        let labels: Vec<_> = unopened.iter().map(|r| &r["label"]).collect();
        assert_eq!(labels, ["Sent", "Travel"]);
    }

    #[test]
    fn a_row_says_what_a_delete_does() {
        let endpoint = hyperbox_core::contract::model::Endpoint {
            host: "mail.example.com".into(),
            port: 993,
            security: hyperbox_core::contract::model::Security::Tls,
            user: "me@example.com".into(),
        };
        let way = |profile: ProfileId, trash_takes: bool, refuses: bool, path: &str| {
            let mut store = SqliteStore::in_memory().unwrap();
            let account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
            let id = store.add_account(&account).unwrap();
            let mut trash = RemoteFolder::new("Trash", "Trash", Some(FolderRole::Trash));
            trash.rights.add_folder = trash_takes;
            let travel = RemoteFolder::new(path, "Travel", None);
            store.set_folders(id, &[trash, travel]).unwrap();
            let mut accounts = store.accounts().unwrap();
            accounts[0].mail.backend = MailBackend::Imap(endpoint.clone());
            accounts[0].semantics = MailSemantics::folders();
            accounts[0].profile = profile;
            let mut can = Can::default();
            can.refuses_in_trash.extend(refuses.then_some(id));
            let (marks, drafts) = (Marks::new(), HashMap::new());
            let read = read(
                &store,
                &accounts,
                &marks,
                drafts,
                &[],
                &HashSet::new(),
                &can,
            );
            let read = read.unwrap();
            let rows = read["accounts"][0]["rows"].as_array().unwrap();
            let row = rows.iter().find(|r| r["label"] == "Travel").unwrap();
            let menu = row["menu"].as_array().unwrap();
            assert!(menu.iter().any(|c| c["id"] == "delete"), "{menu:?}");
            row["deleteWay"].as_str().unwrap().to_owned()
        };
        assert_eq!(way(ProfileId::Generic, true, false, "Travel"), "move");
        assert_eq!(way(ProfileId::Generic, false, false, "Travel"), "groups");
        assert_eq!(way(ProfileId::Generic, true, true, "Travel"), "groups");
        assert_eq!(
            way(ProfileId::Proton, true, false, "Folders/Travel"),
            "groups"
        );
        assert_eq!(
            way(ProfileId::Proton, true, false, "Labels/Travel"),
            "label"
        );
    }

    #[test]
    fn each_provider_moves_folders_and_proton_no_label() {
        let imap = MailBackend::Imap(hyperbox_core::contract::model::Endpoint {
            host: "mail.example.com".into(),
            port: 993,
            security: hyperbox_core::contract::model::Security::Tls,
            user: "me@example.com".into(),
        });
        let jmap = MailBackend::Jmap {
            session: "https://jmap.example.com/session".into(),
        };
        let (google, proton) = (ProfileId::Google, ProfileId::Proton);
        for (backend, profile, path, moves) in [
            (MailBackend::Graph, ProfileId::Microsoft, "Travel", true),
            (jmap, ProfileId::Fastmail, "Travel", true),
            (MailBackend::GmailRest, google, "Travel", true),
            (imap.clone(), google, "Travel", true),
            (imap.clone(), ProfileId::Generic, "INBOX.Travel", true),
            (imap.clone(), proton, "Folders/Travel", true),
            (imap.clone(), proton, "\u{1}Folders/Travel", true),
            (imap, proton, "Labels/Travel", false),
        ] {
            let mut store = SqliteStore::in_memory().unwrap();
            let account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
            let id = store.add_account(&account).unwrap();
            let mut travel = RemoteFolder::new(path, "Travel", None);
            travel.rights.rename = true;
            store.set_folders(id, &[travel]).unwrap();
            let mut accounts = store.accounts().unwrap();
            accounts[0].mail.backend = backend.clone();
            accounts[0].profile = profile;
            let can = Can {
                hides: HashSet::new(),
                creates: HashSet::new(),
                ..Can::default()
            };
            let read = read(
                &store,
                &accounts,
                &Marks::new(),
                HashMap::new(),
                &[],
                &HashSet::new(),
                &can,
            )
            .unwrap();
            let rows = read["accounts"][0]["rows"].as_array().unwrap();
            let row = rows.iter().find(|r| r["label"] == "Travel").unwrap();
            let menu = row["menu"].as_array().unwrap();
            assert_eq!(
                menu.iter().any(|c| c["id"] == "move"),
                moves,
                "{backend:?} {path}"
            );
            assert_eq!(row["place"], row["id"]);
        }
    }

    #[test]
    fn each_account_has_the_commands_that_its_server_takes() {
        let mut store = SqliteStore::in_memory().unwrap();
        for n in 1..=2 {
            let address = format!("me{n}@example.com");
            let account = crate::service::google_account(address, "Work".into(), n);
            let account = store.add_account(&account).unwrap();
            let mut old = RemoteFolder::new("Old", "Old", None);
            old.hidden = true;
            let remote = [
                RemoteFolder::new("Sent", "Sent", Some(FolderRole::Sent)),
                RemoteFolder::new("Travel", "Travel", None),
                old,
            ];
            store.set_folders(account, &remote).unwrap();
        }
        let accounts = store.accounts().unwrap();
        let can = Can {
            hides: HashSet::from([accounts[0].id]),
            creates: HashSet::from([accounts[1].id]),
            ..Can::default()
        };
        let read = read(
            &store,
            &accounts,
            &Marks::new(),
            HashMap::new(),
            &[],
            &HashSet::new(),
            &can,
        )
        .unwrap();
        let rows = |account: usize| {
            let rows = read["accounts"][account]["rows"].as_array().unwrap();
            let row = |label: &str| rows.iter().find(|r| r["label"] == label).unwrap().clone();
            ["Sent", "Travel", "Old"].map(row)
        };
        let [sent, travel, old] = rows(0);
        assert_eq!(sent["menu"], json!([]));
        assert_eq!(
            travel["menu"],
            json!([
                { "id": "create", "folders": [travel["id"]] },
                { "id": "rename", "folders": [travel["id"]] },
                { "id": "move", "folders": [travel["id"]] },
                { "id": "hide", "folders": [travel["id"]] }
            ])
        );
        assert_eq!(
            old["menu"],
            json!([
                { "id": "rename", "folders": [old["id"]] },
                { "id": "move", "folders": [old["id"]] },
                { "id": "show", "folders": [old["id"]] }
            ])
        );
        assert_eq!(
            (&travel["hidden"], &old["hidden"]),
            (&json!(false), &json!(true))
        );
        let [_, travel, old] = rows(1);
        assert_eq!(
            (&travel["menu"], &old["menu"]),
            (
                &json!([
                    { "id": "create", "folders": [travel["id"]] },
                    { "id": "rename", "folders": [travel["id"]] },
                    { "id": "move", "folders": [travel["id"]] }
                ]),
                &json!([
                    { "id": "rename", "folders": [old["id"]] },
                    { "id": "move", "folders": [old["id"]] }
                ])
            )
        );
        let creates = [0, 1].map(|n| &read["accounts"][n]["creates"]);
        assert_eq!(creates, [false, true]);
    }

    #[test]
    fn a_folder_inside_another_shows_the_sign_that_no_name_can_have() {
        let folder = |id: &str, parent: Option<&str>| RemoteFolder {
            parent: parent.map(str::to_owned),
            ..RemoteFolder::new(id, id.rsplit(['.', '/']).next().unwrap(), None)
        };
        let sign = |account: Account, remote: &[RemoteFolder]| {
            let mut store = SqliteStore::in_memory().unwrap();
            let id = store.add_account(&account).unwrap();
            let folders = store.set_folders(id, remote).unwrap();
            separator(&store.accounts().unwrap()[0], &folders)
        };
        let imap = || crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        let inside = |sep| folder(&format!("Work{sep}Acme"), Some("Work"));
        let work = || folder("Work", None);
        assert_eq!(sign(imap(), &[work(), inside(".")]), Some('.'));
        assert_eq!(sign(imap(), &[work(), inside("/")]), None);
        assert_eq!(sign(imap(), &[work(), folder("Work.Acme", None)]), None);
        // A move that waits: the id still has the old place.
        let waits = folder("Workshop", Some("Work"));
        assert_eq!(sign(imap(), &[work(), waits.clone()]), None);
        assert_eq!(sign(imap(), &[work(), waits, inside(".")]), Some('.'));
        let encoded = RemoteFolder {
            name: "Entwürfe".into(),
            ..folder("Work.Entw&APw-rfe", Some("Work"))
        };
        assert_eq!(sign(imap(), &[work(), encoded]), Some('.'));
        // The ids of this provider say nothing.
        let gmail = crate::service::gmail_api_account("me@example.com", "Work", 1);
        assert_eq!(sign(gmail, &[work(), inside("2")]), None);
    }

    #[test]
    fn only_proton_keeps_its_folders_in_one_folder() {
        let mut account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        let mut store = SqliteStore::in_memory().unwrap();
        let id = store.add_account(&account).unwrap();
        let remote = [
            RemoteFolder::new("Labels", "Labels", None),
            RemoteFolder::new("Folders", "Folders", None),
        ];
        let folders = store.set_folders(id, &remote).unwrap();
        let place = folders.iter().find(|f| f.name == "Folders").unwrap().id.0;
        assert_eq!(root(&account, &folders), None);
        account.profile = hyperbox_core::contract::model::ProfileId::Proton;
        assert_eq!(root(&account, &folders), Some(place));
        assert_eq!(root(&account, &[]), None);
    }
}
