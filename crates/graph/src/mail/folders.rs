//! The mail folders of the mailbox: `mailFolders` and, below each folder that has some, its
//! `childFolders`, page by page. The parent of a folder is the one whose children named it.
//! Graph v1.0 names no role on a folder, so the roles come from the well-known names
//! (`GET mailFolders/inbox`, …), read once per `GraphMail`: the id of a well-known folder never
//! changes.
//!
//! Left out, with everything inside: search folders (their mail is in other folders too), the
//! Outbox (Hyperbox has its own), Sync Issues (Outlook's conflict copies of other mail),
//! Conversation History (chats), and the folders whose container class says that they are not
//! for mail ([`NOT_MAIL`]). A folder with no class or an unknown one stays: a wrong folder in the
//! list is a small fault, a hidden mail folder is a large one.
//!
//! Microsoft documents the class for one folder, not for a list. When Graph refuses a list that
//! asks for it, the same list is read without it. After a 4xx so are the next ones of this
//! `GraphMail`; after a server error the next sync asks again, and then once an hour.
//!
//! The engine removes a folder that is not in the list, with its mail. So a list that Graph gave
//! only in part is never shown as a whole one: a folder whose children Graph refuses keeps the
//! ones of the last list, and without a last list there is no list.
//!
//! Only [`GraphMail::list_folders`] asks Graph, and only when something changed
//! (`folder_changes.rs`). The rest of a sync uses [`GraphMail::last_folders`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use hyperbox_core::contract::model::FolderRole;
use hyperbox_core::contract::source::{FolderRights, RemoteFolder};
use hyperbox_core::{bins, contract, new_folder};
use hyperbox_net::{Answer, Lane};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::GraphMail;
use super::folder_changes::{Followed, Told};
use crate::api::{self, Body, Request};
use crate::error::{self, Asked, Result};

/// Folders of one mailbox before Graph is called broken (a link loop, a cycle).
pub(super) const MAX_FOLDERS: usize = 5_000;
/// Folders per page of a list.
const LIST_PAGE: &str = "100";
const FIELDS: &str = "id,displayName,parentFolderId,childFolderCount";
/// The container class of a folder (`PidTagContainerClass`).
const CLASS: u32 = 0x3613;
const EXPAND_CLASS: &str = "singleValueExtendedProperties($filter=id eq 'String 0x3613')";
/// The lists read in full after a refused `mailFolders/delta`, before it is asked again. At one
/// sync a minute this is an hour: a mailbox that is full stays full for longer than one sync.
const LISTS_WITHOUT_DELTA: u32 = 60;
/// The syncs without the classes after two server errors in a row: an hour too.
const SYNCS_WITHOUT_CLASSES: u32 = 60;

/// The well-known names with a role.
const ROLES: [(&str, FolderRole); 6] = [
    ("inbox", FolderRole::Inbox),
    ("sentitems", FolderRole::Sent),
    ("drafts", FolderRole::Drafts),
    ("deleteditems", FolderRole::Trash),
    ("junkemail", FolderRole::Spam),
    ("archive", FolderRole::Archive),
];
const OUTBOX: &str = "outbox";
/// The folder around the top level.
const TOP: &str = "msgfolderroot";
/// The well-known names that are not synced, with the folders below them.
const SKIPPED: [&str; 2] = [OUTBOX, "syncissues"];
/// The chats of Skype: not synced too.
const CONVERSATIONS: &str = "conversationhistory";
/// Snoozed: mail, whatever its class says.
const SNOOZED: &str = "scheduled";

/// The classes of folders without mail, each with everything below it (`IPF.Appointment` and
/// `IPF.Appointment.Birthday`).
const NOT_MAIL: [&str; 9] = [
    "IPF.Appointment",
    "IPF.Contact",
    "IPF.Task",
    "IPF.Journal",
    "IPF.StickyNote",
    "IPF.Configuration",
    "IPF.Files",
    "IPF.ShortcutFolder",
    "IPF.SkypeTeams.Message",
];

/// What the person may do in a well-known folder.
const KNOWN_FOLDER: FolderRights = FolderRights {
    rename: false,
    delete: false,
    ..FolderRights::all()
};

/// The ids of the well-known folders the mailbox has.
#[derive(Debug, Clone, Default)]
pub(crate) struct WellKnown {
    roles: HashMap<String, FolderRole>,
    skipped: HashSet<String>,
    snoozed: Option<String>,
    /// Graph did not know the name of the Outbox: the mailbox can still have one.
    outbox_by_name: bool,
}

/// What this `GraphMail` keeps of its folder lists.
#[derive(Debug, Default)]
pub(crate) struct Memory {
    last: Option<Arc<Listed>>,
    /// The place in the folder changes just before `last`.
    followed: Option<Followed>,
    /// Lists to read before the delta is asked again.
    without_delta: u32,
    ask_classes: AskClasses,
    /// The classes that Graph gave: a list without them leaves out the same folders.
    classes: HashMap<String, String>,
}

/// Whether a list asks for the classes of its folders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum AskClasses {
    #[default]
    Yes,
    /// Again, after a server error: this list is read also when nothing changed.
    Again,
    /// Not now: after a server error, this many syncs go by before it asks again.
    Rest(u32),
    /// Graph refused them (a 4xx): never again in this `GraphMail`.
    Never,
}

impl AskClasses {
    fn now(self) -> bool {
        matches!(self, Self::Yes | Self::Again)
    }

    /// At the start of a sync: `true` when it is time to ask again.
    fn is_due(&mut self) -> bool {
        *self = match *self {
            Self::Rest(0) => Self::Again,
            Self::Rest(left) => Self::Rest(left - 1),
            other => other,
        };
        *self == Self::Again
    }

    /// Graph gave the list only without the classes, after this answer to one with them. One
    /// server error can be a short fault, so the next sync asks again; after two, a rest.
    fn failed(&mut self, status: StatusCode) {
        *self = match self {
            _ if status.is_client_error() => Self::Never,
            Self::Again => Self::Rest(SYNCS_WITHOUT_CLASSES),
            _ => Self::Rest(0),
        };
    }
}

#[derive(Debug)]
pub(crate) struct Listed {
    pub(crate) folders: Vec<RemoteFolder>,
    /// Graph gave every part of it.
    whole: bool,
}

/// A folder as a list or a delta gives it. A value of a wrong type is as a missing one: an
/// account must not stop for it.
#[derive(Debug)]
pub(super) struct Row {
    pub(super) id: String,
    pub(super) name: Option<String>,
    pub(super) parent: Option<String>,
    pub(super) children: Option<u64>,
    search: bool,
    class: Option<String>,
}

impl Row {
    /// `None` without an id.
    pub(super) fn read(item: &Value) -> Option<Self> {
        let text = |name| item.get(name).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            id: text("id").filter(|id| !id.is_empty())?,
            name: text("displayName"),
            parent: text("parentFolderId"),
            children: item.get("childFolderCount").and_then(Value::as_u64),
            search: text("@odata.type")
                .is_some_and(|t| t.eq_ignore_ascii_case("#microsoft.graph.mailSearchFolder")),
            class: class(item),
        })
    }
}

/// The container class in the extended properties of `item`. Graph can write the id of a
/// property in another form ("String 0x1a" for "String 0x001A"), so its number counts.
fn class(item: &Value) -> Option<String> {
    let properties = item.get("singleValueExtendedProperties")?.as_array()?;
    properties.iter().find_map(|property| {
        let (kind, tag) = property.get("id")?.as_str()?.split_once(' ')?;
        let hex = tag.strip_prefix("0x").or_else(|| tag.strip_prefix("0X"))?;
        let ours = kind.eq_ignore_ascii_case("string") && u32::from_str_radix(hex, 16) == Ok(CLASS);
        let value = property.get("value")?.as_str()?;
        ours.then(|| value.to_owned())
    })
}

fn is_not_mail(class: &str) -> bool {
    NOT_MAIL.iter().any(|not| {
        class
            .split_at_checked(not.len())
            .is_some_and(|(start, rest)| {
                start.eq_ignore_ascii_case(not) && (rest.is_empty() || rest.starts_with('.'))
            })
    })
}

/// The folder itself is gone. Another 404 says nothing of it.
fn is_gone(answer: &Answer) -> bool {
    answer.status == StatusCode::GONE || error::is_item_not_found(answer.status, &answer.body)
}

/// A refused sign-in, a busy Graph or a cut answer: no other request does better now.
pub(super) fn is_about_the_account(answer: &Answer) -> bool {
    let busy = [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
    ];
    answer.status == StatusCode::UNAUTHORIZED
        || answer.busy.is_some()
        || answer.cut
        || busy.contains(&answer.status)
}

impl WellKnown {
    fn leaves_out(&self, row: &Row, class: Option<&str>, top: bool) -> bool {
        if row.search || self.skipped.contains(&row.id) {
            return true;
        }
        if self.is_known(&row.id) {
            return false;
        }
        // The exact name that Graph gives: a folder "OUTBOX" is one that a person made.
        let outbox = self.outbox_by_name && top && row.name.as_deref() == Some("Outbox");
        outbox || class.is_some_and(is_not_mail)
    }

    fn is_known(&self, id: &str) -> bool {
        self.roles.contains_key(id) || self.snoozed.as_deref() == Some(id)
    }

    fn folder(&self, row: &Row, parent: Option<String>) -> RemoteFolder {
        let name = row.name.clone().unwrap_or_default();
        RemoteFolder {
            parent,
            rights: match self.is_known(&row.id) {
                true => KNOWN_FOLDER,
                false => FolderRights::all(),
            },
            ..RemoteFolder::new(row.id.as_str(), name, self.roles.get(&row.id).copied())
        }
    }
}

impl GraphMail {
    /// Every synced folder, the Inbox first, parents before their children.
    pub(crate) async fn list_folders(&self) -> Result<Vec<RemoteFolder>> {
        let (last, followed, classes_due) = {
            let mut memory = self.folders.lock().unwrap();
            let due = memory.ask_classes.is_due();
            (memory.last.clone(), memory.followed.clone(), due)
        };
        let mut place = match (followed, &last) {
            (Some(place), Some(last)) if last.whole => match self.folder_changes(place).await? {
                Told::Same(place) if classes_due => Some(place),
                Told::Same(place) => {
                    self.folders.lock().unwrap().followed = Some(place);
                    return Ok(last.folders.clone());
                }
                Told::Changed(place) => Some(place),
                Told::Expired => self.new_place().await?,
                Told::Refused => {
                    self.rest_from_delta();
                    None
                }
            },
            (Some(place), _) => Some(place),
            (None, _) => self.new_place().await?,
        };
        let known = self.well_known(Lane::Sync).await?;
        let (mut listed, rows) = self.walk(&known, last.as_deref()).await?;
        if let Some(last) = &last {
            self.find_archive(last, &mut listed).await?;
        }
        if let Some(place) = &mut place {
            place.take_list(&rows);
        }
        let folders = listed.folders.clone();
        let mut memory = self.folders.lock().unwrap();
        memory.last = Some(Arc::new(listed));
        memory.followed = place;
        if memory.ask_classes == AskClasses::Again {
            memory.ask_classes = AskClasses::Yes;
        }
        Ok(folders)
    }

    /// The folders of the last list. Asks Graph only when there is none yet.
    pub(crate) async fn last_folders(&self) -> Result<Vec<RemoteFolder>> {
        let last = self.folders.lock().unwrap().last.clone();
        match last {
            Some(last) => Ok(last.folders.clone()),
            None => self.list_folders().await,
        }
    }

    /// Graph refuses a second folder with the name by itself.
    pub(super) async fn make_folder(
        &self,
        parent: Option<&str>,
        name: &str,
    ) -> contract::Result<RemoteFolder> {
        let list = || async { self.list_folders().await.map_err(|e| self.contract(e)) };
        let is_it = |f: &RemoteFolder| f.name == name && f.parent.as_deref() == parent;
        let make = |_| async move {
            let made = self.post_folder(parent, name).await;
            if made.is_err() {
                // The next list reads every folder again: the changes can come later.
                self.folders.lock().unwrap().followed = None;
            }
            made.map_err(|e| new_folder::refused_name(self.contract(e)))
        };
        new_folder::create_once(parent, list, is_it, make).await
    }

    async fn post_folder(&self, parent: Option<&str>, name: &str) -> Result<RemoteFolder> {
        let url = match parent {
            None => self.api.url(&["me", "mailFolders"]),
            Some(id) => self.api.url(&["me", "mailFolders", id, "childFolders"]),
        };
        let folder = json!({ "displayName": name });
        let request = Request::write(Method::POST, url, Some(folder));
        let made: Value = self.api.json(&request).await?;
        let row = Row::read(&made).ok_or_else(error::unreadable)?;
        Ok(RemoteFolder {
            parent: parent.map(str::to_owned),
            ..RemoteFolder::new(row.id, name, None)
        })
    }

    /// The folders inside keep their parent, so one request is all.
    pub(super) async fn rename(&self, id: &str, name: &str) -> contract::Result<RemoteFolder> {
        let list = || async { self.list_folders().await.map_err(|e| self.contract(e)) };
        new_folder::rename_once(id, name, list, || self.send_name(id, name)).await
    }

    async fn send_name(&self, id: &str, name: &str) -> contract::Result<()> {
        let url = self.api.url(&["me", "mailFolders", id]);
        let change = json!({ "displayName": name });
        let request = Request::write(Method::PATCH, url, Some(change));
        let answer = self.api.json(&request).await;
        // The next list reads every folder again: the last one has the old name.
        self.folders.lock().unwrap().followed = None;
        match answer {
            Ok(_) => Ok(()),
            Err(e) => Err(new_folder::refused_name(self.contract(e))),
        }
    }

    /// The folders inside go with it, so one request is all.
    pub(super) async fn put_into(
        &self,
        id: &str,
        parent: Option<&str>,
    ) -> contract::Result<RemoteFolder> {
        let list = || async { self.list_folders().await.map_err(|e| self.contract(e)) };
        let send = || self.send_place(id, parent.unwrap_or(TOP));
        new_folder::move_once(id, parent, list, send).await
    }

    /// The id that the folder has in `place`.
    async fn send_place(&self, id: &str, place: &str) -> contract::Result<String> {
        let url = self.api.url(&["me", "mailFolders", id, "move"]);
        let place = json!({ "destinationId": place });
        let request = Request::write(Method::POST, url, Some(place));
        let answer = self.api.json(&request).await;
        // The next list reads every folder again: the last one has the old place.
        self.folders.lock().unwrap().followed = None;
        match answer {
            Ok(moved) => match Row::read(&moved) {
                Some(row) => Ok(row.id),
                None => Err(self.contract(error::unreadable())),
            },
            Err(e) => Err(new_folder::refused_place(self.contract(e))),
        }
    }

    /// Into Deleted Items. Graph has no request that gives a place and a name, and it refuses the
    /// place when a folder there has the name: so the new name goes first.
    pub(super) async fn trash(&self, id: &str) -> contract::Result<RemoteFolder> {
        let list = || async { self.list_folders().await.map_err(|e| self.contract(e)) };
        let send = async |old: RemoteFolder, trash: String, name: Option<String>| {
            if let Some(name) = &name {
                self.send_name(id, name).await?;
            }
            let moved = self.send_place(id, &trash).await;
            if name.is_some()
                && matches!(moved, Err(contract::Error::Rejected(_)))
                && let Err(e) = self.send_name(id, &old.name).await
            {
                log::warn!("a folder that Outlook did not delete keeps its new name: {e}");
            }
            moved
        };
        new_folder::trash_once(id, list, send).await
    }

    /// Graph deletes a folder with the mail in it, and has no form that refuses then. So a message
    /// that comes in between the look and the delete, which follow each other at once, is lost.
    pub(super) async fn delete_empty(&self, id: &str) -> contract::Result<()> {
        let list = || async { self.list_folders().await.map_err(|e| self.contract(e)) };
        let send = || async {
            let sent = self.send_delete(id).await;
            // The next list reads every folder again: the last one has this folder.
            self.folders.lock().unwrap().followed = None;
            match sent {
                Ok(true) => Ok(()),
                Ok(false) => Err(new_folder::not_empty()),
                Err(e) => Err(self.contract(e)),
            }
        };
        new_folder::delete_once(id, list, send).await
    }

    /// `false`: something is in the folder, and it stays.
    async fn send_delete(&self, id: &str) -> Result<bool> {
        let mut url = self.api.url(&["me", "mailFolders", id]);
        url.query_pairs_mut()
            .append_pair("$select", "id,totalItemCount,childFolderCount");
        let look = Request::get(url, Asked::Write);
        let delete = |body: &[u8]| {
            let folder: Value = serde_json::from_slice(body).map_err(|_| error::unreadable())?;
            // A count that is missing is a question, never "none".
            let empty = |count: &str| folder[count].as_u64() == Some(0);
            let empty = empty("totalItemCount") && empty("childFolderCount");
            let url = self.api.url(&["me", "mailFolders", id, "permanentDelete"]);
            Ok(empty.then(|| Request {
                body: Some(Body::Empty),
                ..Request::write(Method::POST, url, None)
            }))
        };
        let (seen, deleted) = self.api.look_then(&look, delete).await?;
        let answer = match &deleted {
            Some(answer) if answer.status.is_success() => return Ok(true),
            None if seen.is_success() => return Ok(false),
            Some(answer) => answer,
            None => &seen,
        };
        Err(self.api.failure(answer, Asked::Write).await)
    }

    async fn new_place(&self) -> Result<Option<Followed>> {
        {
            let mut memory = self.folders.lock().unwrap();
            if memory.without_delta > 0 {
                memory.without_delta -= 1;
                return Ok(None);
            }
        }
        let place = self.follow_folders().await?;
        if place.is_none() {
            self.rest_from_delta();
        }
        Ok(place)
    }

    fn rest_from_delta(&self) {
        let mut memory = self.folders.lock().unwrap();
        memory.without_delta = LISTS_WITHOUT_DELTA;
        memory.followed = None;
    }

    /// Reads the list, level by level, and gives every row that it read too.
    async fn walk(&self, known: &WellKnown, last: Option<&Listed>) -> Result<(Listed, Vec<Row>)> {
        // The classes of an earlier list, for a list that Graph gives without them.
        let classes = self.folders.lock().unwrap().classes.clone();
        let mut folders: Vec<RemoteFolder> = Vec::new();
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        let (mut gone, mut refused) = (HashSet::new(), Vec::new());
        let mut queue: VecDeque<Option<String>> = VecDeque::from([None]);
        while let Some(parent) = queue.pop_front() {
            let read = match (self.list(parent.as_deref()).await?, &parent) {
                (Ok(read), _) => read,
                (Err(answer), None) => return Err(self.api.failure(&answer, Asked::Read).await),
                (Err(answer), Some(folder)) if is_gone(&answer) => {
                    gone.insert(folder.clone());
                    continue;
                }
                (Err(answer), Some(folder)) if last.is_some() => {
                    log::warn!(
                        "Microsoft Graph refused a list of folders: {}",
                        answer.status
                    );
                    refused.push(folder.clone());
                    continue;
                }
                (Err(answer), Some(_)) => {
                    return Err(self.api.failure(&answer, Asked::Folder).await);
                }
            };
            for row in read {
                if !seen.insert(row.id.clone()) {
                    continue;
                }
                if seen.len() > MAX_FOLDERS {
                    return Err(error::link_loop());
                }
                let class = row
                    .class
                    .as_deref()
                    .or(classes.get(&row.id).map(String::as_str));
                if !known.leaves_out(&row, class, parent.is_none()) {
                    // A count that is missing or wrong is a question, never "none".
                    if row.children != Some(0) {
                        queue.push_back(Some(row.id.clone()));
                    }
                    folders.push(known.folder(&row, parent.clone()));
                }
                rows.push(row);
            }
        }
        // After the whole walk: a folder that moved is in its new place already.
        let whole = refused.is_empty();
        while let (Some(parent), Some(last)) = (refused.pop(), last) {
            for folder in &last.folders {
                if folder.parent.as_ref() == Some(&parent) && seen.insert(folder.remote_id.clone())
                {
                    refused.push(folder.remote_id.clone());
                    folders.push(folder.clone());
                }
            }
        }
        folders.retain(|f| !gone.contains(&f.remote_id));
        if !folders.iter().any(|f| f.role == Some(FolderRole::Inbox)) {
            return Err(error::no_inbox());
        }
        folders.sort_by_key(|f| f.role != Some(FolderRole::Inbox));
        Ok((Listed { folders, whole }, rows))
    }

    /// The rows of the top level, or of the folders in `parent`, with their classes unless Graph
    /// refuses them; its answer when it refuses the list itself. A failure that is about the
    /// account is an error.
    async fn list(&self, parent: Option<&str>) -> Result<std::result::Result<Vec<Row>, Answer>> {
        let mut refused = None;
        if self.folders.lock().unwrap().ask_classes.now() {
            match self.pages(parent, true).await? {
                Err(answer) if !is_gone(&answer) => {
                    log::info!(
                        "Microsoft Graph gave no classes of folders: {}",
                        answer.status
                    );
                    refused = Some(answer.status);
                }
                read => {
                    let rows = read.iter().flatten();
                    let classes = rows.filter_map(|r| Some((r.id.clone(), r.class.clone()?)));
                    self.folders.lock().unwrap().classes.extend(classes);
                    return Ok(read);
                }
            }
        }
        let read = self.pages(parent, false).await?;
        if let (Some(status), Ok(_)) = (refused, &read) {
            self.folders.lock().unwrap().ask_classes.failed(status);
        }
        Ok(read)
    }

    /// Every page of one list.
    async fn pages(
        &self,
        parent: Option<&str>,
        classes: bool,
    ) -> Result<std::result::Result<Vec<Row>, Answer>> {
        let mut url = match parent {
            None => self.api.url(&["me", "mailFolders"]),
            Some(id) => self.api.url(&["me", "mailFolders", id, "childFolders"]),
        };
        url.query_pairs_mut()
            .append_pair("$select", FIELDS)
            .append_pair("$top", LIST_PAGE);
        if classes {
            url.query_pairs_mut().append_pair("$expand", EXPAND_CLASS);
        }
        let mut out = Vec::new();
        let mut links = HashSet::new();
        let mut next = Some(url);
        while let Some(url) = next.take() {
            let answer = self.api.send(&Request::get(url, Asked::Read)).await?;
            if is_about_the_account(&answer) {
                return Err(self.api.failure(&answer, Asked::Read).await);
            }
            if !answer.is_success() {
                return Ok(Err(answer));
            }
            let body: Value =
                serde_json::from_slice(&answer.body).map_err(|_| error::unreadable())?;
            let items = body.get("value").and_then(Value::as_array);
            for item in items.ok_or_else(error::unreadable)? {
                out.push(Row::read(item).ok_or_else(error::unreadable)?);
                if out.len() > MAX_FOLDERS {
                    return Err(error::link_loop());
                }
            }
            if let Some(link) = body.get("@odata.nextLink") {
                let link = link.as_str().ok_or_else(error::unreadable)?;
                let url = api::graph_link(link).ok_or_else(error::foreign_link)?;
                if !links.insert(url.to_string()) {
                    return Err(error::link_loop());
                }
                next = Some(url);
            }
        }
        Ok(Ok(out))
    }

    /// Outlook makes the Archive folder when the person archives for the first time: a new
    /// folder in a mailbox without one is a reason to look its name up again.
    async fn find_archive(&self, last: &Listed, listed: &mut Listed) -> Result<()> {
        let had = |id: &str| last.folders.iter().any(|f| f.remote_id == id);
        let archive = |f: &RemoteFolder| f.role == Some(FolderRole::Archive);
        if listed.folders.iter().any(archive) || listed.folders.iter().all(|f| had(&f.remote_id)) {
            return Ok(());
        }
        let Some(id) = self.optional_id("archive", Lane::Sync).await? else {
            return Ok(());
        };
        if let Some(folder) = listed.folders.iter_mut().find(|f| f.remote_id == id) {
            folder.role = Some(FolderRole::Archive);
            folder.rights = KNOWN_FOLDER;
        }
        if let Some(known) = self.well_known.lock().unwrap().as_mut() {
            known.roles.insert(id, FolderRole::Archive);
        }
        Ok(())
    }

    /// The canonical folder id for `folder`: if `folder` is the pre-discovery `"INBOX"`
    /// fallback, resolves Graph's `inbox` well-known folder once; every other id stays as is.
    pub(crate) async fn resolve_folder(&self, folder: &str) -> Result<String> {
        if !folder.eq_ignore_ascii_case("inbox") {
            return Ok(folder.to_owned());
        }
        if let Some(id) = self.well_known.lock().unwrap().as_ref().and_then(|k| {
            k.roles
                .iter()
                .find_map(|(id, role)| (*role == FolderRole::Inbox).then(|| id.clone()))
        }) {
            return Ok(id);
        }
        Ok(self
            .well_known_id("inbox", Lane::Now)
            .await?
            .unwrap_or_else(|| folder.to_owned()))
    }

    /// The ids of Deleted Items and Junk Email, not of the folders below them.
    pub(crate) async fn trash_and_spam(&self) -> Result<Vec<String>> {
        let known = self.well_known(Lane::Now).await?;
        let with = |wanted| {
            let roles = known.roles.iter().filter(move |(_, role)| **role == wanted);
            roles.map(|(id, _)| id.clone())
        };
        Ok(with(FolderRole::Trash)
            .chain(with(FolderRole::Spam))
            .collect())
    }

    /// If the last list has a folder inside Deleted Items. Asks Graph nothing.
    pub(super) fn has_folder_in_trash(&self) -> bool {
        let last = self.folders.lock().unwrap().last.clone();
        last.is_some_and(|last| !bins::Bins::of(&last.folders).in_trash.is_empty())
    }

    /// The id of Deleted Items, if a request has read it.
    pub(super) fn known_trash(&self) -> Option<String> {
        let known = self.well_known.lock().unwrap();
        let mut roles = known.as_ref()?.roles.iter();
        let trash = roles.find(|(_, role)| **role == FolderRole::Trash)?;
        Some(trash.0.clone())
    }

    async fn well_known(&self, lane: Lane) -> Result<WellKnown> {
        if let Some(known) = self.well_known.lock().unwrap().clone() {
            return Ok(known);
        }
        let mut known = WellKnown::default();
        for (name, role) in ROLES {
            if let Some(id) = self.well_known_id(name, lane).await? {
                known.roles.insert(id, role);
            }
        }
        for name in SKIPPED {
            match self.well_known_id(name, lane).await? {
                Some(id) => {
                    known.skipped.insert(id);
                }
                None => known.outbox_by_name |= name == OUTBOX,
            }
        }
        known.snoozed = self.optional_id(SNOOZED, lane).await?;
        known
            .skipped
            .extend(self.optional_id(CONVERSATIONS, lane).await?);
        // Without an Inbox the answers were wrong: the next list asks again.
        if known.roles.values().any(|r| *r == FolderRole::Inbox) {
            *self.well_known.lock().unwrap() = Some(known.clone());
        }
        Ok(known)
    }

    /// As [`GraphMail::well_known_id`], for a name that an account can do without: a refusal
    /// is as a missing folder.
    async fn optional_id(&self, name: &str, lane: Lane) -> Result<Option<String>> {
        let answer = self.look_up(name, lane).await?;
        if is_about_the_account(&answer) {
            return Err(self.api.failure(&answer, Asked::Read).await);
        }
        match answer.is_success() {
            true => id_of(&answer).map(Some),
            false => Ok(None),
        }
    }

    /// The id of a well-known folder; `None` when the mailbox has none (an Outlook.com
    /// mailbox can have no Archive).
    async fn well_known_id(&self, name: &str, lane: Lane) -> Result<Option<String>> {
        let answer = self.look_up(name, lane).await?;
        if answer.status == StatusCode::NOT_FOUND && answer.busy.is_none() {
            return Ok(None);
        }
        if !answer.is_success() {
            return Err(self.api.failure(&answer, Asked::Read).await);
        }
        id_of(&answer).map(Some)
    }

    async fn look_up(&self, name: &str, lane: Lane) -> Result<Answer> {
        let mut url = self.api.url(&["me", "mailFolders", name]);
        url.query_pairs_mut().append_pair("$select", "id");
        let request = Request {
            lane,
            ..Request::get(url, Asked::Read)
        };
        self.api.send(&request).await
    }
}

fn id_of(answer: &Answer) -> Result<String> {
    let body: Value = serde_json::from_slice(&answer.body).map_err(|_| error::unreadable())?;
    let id = body.get("id").and_then(Value::as_str);
    Ok(id.ok_or_else(error::unreadable)?.to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_class_below_a_folder_without_mail_is_not_mail_too() {
        for class in [
            "IPF.Task",
            "ipf.task",
            "IPF.Appointment.Birthday",
            "IPF.SKYPETEAMS.message",
        ] {
            assert!(is_not_mail(class), "{class}");
        }
        let mail = [
            "",
            "IPF",
            "IPF.Note",
            "IPF.Taskforce",
            "IPF.SkypeTeams",
            "IPF.Note.IPF.Task",
            "IPF.Tasé",
        ];
        for class in mail {
            assert!(!is_not_mail(class), "{class}");
        }
    }

    #[test]
    fn the_class_is_found_by_the_number_of_its_property() {
        let row = |id: &str| {
            json!({ "singleValueExtendedProperties": [
                { "id": "String 0x3001", "value": "wrong" }, { "value": 4 }, 7,
                { "id": id, "value": "IPF.Task" },
            ]})
        };
        for id in ["String 0x3613", "String 0X3613", "string 0x00003613"] {
            assert_eq!(class(&row(id)).as_deref(), Some("IPF.Task"), "{id}");
        }
        for id in [
            "Integer 0x3613",
            "String 3613",
            "String 0x36",
            "String",
            "é",
        ] {
            assert_eq!(class(&row(id)), None, "{id}");
        }
        assert_eq!(
            class(&json!({ "singleValueExtendedProperties": "IPF.Task" })),
            None
        );
    }

    #[test]
    fn a_value_of_a_wrong_type_is_a_missing_one() {
        let row = Row::read(&json!({
            "id": "f-a", "displayName": 7, "parentFolderId": [], "childFolderCount": "2",
            "@odata.type": 1, "singleValueExtendedProperties": {},
        }));
        let row = row.unwrap();
        assert_eq!((row.name, row.parent, row.children), (None, None, None));
        assert!(!row.search && row.class.is_none());
        for wrong in [
            json!({ "id": 7 }),
            json!({ "id": "" }),
            json!("f-a"),
            json!(null),
        ] {
            assert!(Row::read(&wrong).is_none(), "{wrong}");
        }
    }
}
