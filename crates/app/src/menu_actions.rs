//! The available thread actions and their targets. Reading a context menu never opens its thread.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use hyperbox_core::archive;
use hyperbox_core::bins::Bins;
use hyperbox_core::contract::model::{
    Account, AccountId, ArchiveMode, Folder, FolderId, FolderRole, MailBackend, MessageBody,
    MessageId, MessageMeta, ProfileId, ThreadId,
};
use hyperbox_core::contract::store::Store;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::folder_path::Paths;
use hyperbox_providers::Labels;
use serde_json::{Value, json};

use crate::{compose, mailbox, view};

const DESTINATIONS: &[(FolderRole, &str)] = &[
    (FolderRole::Inbox, "inbox"),
    (FolderRole::Sent, "sent"),
    (FolderRole::Drafts, "drafts"),
    (FolderRole::Archive, "archive"),
    (FolderRole::Spam, "spam"),
    (FolderRole::Trash, "trash"),
];

/// The QML role of a folder that the picker of "Move to folder…" can name, empty for a folder
/// without a role.
pub(crate) fn destination(folder: &Folder, account: &Account) -> Option<&'static str> {
    match folder.role {
        Some(role) => {
            let known = DESTINATIONS.iter().find(|(r, _)| *r == role);
            known.map(|(_, key)| *key)
        }
        // Gmail assigns its categories; over IMAP, a `CATEGORY_` name is a mailbox someone made.
        None if account.mail.backend == MailBackend::GmailRest
            && folder.remote_id.starts_with("CATEGORY_") =>
        {
            None
        }
        None if !folder.holds_mail => None,
        None => Some(""),
    }
}

/// What the engine knows about Folders, and the store does not.
#[derive(Default)]
pub struct Known {
    /// The ones that the last sync could not open.
    pub unopened: HashSet<FolderId>,
    /// The ones that Hyperbox deletes for good now.
    pub deleted: HashSet<FolderId>,
}

/// A folder that the picker can name.
struct Choice {
    id: FolderId,
    /// The names in its path, its own as the last.
    path: Vec<String>,
    role: &'static str,
    /// The picker names it only when the person types it.
    hidden: bool,
    /// Why no mail can move to it: `never` for Sent and Drafts, `readOnly`, `unopened`; else empty.
    off: &'static str,
    /// A label: mail gets it and stays in its folder.
    label: bool,
}

/// The folders that the picker can name: the ones with a role, then the others in the order of
/// the sidebar.
fn choices(folders: &[Folder], account: &Account, known: &Known) -> Vec<Choice> {
    let paths = Paths::new(folders);
    let labels = Labels::of(account);
    let with_role = DESTINATIONS
        .iter()
        .flat_map(|(role, _)| folders.iter().filter(|f| f.role == Some(*role)));
    let rows = mailbox::rows(folders);
    // A folder with a role is a top row of the sidebar, wherever the server has it.
    let shown: HashMap<FolderId, &mailbox::Row> = rows
        .iter()
        .filter_map(|r| Some((r.folder?.id, r)))
        .collect();
    let own = rows.iter().filter_map(|r| r.folder);
    with_role
        .chain(own)
        .filter(|f| !known.deleted.contains(&f.id))
        .filter_map(|f| {
            let role = destination(f, account)?;
            let off = if matches!(role, "sent" | "drafts") {
                "never"
            } else if !f.rights.add_mail {
                "readOnly"
            } else if known.unopened.contains(&f.id) {
                "unopened"
            } else {
                ""
            };
            let names = paths.names(f);
            let row = shown.get(&f.id);
            let above = names.len() - row.map_or(1, |r| r.path.len());
            let path = names[above..].iter().map(|n| (*n).to_owned()).collect();
            let id = f.id;
            Some(Choice {
                id,
                path,
                role,
                hidden: row.is_some_and(|r| r.hidden),
                off,
                label: labels.has(f),
            })
        })
        .collect()
}

/// The Folders that "Delete forever" takes this Message out of.
fn leaves(m: &MessageMeta, folders: &[Folder], bins: &Bins) -> Vec<FolderId> {
    let places = || folders.iter().filter(|f| m.folders.contains(&f.id));
    let left = bins.leaves(places().map(|f| f.remote_id.as_str()));
    let left = places().filter(|f| left.contains(&f.remote_id.as_str()));
    left.map(|f| f.id).collect()
}

/// What "Delete forever" can take: each Folder that it takes Messages of the thread out of (Trash,
/// Spam, or one inside Trash, which has no role), with these Messages, and `others` when mail of
/// the thread stays. Then whether no Message is in any other Folder. With `labels` a Message is one
/// thing with many labels, and it goes whole; else its copy in another Folder stays.
fn held(
    messages: &[(MessageMeta, MessageBody)],
    folders: &[Folder],
    bins: &Bins,
    labels: bool,
) -> (Vec<Value>, bool) {
    let left: Vec<Vec<FolderId>> = messages
        .iter()
        .map(|(m, _)| leaves(m, folders, bins))
        .collect();
    let held = folders
        .iter()
        .filter_map(|f| {
            let id = f.id;
            let role = match f.role {
                Some(FolderRole::Trash) => "trash",
                Some(FolderRole::Spam) => "spam",
                _ => "",
            };
            let inside = messages.iter().zip(&left);
            let inside = inside.filter(|(_, left)| left.contains(&id));
            let inside: Vec<_> = inside.map(|((m, _), _)| m.id).collect();
            let stays = |m: &MessageMeta| match labels {
                true => !m.folders.contains(&id),
                false => m.folders != [id],
            };
            let others = messages.iter().any(|(m, _)| stays(m));
            (!inside.is_empty())
                .then(|| json!({ "id": id, "role": role, "name": f.name, "messages": inside, "others": others }))
        })
        .collect();
    let only = messages
        .iter()
        .zip(&left)
        .all(|((m, _), left)| !m.folders.is_empty() && m.folders.iter().all(|f| left.contains(f)));
    (held, only)
}

/// Who holds the Account's mail, for people: the provider, or the Account's name when Hyperbox
/// does not know the server.
pub(crate) fn provider(account: &Account) -> &str {
    let name = match account.profile {
        ProfileId::Microsoft => hyperbox_backends::microsoft_profile(&account.address).name,
        _ => hyperbox_providers::of_account(account).name,
    };
    if name.is_empty() { &account.name } else { name }
}

/// What the menu needs of an Account, the same for each of its threads.
struct AccountFacts {
    account: Account,
    folders: Vec<Folder>,
    bins: Bins,
    choices: Vec<Choice>,
    /// These facts for QML.
    json: Value,
}

impl AccountFacts {
    fn read(store: &dyn Store, account: &Account, known: &Known) -> Result<Self> {
        let folders = store.folders(account.id)?;
        let role_id = |role| {
            folders
                .iter()
                .find(|f| f.role == Some(role))
                .map_or(-1, |f| f.id.0)
        };
        let choices = choices(&folders, account, known);
        // Archive is off without a Folder to move to; `archiveGone`: the one the person chose
        // left the server, so the tooltip says to choose another.
        let target = archive::target(&account.settings, &folders);
        let labels = account.semantics.archive == ArchiveMode::RemoveInbox;
        // The one that this Account's Archive mailbox lists.
        let archive_id = mailbox::archive_folder(account, &folders).map_or(-1, |f| f.id.0);
        let json = json!({
            "accountId": account.id, "accountName": account.name, "accountTone": account.tone,
            "accountAddress": account.address, "provider": provider(account),
            "canArchive": labels || target.folder().is_some(),
            "archiveGone": !labels && target == archive::Target::ChosenGone,
            "inboxId": role_id(FolderRole::Inbox), "trashId": role_id(FolderRole::Trash),
            "spamId": role_id(FolderRole::Spam), "archiveId": archive_id,
        });
        Ok(Self {
            account: account.clone(),
            bins: hyperbox_sync::bins(&folders),
            folders,
            choices,
            json,
        })
    }

    /// The list of Folders for QML.
    fn choices(&self) -> Value {
        let choice = |c: &Choice| {
            json!({
                "id": c.id, "path": c.path, "role": c.role, "hidden": c.hidden, "off": c.off,
                "label": c.label,
            })
        };
        self.choices.iter().map(choice).collect()
    }

    /// The Folders of the list that hold mail of the thread.
    fn inside(&self, current: &HashSet<FolderId>) -> Vec<FolderId> {
        let ids = self.choices.iter().map(|c| c.id);
        ids.filter(|id| current.contains(id)).collect()
    }

    fn holds(&self, current: &HashSet<FolderId>, role: FolderRole) -> bool {
        let folder = self.folders.iter().find(|f| f.role == Some(role));
        folder.is_some_and(|f| current.contains(&f.id))
    }
}

/// What the menu needs of one thread.
struct ThreadFacts {
    current: HashSet<FolderId>,
    starred: bool,
    unread: bool,
    in_inbox: bool,
    in_spam: bool,
    can_delete: bool,
    bins: Vec<Value>,
    only_in_bins: bool,
    /// Where the messages that a move can take are: `first` when a move without a `from` takes
    /// them, and the Folders that they are `in`.
    mail: Vec<Value>,
    /// The Folders that hold the whole thread already. `None` when it can get no more Folders.
    filed: Option<Vec<FolderId>>,
}

impl ThreadFacts {
    fn new(of: &AccountFacts, messages: &[(MessageMeta, MessageBody)]) -> Self {
        let metas = || messages.iter().map(|(m, _)| m);
        let current = metas().flat_map(|m| m.folders.iter().copied()).collect();
        // A new reply to a deleted thread joins the messages in the Trash: the thread can be
        // deleted again while one of its messages is not where "Delete forever" takes it.
        let gone = |m: &MessageMeta| !leaves(m, &of.folders, &of.bins).is_empty();
        let labels = of.account.semantics.no_folder;
        let mut mail: Vec<Value> = Vec::new();
        for m in hyperbox_sync::movable(metas(), &of.folders, &of.account) {
            let place = json!({ "first": m.first, "in": m.folders });
            if !mail.contains(&place) {
                mail.push(place);
            }
        }
        let (bins, only_in_bins) = held(messages, &of.folders, &of.bins, labels);
        Self {
            starred: metas().any(|m| m.flags.starred),
            unread: metas().any(|m| !m.flags.seen),
            in_inbox: of.holds(&current, FolderRole::Inbox),
            in_spam: of.holds(&current, FolderRole::Spam),
            can_delete: metas().any(|m| !gone(m)),
            current,
            bins,
            only_in_bins,
            mail,
            filed: hyperbox_sync::filed(metas(), &of.folders, &of.account),
        }
    }
}

/// The messages of the thread, or `None` when it is gone.
fn messages_of(store: &dyn Store, id: ThreadId) -> Result<Option<Vec<(MessageMeta, MessageBody)>>> {
    match store.thread(id) {
        Err(Error::NotFound(_)) => Ok(None),
        result => result.map(|messages| (!messages.is_empty()).then_some(messages)),
    }
}

fn account_of<'a>(
    messages: &[(MessageMeta, MessageBody)],
    accounts: &'a [Account],
) -> Option<&'a Account> {
    let (latest, _) = messages.last()?;
    accounts.iter().find(|a| a.id == latest.account)
}

/// The facts of one thread, for its menu. Null when the thread is gone.
pub fn context(
    store: &dyn Store,
    id: ThreadId,
    accounts: &[Account],
    known: &Known,
) -> Result<Value> {
    let Some(messages) = messages_of(store, id)? else {
        return Ok(Value::Null);
    };
    let (Some((latest, _)), Some(account)) = (messages.last(), account_of(&messages, accounts))
    else {
        return Ok(Value::Null);
    };
    let of = AccountFacts::read(store, account, known)?;
    let thread = ThreadFacts::new(&of, &messages);
    let own = compose::sender::own_addresses(accounts);
    let own: Vec<_> = own.iter().map(String::as_str).collect();
    let sender = messages
        .iter()
        .rev()
        .map(|(m, _)| &m.from)
        .find(|a| !own.iter().any(|e| e.eq_ignore_ascii_case(&a.email)));
    let facts = json!({
        "newest": latest.id, "subject": latest.subject,
        "fromName": sender.map(view::display_name).unwrap_or_default(),
        "fromAddress": sender.map_or("", |a| a.email.as_str()), "canReplyAll": compose::can_reply_all(latest, &own),
        "canReplyList": compose::list_address(latest, &own).is_some(),
        "starred": thread.starred, "unread": thread.unread,
        "inInbox": thread.in_inbox, "inTrash": of.holds(&thread.current, FolderRole::Trash), "inSpam": thread.in_spam,
        "canDelete": thread.can_delete, "bins": thread.bins, "onlyInBins": thread.only_in_bins,
        "folders": of.choices(), "in": of.inside(&thread.current), "mail": thread.mail,
        "canAdd": thread.filed.is_some(), "filed": thread.filed.unwrap_or_default(),
    });
    Ok(with(of.json, facts))
}

/// Both objects as one.
fn with(mut facts: Value, more: Value) -> Value {
    if let (Value::Object(facts), Value::Object(more)) = (&mut facts, more) {
        facts.extend(more);
    }
    facts
}

/// The facts of many threads, for the menu of a selection. It reads thread after thread, so the
/// caller can stop between them.
pub struct Selection {
    all_accounts: Vec<Account>,
    known: Known,
    accounts: Vec<AccountFacts>,
    rows: Vec<Value>,
    /// What is true of each thread so far. `None` before the first.
    all: Option<ThreadFacts>,
    /// The Folders of [`held`], and their roles, of which each thread has mail.
    bins: Vec<(FolderId, String)>,
    bin_roles: Vec<String>,
}

impl Selection {
    pub fn new(accounts: Vec<Account>, known: Known) -> Self {
        Self {
            all_accounts: accounts,
            known,
            accounts: Vec::new(),
            rows: Vec::new(),
            all: None,
            bins: Vec::new(),
            bin_roles: Vec::new(),
        }
    }

    /// Adds a thread. One that is gone is left out.
    pub fn add(&mut self, store: &dyn Store, id: ThreadId) -> Result<()> {
        let Some(messages) = messages_of(store, id)? else {
            return Ok(());
        };
        let Some(account) = account_of(&messages, &self.all_accounts) else {
            return Ok(());
        };
        let known = self
            .accounts
            .iter()
            .position(|a| a.account.id == account.id);
        let at = match known {
            Some(at) => at,
            None => {
                let facts = AccountFacts::read(store, account, &self.known)?;
                self.accounts.push(facts);
                self.accounts.len() - 1
            }
        };
        let of = &self.accounts[at];
        let thread = ThreadFacts::new(of, &messages);
        self.rows.push(json!({
            "id": id, "accountId": of.account.id, "bins": thread.bins,
            "in": of.inside(&thread.current), "mail": thread.mail,
        }));

        let bins: Vec<(FolderId, String)> = thread.bins.iter().filter_map(bin).collect();
        match &mut self.all {
            None => {
                for (_, role) in &bins {
                    if !self.bin_roles.contains(role) {
                        self.bin_roles.push(role.clone());
                    }
                }
                self.bins = bins;
                self.all = Some(thread);
            }
            Some(all) => {
                self.bin_roles
                    .retain(|r| bins.iter().any(|(_, role)| role == r));
                self.bins.retain(|b| bins.contains(b));
                all.starred &= thread.starred;
                all.unread |= thread.unread;
                all.in_inbox &= thread.in_inbox;
                all.in_spam &= thread.in_spam;
                all.can_delete &= thread.can_delete;
                all.only_in_bins &= thread.only_in_bins;
                all.filed = all.filed.take().zip(thread.filed).map(|(mut all, held)| {
                    all.retain(|id| held.contains(id));
                    all
                });
            }
        }
        Ok(())
    }

    /// The facts that hold for the whole selection, with the names of [`context`], and the text of
    /// `{ accounts, rows }` for an action that needs each thread. Null when every thread is gone.
    /// Only the threads of one Account have a list of Folders to move to.
    pub fn finish(self) -> (Value, Value) {
        let Some(all) = self.all else {
            return (Value::Null, Value::Null);
        };
        let every = |key: &str| self.accounts.iter().all(|a| a.json[key] == json!(true));
        // -1 when one of the Accounts has no such Folder.
        let folder = |key: &str| {
            let ids = self.accounts.iter().filter_map(|a| a.json[key].as_i64());
            ids.min().unwrap_or(-1)
        };
        let addresses: Vec<_> = self.accounts.iter().map(|a| &a.account.address).collect();
        // The threads can have different folders of one role: such a bin has no id.
        let roles = self
            .bin_roles
            .iter()
            .map(|role| json!({ "id": -1, "role": role }));
        let bins = self
            .bins
            .iter()
            .map(|(id, role)| json!({ "id": id, "role": role }));
        let bins: Vec<Value> = bins.chain(roles).collect();
        let one = (self.accounts.len() == 1).then(|| &self.accounts[0]);
        let facts = json!({
            "count": self.rows.len(), "accountAddresses": addresses,
            "accountId": one.map_or(-1, |a| a.account.id.0),
            "accountName": one.map_or("", |a| a.account.name.as_str()),
            "starred": all.starred, "unread": all.unread,
            "inInbox": all.in_inbox, "inSpam": all.in_spam,
            "canArchive": every("canArchive"),
            "archiveGone": self.accounts.iter().any(|a| a.json["archiveGone"] == json!(true)),
            "canDelete": all.can_delete, "bins": bins, "onlyInBins": all.only_in_bins,
            "inboxId": folder("inboxId"), "spamId": folder("spamId"),
            "folders": one.map_or(json!([]), AccountFacts::choices),
            "canAdd": one.is_some() && all.filed.is_some(),
            "filed": all.filed.unwrap_or_default(),
        });
        // An action on threads of more than one Account needs only the folders with a role.
        let folders = |a: &AccountFacts| -> Value {
            let named = a
                .choices
                .iter()
                .filter(|c| one.is_some() || !c.role.is_empty());
            named
                .map(|c| json!({ "id": c.id, "role": c.role, "label": c.label }))
                .collect()
        };
        let accounts: serde_json::Map<String, Value> = self
            .accounts
            .iter()
            .map(|a| {
                let facts = with(a.json.clone(), json!({ "folders": folders(a) }));
                (a.account.id.0.to_string(), facts)
            })
            .collect();
        (facts, json!({ "accounts": accounts, "rows": self.rows }))
    }
}

/// For each thread whether "Delete forever" takes all its mail, by its id. It reads thread after
/// thread, as [`Selection`].
pub struct OnlyInBins {
    accounts: Vec<Account>,
    folders: HashMap<AccountId, (Vec<Folder>, Bins)>,
    found: serde_json::Map<String, Value>,
}

impl OnlyInBins {
    pub fn new(accounts: Vec<Account>) -> Self {
        Self {
            accounts,
            folders: HashMap::new(),
            found: serde_json::Map::new(),
        }
    }

    pub fn add(&mut self, store: &dyn Store, id: ThreadId) -> Result<()> {
        let messages = messages_of(store, id)?.unwrap_or_default();
        let only = match account_of(&messages, &self.accounts) {
            None => false,
            Some(account) => {
                let (folders, bins) = match self.folders.entry(account.id) {
                    Entry::Occupied(known) => known.into_mut(),
                    Entry::Vacant(new) => {
                        let folders = store.folders(account.id)?;
                        let bins = hyperbox_sync::bins(&folders);
                        new.insert((folders, bins))
                    }
                };
                held(&messages, folders, bins, account.semantics.no_folder).1
            }
        };
        self.found.insert(id.0.to_string(), json!(only));
        Ok(())
    }

    pub fn finish(self) -> Value {
        Value::Object(self.found)
    }
}

/// The Folder and the role of one of [`held`].
fn bin(bin: &Value) -> Option<(FolderId, String)> {
    Some((
        FolderId(bin["id"].as_i64()?),
        bin["role"].as_str()?.to_owned(),
    ))
}

/// The seen messages at and after the chosen message in the thread's reading order.
pub fn unread_targets(
    messages: &[(MessageMeta, MessageBody)],
    start: MessageId,
) -> Result<Vec<MessageId>> {
    let index = messages
        .iter()
        .position(|(m, _)| m.id == start)
        .ok_or_else(|| Error::NotFound("This message is no longer in this thread.".into()))?;
    Ok(messages[index..]
        .iter()
        .filter(|(m, _)| m.flags.seen)
        .map(|(m, _)| m.id)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperbox_core::contract::model::{MailBackend, MailSemantics};
    use hyperbox_core::contract::source::{FolderRights, RemoteFolder};
    use hyperbox_store::SqliteStore;

    fn folder(id: i64, name: &str, role: Option<FolderRole>) -> Folder {
        Folder {
            id: FolderId(id),
            account: AccountId(1),
            name: name.into(),
            remote_id: name.into(),
            role,
            parent: None,
            holds_mail: true,
            hidden: false,
            order: None,
            rights: FolderRights::all(),
        }
    }

    /// The path, the role and the reason of each folder that the picker can name.
    fn named(folders: &[Folder], account: &Account, unopened: &[i64]) -> Vec<String> {
        let known = Known {
            unopened: unopened.iter().map(|id| FolderId(*id)).collect(),
            ..Known::default()
        };
        choices(folders, account, &known)
            .into_iter()
            .map(|c| format!("{}:{}:{}", c.path.join(" > "), c.role, c.off))
            .collect()
    }

    #[test]
    fn the_folders_of_a_move_are_in_the_order_of_the_sidebar_with_their_whole_path() {
        let account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        let inside = |parent, folder| Folder {
            parent: Some(FolderId(parent)),
            ..folder
        };
        let folders = [
            folder(1, "Folder 10", None),
            folder(2, "Folder 2", None),
            inside(2, folder(3, "a/b", None)),
            folder(4, "Clients", None),
            inside(4, folder(5, "2026", None)),
            folder(6, "Trash", Some(FolderRole::Trash)),
            folder(7, "Inbox", Some(FolderRole::Inbox)),
            // Over IMAP, someone made this mailbox.
            folder(8, "CATEGORY_Personal", None),
        ];
        assert_eq!(
            named(&folders, &account, &[]),
            [
                "Inbox:inbox:",
                "Trash:trash:",
                "CATEGORY_Personal::",
                "Clients::",
                "Clients > 2026::",
                "Folder 2::",
                "Folder 2 > a/b::",
                "Folder 10::",
            ]
        );
    }

    #[test]
    fn the_path_of_a_folder_of_a_move_starts_at_its_top_row_in_the_sidebar() {
        let account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        let inside = |parent, folder| Folder {
            parent: Some(FolderId(parent)),
            ..folder
        };
        // A server that keeps all folders in the Inbox.
        let folders = [
            folder(1, "Inbox", Some(FolderRole::Inbox)),
            inside(1, folder(2, "Archive", Some(FolderRole::Archive))),
            inside(2, folder(3, "2026", None)),
            inside(1, folder(4, "Clients", None)),
        ];
        assert_eq!(
            named(&folders, &account, &[]),
            [
                "Inbox:inbox:",
                "Archive:archive:",
                "Inbox > Clients::",
                "Archive > 2026::",
            ]
        );
    }

    #[test]
    fn a_folder_that_no_mail_can_move_to_says_why() {
        let account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        let mut shared = folder(1, "Shared", None);
        shared.rights.add_mail = false;
        let mut place = folder(2, "Place", None);
        place.holds_mail = false;
        let mut below = folder(3, "Below", None);
        below.parent = Some(place.id);
        let folders = [
            shared,
            place,
            below,
            folder(4, "Broken", None),
            folder(5, "Sent", Some(FolderRole::Sent)),
            folder(6, "Drafts", Some(FolderRole::Drafts)),
        ];
        assert_eq!(
            named(&folders, &account, &[4]),
            [
                "Sent:sent:never",
                "Drafts:drafts:never",
                "Broken::unopened",
                "Place > Below::",
                "Shared::readOnly",
            ]
        );
    }

    #[test]
    fn a_move_names_the_folders_that_the_sidebar_hides() {
        let account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        let mut bills = folder(2, "Bills", None);
        bills.hidden = true;
        let mut sent = folder(3, "Sent", Some(FolderRole::Sent));
        sent.hidden = true;
        let hidden: Vec<_> = choices(
            &[folder(1, "Travel", None), bills, sent],
            &account,
            &Known::default(),
        )
        .into_iter()
        .filter(|c| c.hidden)
        .map(|c| c.path)
        .collect();
        assert_eq!(hidden, [["Bills"]]);
    }

    #[test]
    fn a_thread_says_where_the_messages_that_can_move_are() {
        let places = [&["INBOX"][..], &["INBOX"], &["Travel"], &["Trash"]];
        let world = World::new(&places.map(|names| (0, names, true, false)));
        let id = |name| world.folder(0, name).0;
        // One thread with all of them.
        let messages: Vec<_> = world
            .threads
            .iter()
            .flat_map(|t| world.store.thread(*t).unwrap())
            .collect();
        let account = &world.accounts[0];
        let of = AccountFacts::read(&world.store, account, &Known::default()).unwrap();
        assert_eq!(
            ThreadFacts::new(&of, &messages).mail,
            [
                json!({"first": true, "in": [id("INBOX")]}),
                json!({"first": true, "in": [id("Travel")]}),
                json!({"first": false, "in": [id("Trash")]}),
            ]
        );
    }

    #[test]
    fn a_thread_can_be_deleted_until_all_its_messages_are_in_trash_or_spam() {
        let mut store = SqliteStore::in_memory().unwrap();
        let mut account = crate::service::gmail_api_account("me@example.com", "Work", 2);
        account.id = store.add_account(&account).unwrap();
        let remote = |id: &str, role| RemoteFolder::new(id, id, Some(role));
        let folders = store
            .set_folders(
                account.id,
                &[
                    remote("INBOX", FolderRole::Inbox),
                    remote("TRASH", FolderRole::Trash),
                    remote("SPAM", FolderRole::Spam),
                ],
            )
            .unwrap();
        let id = |role| folders.iter().find(|f| f.role == Some(role)).unwrap().id;
        let (inbox, trash, spam) = (
            id(FolderRole::Inbox),
            id(FolderRole::Trash),
            id(FolderRole::Spam),
        );
        let (mut meta, body) = hyperbox_mime::parse(
            b"From: a@example.com\r\nTo: me@example.com\r\nSubject: Plans\r\n\r\nMail",
            account.id,
            "a",
            Some(1),
        )
        .unwrap();
        for (n, (folders, expected)) in [
            (vec![vec![inbox]], true),
            (vec![vec![trash], vec![inbox]], true),
            (vec![vec![spam], vec![inbox]], true),
            (vec![vec![trash], vec![]], true),
            (vec![vec![trash], vec![trash]], false),
            (vec![vec![trash], vec![spam]], false),
        ]
        .into_iter()
        .enumerate()
        {
            meta.provider_thread = Some(format!("thread{n}"));
            let mut last = None;
            for (i, message) in folders.iter().enumerate() {
                meta.remote_id = format!("{n}-{i}");
                meta.folders = message.clone();
                last = Some(store.upsert_message(&meta, &body).unwrap());
            }
            let (thread, _, _) = store.message(last.unwrap()).unwrap();
            assert_eq!(store.thread(thread).unwrap().len(), folders.len());
            let menu = context(
                &store,
                thread,
                std::slice::from_ref(&account),
                &Known::default(),
            )
            .unwrap();
            assert_eq!(menu["canDelete"], expected, "{folders:?}");
        }
    }

    #[test]
    fn a_thread_names_its_messages_in_trash_and_in_spam_for_the_permanent_delete() {
        let mut store = SqliteStore::in_memory().unwrap();
        let mut account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        account.id = store.add_account(&account).unwrap();
        let remote = |id: &str, role| RemoteFolder::new(id, id, role);
        let folders = [
            remote("INBOX", Some(FolderRole::Inbox)),
            remote("Trash", Some(FolderRole::Trash)),
            remote("Spam", Some(FolderRole::Spam)),
            remote("Shared", None),
        ];
        let folders = store.set_folders(account.id, &folders).unwrap();
        let id = |name: &str| folders.iter().find(|f| f.name == name).unwrap().id;
        let (inbox, trash, spam, shared) = (id("INBOX"), id("Trash"), id("Spam"), id("Shared"));
        let (mut meta, body) = hyperbox_mime::parse(
            b"From: a@example.com\r\nTo: me@example.com\r\nSubject: Plans\r\n\r\nMail",
            account.id,
            "a",
            Some(1),
        )
        .unwrap();
        // The Folders of each message; for each bin the messages (by place) and `others`; and
        // whether the thread has no other mail.
        type Bins = Vec<(FolderId, Vec<usize>, bool)>;
        let cases: Vec<(Vec<Vec<FolderId>>, Bins, bool)> = vec![
            (vec![vec![inbox]], vec![], false),
            (vec![vec![trash]], vec![(trash, vec![0], false)], true),
            (
                vec![vec![trash], vec![inbox], vec![trash]],
                vec![(trash, vec![0, 2], true)],
                false,
            ),
            (
                vec![vec![trash], vec![spam]],
                vec![(trash, vec![0], true), (spam, vec![1], true)],
                true,
            ),
            (
                vec![vec![trash, shared]],
                vec![(trash, vec![0], true)],
                false,
            ),
            // Archived in Gmail: in no Folder, and still there.
            (vec![vec![spam], vec![]], vec![(spam, vec![0], true)], false),
        ];
        let with_folders = Account {
            // As on Fastmail: a Message in several folders, which stays in the others.
            semantics: MailSemantics {
                many_folders: true,
                ..MailSemantics::folders()
            },
            ..account.clone()
        };
        account.semantics = MailSemantics::gmail();
        // Its other labels go with the Message.
        let labelled = (
            vec![vec![trash, shared]],
            vec![(trash, vec![0], false)],
            false,
        );
        let one_stays = (
            vec![vec![trash, shared], vec![shared]],
            vec![(trash, vec![0], true)],
            false,
        );
        let cases = cases.into_iter().map(|case| (&with_folders, case));
        let cases = cases.chain([(&account, labelled), (&account, one_stays)]);
        for (n, (account, (places, expected, only))) in cases.enumerate() {
            meta.provider_thread = Some(format!("thread{n}"));
            let mut ids = Vec::new();
            for (i, folders) in places.iter().enumerate() {
                meta.remote_id = format!("{n}-{i}");
                meta.message_id = Some(format!("{n}-{i}@example.com"));
                meta.folders = folders.clone();
                ids.push(store.upsert_message(&meta, &body).unwrap());
            }
            let (thread, _, _) = store.message(ids[0]).unwrap();
            assert_eq!(store.thread(thread).unwrap().len(), places.len());
            let menu = context(
                &store,
                thread,
                std::slice::from_ref(account),
                &Known::default(),
            )
            .unwrap();
            let bins: Bins = menu["bins"]
                .as_array()
                .unwrap()
                .iter()
                .map(|bin| {
                    let messages = bin["messages"].as_array().unwrap().iter();
                    let place = |m: &Value| ids.iter().position(|id| Some(id.0) == m.as_i64());
                    let mut places: Vec<_> = messages.map(|m| place(m).unwrap()).collect();
                    places.sort();
                    let id = FolderId(bin["id"].as_i64().unwrap());
                    let role = if id == trash { "trash" } else { "spam" };
                    assert_eq!(bin["role"], role);
                    (id, places, bin["others"].as_bool().unwrap())
                })
                .collect();
            assert_eq!(bins, expected, "{places:?}");
            assert_eq!(menu["onlyInBins"], only, "{places:?}");
            assert_eq!(menu["provider"], "Gmail");
        }
    }

    #[test]
    fn mail_on_a_server_that_hyperbox_does_not_know_is_with_the_account() {
        let mut account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        account.profile = ProfileId::Generic;
        let MailBackend::Imap(server) = &mut account.mail.backend else {
            panic!("a new Gmail account uses IMAP");
        };
        server.host = "mail.example.com".into();
        assert_eq!(provider(&account), "Work");
        account.profile = ProfileId::Microsoft;
        account.address = "me@outlook.com".into();
        assert_eq!(provider(&account), "Outlook");
    }

    #[test]
    fn the_archive_id_is_the_folder_that_the_archive_mailbox_lists() {
        let folder = |id: &str, role| RemoteFolder::new(id, id, role);
        for (role, chosen, listed) in [
            (Some(FolderRole::Archive), None, Some("Archive")),
            (Some(FolderRole::Archive), Some("Done"), Some("Done")),
            // Without the role the mailbox lists the mail outside the others, whatever the name.
            (None, None, None),
        ] {
            let mut store = SqliteStore::in_memory().unwrap();
            let mut account =
                crate::service::google_account("me@example.com".into(), "Work".into(), 1);
            let choice = chosen.map(|id: &str| archive::Choice {
                id: id.into(),
                name: id.into(),
            });
            account.settings = archive::with_choice(&account.settings, choice.as_ref());
            account.id = store.add_account(&account).unwrap();
            let folders = store
                .set_folders(account.id, &[folder("Archive", role), folder("Done", None)])
                .unwrap();
            let (meta, body) = hyperbox_mime::parse(
                b"From: a@example.com\r\nTo: me@example.com\r\nSubject: Plans\r\n\r\nMail",
                account.id,
                "a",
                Some(1),
            )
            .unwrap();
            let message = store.upsert_message(&meta, &body).unwrap();
            let (thread, _, _) = store.message(message).unwrap();
            let menu = context(&store, thread, &[account], &Known::default()).unwrap();
            let id = listed.map_or(-1, |name| {
                folders.iter().find(|f| f.name == name).unwrap().id.0
            });
            assert_eq!(menu["archiveId"], id, "{listed:?}");
        }
    }

    #[test]
    fn menus_use_the_target_thread_and_leave_its_read_state_alone() {
        let mut store = SqliteStore::in_memory().unwrap();
        let mut account = crate::service::gmail_api_account("me@example.com", "Work", 2);
        account.id = store.add_account(&account).unwrap();
        let remote = |id: &str, name: &str, role| RemoteFolder::new(id, name, role);
        let no_mail = |mut folder: RemoteFolder| {
            folder.rights.add_mail = false;
            folder
        };
        let year = RemoteFolder {
            parent: Some("Label_1".into()),
            ..remote("Label_2", "2026", None)
        };
        let folders = store
            .set_folders(
                account.id,
                &[
                    remote("INBOX", "Inbox", Some(FolderRole::Inbox)),
                    year,
                    remote("Label_1", "Travel", None),
                    remote("Label_3", "Bills", None),
                    remote("CATEGORY_SOCIAL", "Social", None),
                    no_mail(remote("SENT", "Sent", Some(FolderRole::Sent))),
                    no_mail(remote("DRAFT", "Drafts", Some(FolderRole::Drafts))),
                ],
            )
            .unwrap();
        let id = |name: &str| folders.iter().find(|f| f.name == name).unwrap().id;
        let (inbox, travel) = (id("Inbox"), id("Travel"));
        let (mut meta, body) = hyperbox_mime::parse(b"From: Alice <a@example.com>\r\nTo: me@example.com, b@example.com\r\nSubject: Plans\r\n\r\nMail", account.id, "a", Some(1)).unwrap();
        meta.folders = vec![inbox];
        meta.provider_thread = Some("thread1".into());
        let first = store.upsert_message(&meta, &body).unwrap();
        meta.from.email = account.address.clone();
        meta.to[0].email = "a@example.com".into();
        meta.remote_id = "b".into();
        meta.date = 2;
        meta.flags.seen = true;
        meta.flags.starred = true;
        let last = store.upsert_message(&meta, &body).unwrap();
        let (thread, _, _) = store.message(last).unwrap();
        let before = store.thread(thread).unwrap();

        let menu = context(
            &store,
            thread,
            std::slice::from_ref(&account),
            &Known::default(),
        )
        .unwrap();
        assert_eq!(menu["newest"], last.0);
        assert_eq!(menu["fromAddress"], "a@example.com");
        assert_eq!(menu["unread"], true);
        assert_eq!(menu["starred"], true);
        assert_eq!(
            menu["canReplyAll"], false,
            "both recipients are already in To"
        );
        assert_eq!(menu["canReplyList"], false);
        assert_eq!(
            menu["folders"],
            json!([
                {"id": inbox, "path": ["Inbox"], "role": "inbox", "hidden": false, "off": "", "label": false},
                {"id": id("Sent"), "path": ["Sent"], "role": "sent", "hidden": false, "off": "never", "label": false},
                {"id": id("Drafts"), "path": ["Drafts"], "role": "drafts", "hidden": false, "off": "never", "label": false},
                {"id": id("Bills"), "path": ["Bills"], "role": "", "hidden": false, "off": "", "label": false},
                {"id": travel, "path": ["Travel"], "role": "", "hidden": false, "off": "", "label": false},
                {"id": id("2026"), "path": ["Travel", "2026"], "role": "", "hidden": false, "off": "", "label": false}
            ])
        );
        assert_eq!(unread_targets(&before, first).unwrap(), [last]);
        assert!(unread_targets(&before, MessageId(-1)).is_err());
        assert_eq!(
            context(&store, ThreadId(-1), &[account], &Known::default()).unwrap(),
            Value::Null
        );
        assert_eq!(store.thread(thread).unwrap(), before);
    }

    /// Two Accounts with the same Folders, and a message in it for each of `mail`: the Account
    /// (0 or 1), the Folders by name, and whether it is read and starred.
    type Mail<'a> = (usize, &'a [&'a str], bool, bool);

    struct World {
        store: SqliteStore,
        accounts: Vec<Account>,
        folders: Vec<Vec<Folder>>,
        threads: Vec<ThreadId>,
    }

    impl World {
        fn new(mail: &[Mail]) -> Self {
            let mut store = SqliteStore::in_memory().unwrap();
            let remote = |id: &str, role| RemoteFolder::new(id, id, role);
            let listing = [
                remote("INBOX", Some(FolderRole::Inbox)),
                remote("Archive", Some(FolderRole::Archive)),
                remote("Trash", Some(FolderRole::Trash)),
                remote("Spam", Some(FolderRole::Spam)),
                remote("Travel", None),
                remote("Labels/Blue", None),
                RemoteFolder {
                    parent: Some("Trash".into()),
                    ..remote("Old", None)
                },
                RemoteFolder {
                    parent: Some("Old".into()),
                    ..remote("June", None)
                },
            ];
            let (mut accounts, mut folders) = (Vec::new(), Vec::new());
            for address in ["me@example.com", "work@example.com"] {
                let mut account = crate::service::google_account(address.into(), address.into(), 1);
                account.semantics = MailSemantics::folders();
                account.id = store.add_account(&account).unwrap();
                folders.push(store.set_folders(account.id, &listing).unwrap());
                accounts.push(account);
            }
            let mut world = Self {
                store,
                accounts,
                folders,
                threads: Vec::new(),
            };
            for (n, &(at, names, seen, starred)) in mail.iter().enumerate() {
                let text =
                    b"From: a@example.com\r\nTo: me@example.com\r\nSubject: Plans\r\n\r\nMail";
                let id = world.accounts[at].id;
                let (mut meta, body) =
                    hyperbox_mime::parse(text, id, &n.to_string(), Some(1)).unwrap();
                meta.message_id = Some(format!("{n}@example.com"));
                meta.provider_thread = Some(n.to_string());
                meta.folders = names.iter().map(|name| world.folder(at, name)).collect();
                (meta.flags.seen, meta.flags.starred) = (seen, starred);
                let message = world.store.upsert_message(&meta, &body).unwrap();
                let (thread, _, _) = world.store.message(message).unwrap();
                world.threads.push(thread);
            }
            world
        }

        fn folder(&self, account: usize, name: &str) -> FolderId {
            let mut folders = self.folders[account].iter();
            folders.find(|f| f.name == name).unwrap().id
        }

        fn selection(&self) -> (Value, Value) {
            let mut selection = Selection::new(self.accounts.clone(), Known::default());
            for &id in &self.threads {
                selection.add(&self.store, id).unwrap();
            }
            selection.finish()
        }
    }

    #[test]
    fn only_a_label_can_come_to_mail_of_proton() {
        let labeled = (0, &["INBOX", "Labels/Blue"][..], true, true);
        let plain = (0, &["Travel"][..], true, true);
        let trash = (0, &["Trash"][..], true, true);
        for (profile, mail, can_add, filed) in [
            (
                ProfileId::Proton,
                vec![labeled],
                true,
                vec!["INBOX", "Labels/Blue"],
            ),
            (ProfileId::Proton, vec![labeled, plain], true, vec![]),
            (ProfileId::Proton, vec![labeled, trash], false, vec![]),
            // A folder with this name in any other account.
            (ProfileId::Generic, vec![labeled], false, vec![]),
        ] {
            let mut world = World::new(&mail);
            for account in &mut world.accounts {
                account.profile = profile;
            }
            let ids: Vec<_> = filed.iter().map(|name| world.folder(0, name)).collect();
            let (facts, _) = world.selection();
            assert_eq!(facts["canAdd"], can_add, "{profile:?} {mail:?}");
            if can_add {
                assert_eq!(facts["filed"], json!(ids), "{profile:?} {mail:?}");
            }
            let labels: Vec<&Value> = facts["folders"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|f| f["label"] == true)
                .map(|f| &f["id"])
                .collect();
            let blue = json!(world.folder(0, "Labels/Blue"));
            let wanted = if profile == ProfileId::Proton {
                vec![&blue]
            } else {
                vec![]
            };
            assert_eq!(labels, wanted, "{profile:?} {mail:?}");
        }
    }

    #[test]
    fn threads_of_one_account_with_several_folders_can_get_one_more() {
        let inbox = &["INBOX"][..];
        let both = &["INBOX", "Travel"][..];
        for (mail, labels, can_add, filed) in [
            (
                vec![(0, both, true, true)],
                true,
                true,
                vec!["INBOX", "Travel"],
            ),
            (vec![(0, both, true, true)], false, false, vec![]),
            (vec![(0, &["Trash"], true, true)], true, false, vec![]),
            (vec![(0, &["Spam"], true, true)], true, false, vec![]),
            // The folders that hold each of them.
            (
                vec![(0, both, true, true), (0, inbox, true, true)],
                true,
                true,
                vec!["INBOX"],
            ),
            (
                vec![(0, both, true, true), (0, &["Trash"], true, true)],
                true,
                false,
                vec![],
            ),
            (
                vec![(0, both, true, true), (1, both, true, true)],
                true,
                false,
                vec![],
            ),
        ] {
            let mut world = World::new(&mail);
            for account in &mut world.accounts {
                account.semantics.many_folders = labels;
            }
            let ids: Vec<_> = filed.iter().map(|name| world.folder(0, name)).collect();
            let (facts, _) = world.selection();
            assert_eq!(facts["canAdd"], can_add, "{mail:?}");
            if can_add {
                assert_eq!(facts["filed"], json!(ids), "{mail:?}");
            }
            if let [thread] = world.threads[..] {
                let facts = context(&world.store, thread, &world.accounts, &Known::default());
                let facts = facts.unwrap();
                assert_eq!(facts["canAdd"], can_add, "{mail:?}");
                assert_eq!(facts["filed"], json!(ids), "{mail:?}");
            }
        }
    }

    #[test]
    fn a_selection_says_what_is_true_of_each_thread() {
        // Read, starred and in the Inbox: `unread` when one is, the others when all are.
        for (mail, unread, starred, inbox, spam) in [
            (
                [(0, &["INBOX"][..], true, true), (0, &["INBOX"], true, true)],
                false,
                true,
                true,
                false,
            ),
            (
                [(0, &["INBOX"], true, true), (0, &["INBOX"], false, false)],
                true,
                false,
                true,
                false,
            ),
            (
                [(0, &["INBOX"], false, false), (0, &["Travel"], true, true)],
                true,
                false,
                false,
                false,
            ),
            (
                [(0, &["Spam"], true, true), (0, &["Spam"], true, false)],
                false,
                false,
                false,
                true,
            ),
            (
                [(0, &["Spam"], true, false), (0, &["INBOX"], true, true)],
                false,
                false,
                false,
                false,
            ),
        ] {
            let (facts, _) = World::new(&mail).selection();
            assert_eq!(facts["count"], 2);
            assert_eq!(facts["unread"], unread, "{mail:?}");
            assert_eq!(facts["starred"], starred, "{mail:?}");
            assert_eq!(facts["inInbox"], inbox, "{mail:?}");
            assert_eq!(facts["inSpam"], spam, "{mail:?}");
        }
    }

    #[test]
    fn a_selection_lists_the_folders_of_one_account_and_none_of_two() {
        let world = World::new(&[
            (0, &["INBOX", "Travel"], true, false),
            (0, &["Travel"], true, false),
        ]);
        let (facts, more) = world.selection();
        assert_eq!(facts["accountId"], world.accounts[0].id.0);
        assert_eq!(facts["accountAddresses"], json!(["me@example.com"]));
        let folders = facts["folders"].as_array().unwrap();
        assert_eq!(folders.len(), 8);
        let inside: Vec<_> = more["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| &r["in"])
            .collect();
        let (inbox, travel) = (world.folder(0, "INBOX"), world.folder(0, "Travel"));
        assert_eq!(*inside[0], json!([inbox, travel]));
        assert_eq!(*inside[1], json!([travel]));

        let world = World::new(&[(0, &["INBOX"], true, false), (1, &["INBOX"], true, false)]);
        let (facts, more) = world.selection();
        assert_eq!(facts["accountId"], -1);
        assert_eq!(
            facts["accountAddresses"],
            json!(["me@example.com", "work@example.com"])
        );
        assert_eq!(facts["folders"], json!([]));
        assert_eq!(facts["inInbox"], true);
        for (at, account) in world.accounts.iter().enumerate() {
            let own = &more["accounts"][account.id.0.to_string()];
            assert_eq!(own["inboxId"], world.folder(at, "INBOX").0);
            // An action such as Archive needs these; Travel has no role.
            assert_eq!(own["folders"].as_array().unwrap().len(), 4);
        }
    }

    #[test]
    fn a_selection_names_the_bins_that_hold_mail_of_each_thread() {
        let bins = |mail: &[Mail]| {
            let world = World::new(mail);
            let (facts, _) = world.selection();
            let trash = [0, 1].map(|at| world.folder(at, "Trash").0);
            let bins = facts["bins"].as_array().unwrap().iter().map(|bin| {
                let id = bin["id"].as_i64().unwrap();
                let account = trash.iter().position(|t| *t == id);
                (account, bin["role"].as_str().unwrap().to_owned())
            });
            (bins.collect::<Vec<_>>(), facts["onlyInBins"].clone())
        };
        let trash = |account| (account, "trash".to_owned());
        assert_eq!(
            bins(&[(0, &["Trash"], true, false), (0, &["Trash"], true, false)]),
            (vec![trash(Some(0)), trash(None)], json!(true))
        );
        // The Trash of two Accounts: the role is the same, the Folder is not.
        assert_eq!(
            bins(&[(0, &["Trash"], true, false), (1, &["Trash"], true, false)]),
            (vec![trash(None)], json!(true))
        );
        assert_eq!(
            bins(&[(0, &["Trash"], true, false), (0, &["Spam"], true, false)]),
            (vec![], json!(true))
        );
        assert_eq!(
            bins(&[(0, &["Trash"], true, false), (0, &["INBOX"], true, false)]),
            (vec![], json!(false))
        );
    }

    /// The engine deletes an email out of one folder inside Trash, and Trash goes first.
    #[test]
    fn delete_forever_covers_the_mail_in_a_folder_inside_trash() {
        for (places, bins, only, can_delete) in [
            (&["Old"][..], &["Old"][..], true, false),
            (&["June"], &["June"], true, false),
            // As on Fastmail: a Message in several folders.
            (&["June", "Travel"], &["June"], false, false),
            (&["Trash", "Old"], &["Trash"], false, false),
            (&["Old", "June"], &[], false, true),
        ] {
            let world = World::new(&[(0, places, true, false)]);
            let id = world.threads[0];
            let facts = context(&world.store, id, &world.accounts, &Known::default()).unwrap();
            let held: Vec<_> = facts["bins"].as_array().unwrap().iter().collect();
            let ids: Vec<_> = held.iter().map(|bin| bin["id"].as_i64().unwrap()).collect();
            let wanted: Vec<_> = bins.iter().map(|name| world.folder(0, name).0).collect();
            assert_eq!(ids, wanted, "{places:?}");
            assert_eq!(facts["onlyInBins"], only, "{places:?}");
            assert_eq!(facts["canDelete"], can_delete, "{places:?}");
            let (selected, _) = world.selection();
            assert_eq!(selected["onlyInBins"], only, "{places:?}");
            let mut found = OnlyInBins::new(world.accounts.clone());
            found.add(&world.store, id).unwrap();
            assert_eq!(found.finish()[id.0.to_string()], only, "{places:?}");
        }
        let world = World::new(&[(0, &["Old"], true, false), (0, &["Old"], true, false)]);
        let (facts, _) = world.selection();
        let old = world.folder(0, "Old");
        assert_eq!(facts["bins"][0], json!({ "id": old, "role": "" }));
    }

    #[test]
    fn no_mail_moves_to_a_folder_that_hyperbox_deletes() {
        let account = crate::service::google_account("me@example.com".into(), "Work".into(), 1);
        let folders = [folder(1, "Travel", None), folder(2, "Old", None)];
        let known = Known {
            deleted: HashSet::from([FolderId(2)]),
            ..Known::default()
        };
        let names = choices(&folders, &account, &known);
        let names: Vec<_> = names.into_iter().map(|c| c.path).collect();
        assert_eq!(names, [["Travel"]]);
    }

    #[test]
    fn a_thread_that_is_gone_is_not_in_the_selection() {
        let mut world = World::new(&[(0, &["Trash"], true, true), (0, &["INBOX"], true, true)]);
        let mut only = OnlyInBins::new(world.accounts.clone());
        let gone = ThreadId(99);
        for id in [world.threads[0], world.threads[1], gone] {
            only.add(&world.store, id).unwrap();
        }
        let (first, second) = (world.threads[0].0, world.threads[1].0);
        let expected: serde_json::Map<String, Value> =
            [(first, true), (second, false), (99, false)]
                .into_iter()
                .map(|(id, only)| (id.to_string(), json!(only)))
                .collect();
        assert_eq!(only.finish(), Value::Object(expected));

        world.threads.push(gone);
        assert_eq!(world.selection().0["count"], 2);
        world.threads = vec![gone];
        assert_eq!(world.selection(), (Value::Null, Value::Null));
    }
}
