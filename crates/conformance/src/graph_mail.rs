//! A fake Microsoft Graph mail service for `GraphMail` (`hyperbox-graph`): one local
//! wiremock server with a small state machine, beside the calendar fake (`graph.rs`).
//!
//! - `GET /me/mailFolders` and `/me/mailFolders/{id}/childFolders`, in pages of
//!   [`MailState::folder_page`]; `GET /me/mailFolders/{well-known name or id}` gives the
//!   folder's id, or 404 when the mailbox has none (no Archive, as on some Outlook.com
//!   mailboxes). [`MailState::refused_names`] fails one name, [`MailState::refused_children`]
//!   the `childFolders` of one folder. A row has the fields that `$select` names, and the
//!   container class (`String 0x3613`) only with
//!   `$expand=singleValueExtendedProperties($filter=id eq 'String 0x3613')`;
//!   [`MailState::refused_expand`] fails each list that asks for it.
//! - `GET /me/mailFolders/delta`: every folder of every level, then the folders that changed
//!   since the link, and `@removed` for the ones that are gone. A request with `$expand` is a
//!   400. [`MailState::refused_folder_delta`] fails it, and with [`MailState::counts_in_delta`]
//!   a new message is a change of its folder.
//! - `GET /me/mailFolders/{id}/messages/delta` and `/me/mailfolders('{id}')/messages/delta`,
//!   per folder as Graph does it (404 `ErrorItemNotFound` for a folder that is gone): a first round
//!   gives every message in the folder (newest first with `$orderby=receivedDateTime desc`); a
//!   round from a delta link gives every message that changed in the folder since that link,
//!   and `@removed` (reason `deleted`) for every message that was deleted or moved out of it.
//!   Pages follow `Prefer: odata.maxpagesize` (10 when it is missing, at most
//!   [`MailState::max_page`]). A page link can be read again and gives the same page (a client
//!   that lost an answer asks again). Links are in the key form of Microsoft's samples
//!   (`mailfolders('{id}')`), or the slash form with [`MailState::slash_links`].
//!   [`FakeGraphMail::expire_links`] makes every page and delta link fail as [`Expiry`] says;
//!   [`MailState::extra_entries`] adds entries to a folder's next round.
//! - `GET /me/messages/{id}`: the message, with the folder it is in now (`parentFolderId`), or 404;
//!   [`MailState::failed_message_reads`] fails the next ones with
//!   [`MailState::message_read_failure`] (503 when it is `None`).
//! - `GET /me/messages/{id}/$value`: the message as MIME, the bytes of
//!   [`FakeGraphMail::set_mime`] or a small message made from its fields; 404
//!   `ErrorItemNotFound` when it is gone.
//!   A first round takes `$filter=receivedDateTime ge {time}`, and its delta link
//!   keeps it: rounds from it give only messages received from then on.
//! - `GET /me/messages`: the messages of every folder, newest first, with
//!   `$filter=receivedDateTime lt {time}`, in pages of `$top` (10 when it is missing) with
//!   `$skip` in the next link.
//! - A delta page gives `internetMessageHeaders` only when `$select` names it, as Graph does.
//!   [`MailState::refused_fields`] makes a delta request whose `$select` names one of them a 400;
//!   [`MailState::refused_folders`] fails every delta request of a folder.
//! - Without `Prefer: IdType="ImmutableId"` message ids come back in another (mutable) form.
//! - `PATCH /me/messages/{id}`, `POST /me/messages/{id}/move` and `POST /me/sendMail`, and
//!   the large send (hidden folders, drafts from MIME, attachments, upload sessions,
//!   `send`, `permanentDelete`): see `write.rs`. A folder list shows a hidden folder only with
//!   `includeHiddenFolders=true`, and takes `$filter=displayName eq '…'`;
//!   `GET /me/mailFolders/{id}/messages` takes `$filter=internetMessageId eq '…'`, and
//!   without it lists the folder's messages in pages (`$top`, `$skip`), or its unread ones with
//!   `$filter=receivedDateTime ge {time} and isRead eq false` and `$orderby=receivedDateTime`.
//! - `POST /$batch`: at most 20 parts, each with its own headers and answer, in any order
//!   ([`MailState::part_faults`], [`MailState::batches`], [`MailState::lost_batches`]).
//! - A `POST` without `Content-Length` (and not chunked) is a 411 `LengthRequired`, as Graph
//!   answers it before it reads the token (checked on graph.microsoft.com, 2026-12-14).
//! - Faults: queued answers (a 429 with `Retry-After`, a 503) for the next requests, whatever
//!   they are; a request without the fake's token (or [`NO_SEND_TOKEN`]) is a 401. A one-request
//!   server next to it cuts a send: [`FakeGraphMail::close_before_status`] takes the message
//!   (Sent Items too) and closes before any status line.
//!
//! Links are written on `graph.microsoft.com`, as Graph writes them; the client sends them to
//! this server. Every address is example.com and the token is a test value.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

mod write;

pub use crate::graph::{Expiry, Fault, ROOT, Seen, TOKEN};
use crate::jmap::cut;
use crate::listing::{ListPages, Refusal};

/// A token the fake takes for mail, but without `Mail.Send`.
pub const NO_SEND_TOKEN: &str = "fake-graph-token-no-send";

/// The folder ids of [`FakeGraphMail::start`].
pub const INBOX: &str = "f-inbox";
pub const SENT: &str = "f-sent";
pub const DRAFTS: &str = "f-drafts";
pub const TRASH: &str = "f-trash";
pub const JUNK: &str = "f-junk";
pub const OUTBOX: &str = "f-outbox";
pub const PROJECTS: &str = "f-projects";
/// A child of [`PROJECTS`].
pub const CLIENTS: &str = "f-clients";
pub const SEARCH: &str = "f-search";
/// The folder `msgfolderroot`: the parent of the top level, in no list.
pub const ROOT_FOLDER: &str = "f-root";

#[derive(Debug, Clone)]
pub struct FakeFolder {
    pub id: String,
    pub name: String,
    pub parent: Option<String>,
    /// Graph's well-known name, when it has one (`inbox`, `sentitems`, …).
    pub well_known: Option<&'static str>,
    /// A search folder (`#microsoft.graph.mailSearchFolder`).
    pub search: bool,
    /// A hidden folder (`isHidden`): a list shows it only with `includeHiddenFolders=true`.
    pub hidden: bool,
    /// Its container class (`IPF.Note`, `IPF.Appointment`, …).
    pub class: Option<&'static str>,
    /// Values of its row in a list that replace the right ones.
    pub odd: Vec<(&'static str, Value)>,
}

impl FakeFolder {
    pub fn new(id: &str, name: &str, parent: Option<&str>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            parent: parent.map(Into::into),
            well_known: None,
            search: false,
            hidden: false,
            class: None,
            odd: Vec::new(),
        }
    }

    pub fn of_class(self, class: &'static str) -> Self {
        Self {
            class: Some(class),
            ..self
        }
    }

    pub fn known_as(self, name: &'static str) -> Self {
        Self {
            well_known: Some(name),
            ..self
        }
    }
}

/// The folders of an Outlook.com mailbox that other mail apps used too: folders that are not
/// for mail, an Outbox whose well-known name Graph does not know, and own names that repeat.
pub fn personal_folders() -> Vec<FakeFolder> {
    let top = |id: &str, name: &str| FakeFolder::new(id, name, None).of_class("IPF.Note");
    let below = |id: &str, name: &str, parent: &str| {
        FakeFolder::new(id, name, Some(parent)).of_class("IPF.Note")
    };
    vec![
        top("f-calendar", "Calendar").of_class("IPF.Appointment"),
        FakeFolder::new("f-birthdays", "Birthdays", Some("f-calendar"))
            .of_class("IPF.Appointment.Birthday"),
        top("f-contacts", "Contacts").of_class("IPF.Contact"),
        FakeFolder::new("f-talks", "Conversation History", None).known_as("conversationhistory"),
        top(TRASH, "Deleted Items").known_as("deleteditems"),
        top(DRAFTS, "Drafts").known_as("drafts"),
        top(INBOX, "Inbox").known_as("inbox"),
        top("f-journal", "Journal").of_class("IPF.Journal"),
        top(JUNK, "Junk Email").known_as("junkemail"),
        top("f-notes", "Notes").of_class("IPF.StickyNote"),
        FakeFolder::new(OUTBOX, "Outbox", None),
        top(SENT, "Sent Items").known_as("sentitems"),
        top("f-snoozed", "Snoozed").known_as("scheduled"),
        top("f-tasks", "Tasks").of_class("IPF.Task"),
        top("f-mailspring", "Mailspring"),
        below("f-mailspring-snoozed", "Snoozed", "f-mailspring"),
        top("f-mailspring-1", "Mailspring (1)"),
        below("f-mailspring-1-snoozed", "Snoozed", "f-mailspring-1"),
        top("f-imported", "INBOX"),
        below("f-imported-sent", "Sent Items", "f-imported"),
        below("f-travel", "Travel", "f-imported"),
        below("f-travel-2026", "2026", "f-travel"),
        top("f-work", "Work"),
        below("f-work-2026", "2026", "f-work"),
    ]
}

/// One message the fake holds.
#[derive(Debug, Clone)]
pub struct FakeMessage {
    pub folder: String,
    pub json: Value,
    /// The version that last changed it.
    pub version: u64,
    pub deleted: bool,
    /// The folders it left (moved out or deleted), with the version.
    pub left: Vec<(String, u64)>,
}

/// A round of one folder: its entries, fixed at its first request, and the version its delta
/// link gives.
#[derive(Debug, Clone)]
struct Round {
    folder: String,
    entries: Vec<Value>,
    version: u64,
    /// The `receivedDateTime ge` edge of the first round, kept by its delta links.
    from: Option<String>,
}

#[derive(Debug, Default)]
pub struct MailState {
    pub folders: Vec<FakeFolder>,
    /// Folders per page of a folder list.
    pub folder_page: usize,
    /// Messages by immutable id.
    pub messages: BTreeMap<String, FakeMessage>,
    pub version: u64,
    pub expiry: Expiry,
    pub faults: VecDeque<Fault>,
    /// Messages per delta page at most, whatever the client asks for.
    pub max_page: Option<usize>,
    /// This folder says nothing of its messages in a later round.
    pub silent: Option<&'static str>,
    /// Every answer needs this long.
    pub delay: std::time::Duration,
    /// The next this many GETs of one message fail.
    pub failed_message_reads: usize,
    /// The status and Graph code of a failed message read; `None`: 503.
    pub message_read_failure: Option<(u16, &'static str)>,
    /// What another device does with the message right after the next answered read of it.
    pub after_message_read: Option<fn(&mut MailState, &str)>,
    /// Links in the slash form `mailFolders/{id}`, not Microsoft's key form.
    pub slash_links: bool,
    /// Entries added after the others to the next round of a folder: (folder, entry).
    pub extra_entries: Vec<(String, Value)>,
    /// The MIME of a message, by id, for `$value`.
    pub mime: BTreeMap<String, Vec<u8>>,
    /// A delta request whose `$select` names one of these fields is a 400 `BadRequest`.
    pub refused_fields: Vec<&'static str>,
    /// Every delta request of these folders fails with this status and Graph code.
    pub refused_folders: BTreeMap<String, (u16, &'static str)>,
    /// Every list of folders with `$expand` fails with this status and Graph code.
    pub refused_expand: Option<(u16, &'static str)>,
    /// The lookup of a well-known name fails with this status and Graph code.
    pub refused_names: BTreeMap<&'static str, (u16, &'static str)>,
    /// The `childFolders` of these folders fail with this status and Graph code.
    pub refused_children: BTreeMap<String, (u16, &'static str)>,
    /// Every `mailFolders/delta` fails with this status and Graph code.
    pub refused_folder_delta: Option<(u16, &'static str)>,
    /// The folder delta gives a row for a folder with new mail.
    pub counts_in_delta: bool,
    /// A moved folder gets a new id. Microsoft says that it keeps its id, so only a test of the
    /// worst case sets this (`write.rs`).
    pub new_ids_for_moves: bool,
    /// The status of the next folder moves, which change nothing (`write.rs`).
    pub move_answers: VecDeque<u16>,
    /// The next this many writes are made, and then answered 504 (`write.rs`).
    pub lost_writes: usize,
    /// The writes answered normally before [`MailState::lost_writes`] starts to cut answers.
    pub writes_before_loss: usize,
    /// The messages `sendMail` took, decoded, and the drafts `send` sent (their MIME without
    /// the attachments added later), in order.
    pub sent: Vec<Vec<u8>>,
    /// The attachments added to a draft, by message id (`write.rs`).
    pub attachments: BTreeMap<String, Vec<FakeAttachment>>,
    /// Open upload sessions by id (`write.rs`), and how many were made.
    pub uploads: BTreeMap<String, Upload>,
    pub sessions_made: usize,
    /// Upload `PUT`s that carried an `Authorization` header (refused).
    pub uploads_with_token: usize,
    /// The next this many upload `PUT`s keep only the first half of their bytes and answer
    /// 200 with the `nextExpectedRanges` of the rest (`write.rs`).
    pub short_puts: usize,
    /// The next `send` finds its draft gone (the person deleted it): 404 (`write.rs`).
    pub draft_gone_at_send: bool,
    /// A draft from MIME keeps its `X-` headers only as internet-header properties, not in
    /// `internetMessageHeaders` (`write.rs`).
    pub headers_as_properties: bool,
    /// The next this many `permanentDelete`s are answered 503 and change nothing, as when the
    /// connection drops before the request (`write.rs`).
    pub refused_deletes: usize,
    /// The next this many drafts from MIME are refused: 400 `ErrorInvalidRequest` (`write.rs`).
    pub refused_creates: usize,
    pub seen: Vec<Seen>,
    /// The requests for a page of a folder's message list.
    pub lists: ListPages<MailState>,
    /// The `$batch` requests: each one counts as a page.
    pub batches: ListPages<MailState>,
    /// The next this many `$batch` requests do their parts, and then the connection ends.
    pub lost_batches: usize,
    /// The answer to every part of a `$batch` about the message with this id.
    pub part_faults: BTreeMap<String, Fault>,
    rounds: Vec<Round>,
    /// Delta tokens: the folder, the version and the round's received edge.
    deltas: HashMap<String, (String, u64, Option<String>)>,
    /// The folders at each folder delta link: the number in its token is the place here.
    folder_deltas: Vec<Vec<(String, Value, usize)>>,
}

/// An attachment of a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeAttachment {
    pub name: String,
    pub content_type: String,
    pub content_id: Option<String>,
    pub inline: bool,
    pub bytes: Vec<u8>,
    /// Added through an upload session, not in one request.
    pub uploaded: bool,
}

/// An attachment upload session: the bytes so far.
#[derive(Debug, Clone)]
pub struct Upload {
    pub message: String,
    pub size: usize,
    pub attachment: FakeAttachment,
}

impl MailState {
    /// The folder `old` has the id `new` from now on, for its messages and its folders too.
    fn give_id(&mut self, old: &str, new: &str) {
        for folder in &mut self.folders {
            if folder.id == old {
                folder.id = new.into();
            }
            if folder.parent.as_deref() == Some(old) {
                folder.parent = Some(new.into());
            }
        }
        let inside: Vec<String> = (self.messages.iter())
            .filter(|(_, m)| m.folder == old && !m.deleted)
            .map(|(id, _)| id.clone())
            .collect();
        for id in inside {
            self.move_to(&id, new);
        }
    }

    /// Moves a message to `folder` (another device); its id stays.
    pub fn move_to(&mut self, id: &str, folder: &str) {
        self.version += 1;
        let version = self.version;
        let message = self.messages.get_mut(id).expect("a fake message");
        let from = std::mem::replace(&mut message.folder, folder.into());
        message.left.push((from, version));
        message.json["parentFolderId"] = folder.into();
        message.version = version;
    }

    /// Deletes a message for good.
    pub fn delete(&mut self, id: &str) {
        self.version += 1;
        let version = self.version;
        let message = self.messages.get_mut(id).expect("a fake message");
        message.deleted = true;
        message.left.push((message.folder.clone(), version));
        message.version = version;
    }

    /// Deletes a folder with everything in it for good.
    pub fn remove_folder(&mut self, folder: &str) {
        self.version += 1;
        let version = self.version;
        self.folders.retain(|f| f.id != folder);
        for message in self.messages.values_mut() {
            if message.folder == folder && !message.deleted {
                message.deleted = true;
                message.left.push((folder.into(), version));
                message.version = version;
            }
        }
        let inside = |f: &&FakeFolder| f.parent.as_deref() == Some(folder);
        let inside: Vec<String> = (self.folders.iter().filter(inside))
            .map(|f| f.id.clone())
            .collect();
        for folder in inside {
            self.remove_folder(&folder);
        }
    }
}

pub struct FakeGraphMail {
    server: MockServer,
    state: Arc<Mutex<MailState>>,
}

impl FakeGraphMail {
    /// A mailbox with Inbox, Sent Items, Drafts, Deleted Items, Junk Email, Outbox, a folder
    /// `Projects` with a child `Clients`, and a search folder. It has no Archive.
    pub async fn start() -> Self {
        let well_known = |id: &str, name: &str, wk: &'static str| FakeFolder {
            well_known: Some(wk),
            ..FakeFolder::new(id, name, None)
        };
        let state = MailState {
            folders: vec![
                well_known(INBOX, "Inbox", "inbox"),
                well_known(SENT, "Sent Items", "sentitems"),
                well_known(DRAFTS, "Drafts", "drafts"),
                well_known(TRASH, "Deleted Items", "deleteditems"),
                well_known(JUNK, "Junk Email", "junkemail"),
                well_known(OUTBOX, "Outbox", "outbox"),
                FakeFolder::new(PROJECTS, "Projects", None),
                FakeFolder::new(CLIENTS, "Clients", Some(PROJECTS)),
                FakeFolder {
                    search: true,
                    ..FakeFolder::new(SEARCH, "Unread", Some(PROJECTS))
                },
            ],
            folder_page: 3,
            ..MailState::default()
        };
        let server = MockServer::start().await;
        let state = Arc::new(Mutex::new(state));
        Mock::given(wiremock::matchers::any())
            .respond_with(Responder(Arc::clone(&state)))
            .mount(&server)
            .await;
        Self { server, state }
    }

    /// Where the client sends its requests.
    pub fn uri(&self) -> String {
        self.server.uri()
    }

    pub fn state(&self) -> MutexGuard<'_, MailState> {
        self.state.lock().unwrap()
    }

    /// The most requests at the server at once, of `others` (when each one came) too, when it has
    /// [`MailState::delay`]. A `$batch` counts for the four that Graph takes of its parts. One that
    /// comes again before its answer was given up.
    pub fn peak_in_flight(&self, others: &[std::time::Instant]) -> usize {
        let state = self.state();
        // A timer can be a little early.
        let delay = state
            .delay
            .saturating_sub(std::time::Duration::from_millis(5));
        let of_mail = state.seen.iter().enumerate().map(|(i, seen)| {
            let end = seen.arrived + delay;
            let again = (state.seen[i + 1..].iter()).find(|s| {
                (&s.method, &s.path, &s.query) == (&seen.method, &seen.path, &seen.query)
            });
            let end = again.map_or(end, |again| end.min(again.arrived));
            let batch = seen.path.ends_with("$batch");
            (seen.arrived, end, if batch { 4 } else { 1 })
        });
        let others = others.iter().map(|at| (*at, *at + delay, 1));
        let all: Vec<_> = of_mail.chain(others).collect();
        let at = |now: std::time::Instant| {
            let there = all.iter().filter(|(at, end, _)| *at <= now && now < *end);
            there.map(|(.., weight)| weight).sum()
        };
        all.iter().map(|(now, ..)| at(*now)).max().unwrap_or(0)
    }

    /// The state, for a hook that outlives this borrow (a fault set from inside a test source).
    pub fn state_handle(&self) -> Arc<Mutex<MailState>> {
        Arc::clone(&self.state)
    }

    /// A new message in `folder`, received at `received` (`YYYY-MM-DDTHH:MM:SSZ`).
    pub fn deliver(&self, folder: &str, id: &str, subject: &str, received: &str) {
        let json = json!({
            "id": id,
            "parentFolderId": folder,
            "conversationId": format!("conv-{id}"),
            "internetMessageId": format!("<{id}@example.com>"),
            "subject": subject,
            "from": { "emailAddress": { "name": "Sam", "address": "sam@example.com" } },
            "toRecipients": [ { "emailAddress": { "name": "Lina", "address": "lina@example.com" } } ],
            "sentDateTime": received,
            "receivedDateTime": received,
            "isRead": false,
            "isDraft": false,
            "flag": { "flagStatus": "notFlagged" },
            "bodyPreview": format!("About {subject}")
        });
        let mut state = self.state();
        state.version += 1;
        let version = state.version;
        state.messages.insert(
            id.into(),
            FakeMessage {
                folder: folder.into(),
                json,
                version,
                deleted: false,
                left: Vec::new(),
            },
        );
    }

    /// Moves a message to `folder` (another device); its id stays.
    pub fn move_to(&self, id: &str, folder: &str) {
        self.state().move_to(id, folder);
    }

    pub fn mark_read(&self, id: &str) {
        let mut state = self.state();
        state.version += 1;
        let version = state.version;
        let message = state.messages.get_mut(id).expect("a fake message");
        message.json["isRead"] = true.into();
        message.version = version;
    }

    /// Deletes a message for good.
    pub fn delete(&self, id: &str) {
        self.state().delete(id);
    }

    /// Deletes a folder and its messages for good (as when Deleted Items is emptied).
    pub fn delete_folder(&self, folder: &str) {
        self.state().remove_folder(folder);
    }

    /// Another client (Outlook) edits the draft `id` in place: same id and headers, a new
    /// subject and a later `lastModifiedDateTime`.
    pub fn edit_draft(&self, id: &str, subject: &str) {
        let mut state = self.state();
        state.version += 60;
        let version = state.version;
        let message = state.messages.get_mut(id).expect("a fake message");
        message.json["subject"] = subject.into();
        message.json["lastModifiedDateTime"] = clock(version).into();
        message.version = version;
    }

    /// The MIME that `$value` gives for `id`.
    pub fn set_mime(&self, id: &str, raw: &[u8]) {
        self.state().mime.insert(id.into(), raw.to_vec());
    }

    /// The server drops its state tokens: every page and delta link fails.
    pub fn expire_links(&self) {
        let mut state = self.state();
        state.deltas.clear();
        state.rounds.clear();
        state.folder_deltas.clear();
    }

    pub fn fault(
        &self,
        status: u16,
        retry_after: Option<&'static str>,
        code: Option<&'static str>,
    ) {
        self.state().faults.push_back(Fault {
            status,
            retry_after,
            code,
        });
    }

    /// The requests so far, and forgets them.
    pub fn take_seen(&self) -> Vec<Seen> {
        std::mem::take(&mut self.state().seen)
    }

    /// The origin of a one-request server for `sendMail` that takes the message, as Exchange
    /// does (a copy in Sent Items too), and closes the connection before any status line: the
    /// answer is lost after Graph has the message.
    pub async fn close_before_status(&self) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a local port");
        let origin = format!("http://{}", listener.local_addr().expect("a local address"));
        let state = Arc::clone(&self.state);
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let Some((method, path, body)) = crate::graph::read_request(&mut stream).await else {
                return;
            };
            let mut state = state.lock().unwrap();
            state.seen.push(Seen {
                method,
                path,
                query: String::new(),
                prefer: String::new(),
                if_match: None,
                body: Value::Null,
                arrived: std::time::Instant::now(),
            });
            if let Ok(raw) = crate::graph::decode_mime(&body) {
                write::take(&mut state, raw);
            }
        });
        origin
    }
}

struct Responder(Arc<Mutex<MailState>>);

impl Respond for Responder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let answer = self.answer(request);
        answer.set_delay(self.0.lock().unwrap().delay)
    }
}

impl Responder {
    fn answer(&self, request: &Request) -> ResponseTemplate {
        let mut state = self.0.lock().unwrap();
        let header = |name: &str| {
            request
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let prefer = header("prefer").unwrap_or_default();
        state.seen.push(Seen {
            method: request.method.to_string(),
            path: request.url.path().to_owned(),
            query: request.url.query().unwrap_or_default().to_owned(),
            prefer: prefer.clone(),
            if_match: None,
            body: serde_json::from_slice(&request.body).unwrap_or(Value::Null),
            arrived: std::time::Instant::now(),
        });
        if request.method.as_str() == "POST"
            && header("content-length").is_none()
            && header("transfer-encoding").is_none()
        {
            let (status, _, body) = error(411, "LengthRequired");
            return ResponseTemplate::new(status).set_body_json(body);
        }
        if let Some(reply) = mime(&mut state, request, header("authorization")) {
            return reply;
        }
        if let Some((status, headers, body)) = write::upload(&mut state, request) {
            let mut template = ResponseTemplate::new(status).set_body_json(body);
            for (name, value) in headers {
                template = template.insert_header(name, value.as_str());
            }
            return template;
        }
        let path = request.url.path();
        if path == "/v1.0/$batch" {
            return batch(&mut state, request, header("authorization"));
        }
        let lists = request.method.as_str() == "GET"
            && path.contains("/mailFolders/")
            && path.ends_with("/messages");
        let refusal = if lists { state.lists.ask() } else { None };
        let (status, headers, mut body) = match refusal.map(Refusal::status) {
            Some(Some((status, wait))) => {
                let wait = wait.map(|seconds| ("Retry-After", seconds.to_string()));
                (status, wait.into_iter().collect(), json!({}))
            }
            Some(None) => return cut(ResponseTemplate::new(200)),
            None => answer(&mut state, request, &prefer, header("authorization")),
        };
        if lists && let Some(change) = state.lists.change() {
            change(&mut state);
        }
        if !prefer.contains(r#"IdType="ImmutableId""#) {
            mutable_ids(&mut body);
        }
        let mut template = ResponseTemplate::new(status).set_body_json(body);
        for (name, value) in headers {
            template = template.insert_header(name, value.as_str());
        }
        template
    }
}

type Reply = (u16, Vec<(&'static str, String)>, Value);

/// `POST /$batch`: the parts one after the other, and their answers from the last to the first.
fn batch(
    state: &mut MailState,
    request: &Request,
    authorization: Option<String>,
) -> ResponseTemplate {
    let refused = state.batches.ask().map(Refusal::status);
    match refused {
        Some(Some((status, wait))) => {
            let answer = ResponseTemplate::new(status).set_body_json(json!({}));
            return match wait {
                Some(seconds) => answer.insert_header("Retry-After", seconds.to_string().as_str()),
                None => answer,
            };
        }
        Some(None) => return cut(ResponseTemplate::new(200)),
        None => {}
    }
    if let Some((status, headers, body)) = fault_or_no_token(state, authorization) {
        let answer = ResponseTemplate::new(status).set_body_json(body);
        return (headers.into_iter()).fold(answer, |answer, (name, value)| {
            answer.insert_header(name, value.as_str())
        });
    }
    let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
    let parts = body["requests"].as_array().cloned().unwrap_or_default();
    let ids: HashSet<&str> = parts.iter().filter_map(|p| p["id"].as_str()).collect();
    if parts.is_empty() || parts.len() > 20 || ids.len() != parts.len() {
        return ResponseTemplate::new(400).set_body_json(error(400, "BadRequest").2);
    }
    let mut responses: Vec<Value> = (parts.iter())
        .map(|part| {
            let (status, headers, body) = batch_part(state, request, part);
            let headers: HashMap<_, _> = headers.into_iter().collect();
            json!({ "id": part["id"], "status": status, "headers": headers, "body": body })
        })
        .collect();
    responses.reverse();
    let answer = ResponseTemplate::new(200).set_body_json(json!({ "responses": responses }));
    let lost = state.lost_batches > 0;
    state.lost_batches = state.lost_batches.saturating_sub(1);
    if let Some(change) = state.batches.change() {
        change(state);
    }
    if lost { cut(answer) } else { answer }
}

fn batch_part(state: &mut MailState, batch: &Request, part: &Value) -> Reply {
    let mut request = batch.clone();
    let path = part["url"].as_str().filter(|url| url.starts_with("/me/"));
    let method = part["method"].as_str().and_then(|m| m.parse().ok());
    let (Some(path), Some(method)) = (path, method) else {
        return error(400, "BadRequest");
    };
    request.url.set_path(&format!("/v1.0{path}"));
    request.method = method;
    request.body = part
        .get("body")
        .map_or_else(Vec::new, |b| b.to_string().into_bytes());
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if let Some(fault) = segments.get(4).and_then(|id| state.part_faults.get(*id)) {
        let (status, _, body) = error(fault.status, fault.code.unwrap_or("Fault"));
        let wait = fault
            .retry_after
            .map(|seconds| ("Retry-After", seconds.into()));
        return (status, wait.into_iter().collect(), body);
    }
    // Outlook gives and takes the ids that stay only with this header, which the batch does not
    // pass on.
    if part["headers"]["Prefer"] != r#"IdType="ImmutableId""# {
        return error(404, "ErrorItemNotFound");
    }
    let segments: Vec<&str> = std::iter::once("v1.0").chain(segments).collect();
    write::answer(state, &request, &segments).unwrap_or_else(|| error(405, "ErrorInvalidRequest"))
}

fn ok(body: Value) -> Reply {
    (200, Vec::new(), body)
}

fn error(status: u16, code: &str) -> Reply {
    (
        status,
        Vec::new(),
        json!({ "error": { "code": code, "message": "The fake says no." } }),
    )
}

/// Without `Prefer: IdType="ImmutableId"` Graph gives message ids that change on a move.
fn mutable_ids(value: &mut Value) {
    if let Some(items) = value.get_mut("value").and_then(Value::as_array_mut) {
        for item in items {
            if let Some(Value::String(id)) = item.get_mut("id") {
                *id = format!("mutable-{id}");
            }
        }
    }
}

fn answer(
    state: &mut MailState,
    request: &Request,
    prefer: &str,
    authorization: Option<String>,
) -> Reply {
    if let Some(reply) = fault_or_no_token(state, authorization) {
        return reply;
    }
    let segments: Vec<&str> = request
        .url
        .path()
        .trim_start_matches('/')
        .split('/')
        .collect();
    let query: HashMap<String, String> = request.url.query_pairs().into_owned().collect();
    if let Some(reply) = write::answer(state, request, &segments) {
        return reply;
    }
    if request.method.as_str() != "GET" {
        return error(405, "ErrorInvalidRequest");
    }
    match segments.as_slice() {
        ["v1.0", "me", "mailFolders"] => folder_list(state, None, &query, request),
        ["v1.0", "me", "mailFolders", parent, "childFolders"] => {
            folder_list(state, Some(parent), &query, request)
        }
        ["v1.0", "me", "mailFolders", "delta"] => folder_delta(state, &query),
        ["v1.0", "me", "mailFolders", name] => {
            if let Some((status, code)) = state.refused_names.get(name) {
                return error(*status, code);
            }
            let folder = state.folders.iter().find(|f| {
                f.id == *name || f.well_known.is_some_and(|w| w.eq_ignore_ascii_case(name))
            });
            match folder {
                Some(f) => {
                    let inside = |m: &&FakeMessage| !m.deleted && m.folder == f.id;
                    let mut row = folder_row(state, f);
                    row["totalItemCount"] = state.messages.values().filter(inside).count().into();
                    ok(selected(row, &query))
                }
                None => error(404, "ErrorItemNotFound"),
            }
        }
        ["v1.0", "me", "mailFolders", folder, "messages"] => {
            messages_with_id(state, folder, &query)
        }
        ["v1.0", "me", key, "messages"] => match folder_key(key) {
            Some(folder) => messages_with_id(state, folder, &query),
            None => error(400, "BadRequest"),
        },
        ["v1.0", "me", "mailFolders", folder, "messages", "delta"] => {
            delta(state, folder, &query, prefer)
        }
        ["v1.0", "me", key, "messages", "delta"] => match folder_key(key) {
            Some(folder) => delta(state, folder, &query, prefer),
            None => error(400, "BadRequest"),
        },
        ["v1.0", "me", "messages"] => all_messages(state, &query),
        ["v1.0", "me", "messages", _] if state.failed_message_reads > 0 => {
            state.failed_message_reads -= 1;
            let (status, code) = state
                .message_read_failure
                .unwrap_or((503, "ServiceUnavailable"));
            error(status, code)
        }
        ["v1.0", "me", "messages", id] => {
            let Some(m) = state.messages.get(*id).filter(|m| !m.deleted) else {
                return error(404, "ErrorItemNotFound");
            };
            let answer = ok(m.json.clone());
            if let Some(change) = state.after_message_read.take() {
                change(state, id);
            }
            answer
        }
        _ => error(400, "BadRequest"),
    }
}

/// The next queued fault, or a 401 for a request without the fake's token.
fn fault_or_no_token(state: &mut MailState, authorization: Option<String>) -> Option<Reply> {
    if let Some(fault) = state.faults.pop_front() {
        let mut reply = match fault.code {
            Some(code) => error(fault.status, code),
            None => (fault.status, Vec::new(), json!({})),
        };
        if let Some(seconds) = fault.retry_after {
            reply.1.push(("Retry-After", seconds.into()));
        }
        return Some(reply);
    }
    let token = authorization
        .as_deref()
        .and_then(|a| a.strip_prefix("Bearer "));
    (!matches!(token, Some(TOKEN | NO_SEND_TOKEN)))
        .then(|| error(401, "InvalidAuthenticationToken"))
}

/// `GET /me/messages/{id}/$value`: MIME bytes, not JSON. `None` for any other request.
fn mime(
    state: &mut MailState,
    request: &Request,
    authorization: Option<String>,
) -> Option<ResponseTemplate> {
    let id = request
        .url
        .path()
        .strip_prefix("/v1.0/me/messages/")?
        .strip_suffix("/$value")
        .filter(|id| !id.contains('/'))?;
    let reply = match fault_or_no_token(state, authorization) {
        Some(reply) => reply,
        None => match state.messages.get(id).filter(|m| !m.deleted) {
            Some(m) => {
                let raw = state.mime.get(id).cloned().unwrap_or_else(|| {
                    let subject = m.json["subject"].as_str().unwrap_or_default();
                    format!(
                        "From: Sam <sam@example.com>\r\nSubject: {subject}\r\n\
                         Message-ID: <{id}@example.com>\r\n\r\nAbout {subject}\r\n"
                    )
                    .into_bytes()
                });
                return Some(ResponseTemplate::new(200).set_body_raw(raw, "message/rfc822"));
            }
            None => error(404, "ErrorItemNotFound"),
        },
    };
    let (status, headers, body) = reply;
    let mut template = ResponseTemplate::new(status).set_body_json(body);
    for (name, value) in headers {
        template = template.insert_header(name, value.as_str());
    }
    Some(template)
}

/// The internet-header property set (MS-OXPROPS `PS_INTERNET_HEADERS`).
const INTERNET_HEADERS: &str = "{00020386-0000-0000-C000-000000000046}";

/// The fake's time of the change `version`: one second per change.
fn clock(version: u64) -> String {
    let at = jiff::Timestamp::from_second(1_796_000_000 + version as i64).expect("a time");
    at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// The id of a folder named by id or by well-known name.
fn resolve(state: &MailState, folder: &str) -> Option<String> {
    state
        .folders
        .iter()
        .find(|f| f.id == folder || f.well_known.is_some_and(|w| w.eq_ignore_ascii_case(folder)))
        .map(|f| f.id.clone())
}

/// `GET /me/mailFolders/{id}/messages?$filter=internetMessageId eq '…'`: the folder's messages
/// with that Message-ID, with the fields `$select` names (only `id` without it), and the
/// internet-header properties that `$expand=singleValueExtendedProperties($filter=id eq '…')`
/// names. Without
/// `$filter`: the folder's messages in pages of `$top`, ordered newest first when `$orderby`
/// asks for `receivedDateTime desc`.
fn messages_with_id(state: &MailState, folder: &str, query: &HashMap<String, String>) -> Reply {
    let Some(resolved) = state
        .folders
        .iter()
        .find(|f| f.id == folder || f.well_known.is_some_and(|w| w.eq_ignore_ascii_case(folder)))
    else {
        return error(404, "ErrorItemNotFound");
    };
    let folder = resolved.id.as_str();
    match query.get("$filter") {
        None => return message_list(state, folder, query, false),
        Some(filter) if filter.starts_with("receivedDateTime ge ") => {
            // Graph refuses an order whose property is not the first one of the filter.
            let ordered = query
                .get("$orderby")
                .is_some_and(|o| o == "receivedDateTime");
            return match filter.ends_with(" and isRead eq false") && ordered {
                true => message_list(state, folder, query, true),
                false => error(400, "InefficientFilter"),
            };
        }
        Some(_) => {}
    }
    let Some(wanted) = query
        .get("$filter")
        .and_then(|f| f.strip_prefix("internetMessageId eq '"))
        .and_then(|f| f.strip_suffix('\''))
        .map(|f| f.replace("''", "'"))
    else {
        return error(400, "BadRequest");
    };
    let select: Vec<&str> = query
        .get("$select")
        .map(|s| s.split(',').collect())
        .unwrap_or_default();
    // `singleValueExtendedProperties($filter=id eq '…' or id eq '…')`.
    let expanded: Vec<String> = query
        .get("$expand")
        .and_then(|e| e.strip_prefix("singleValueExtendedProperties($filter="))
        .and_then(|e| e.strip_suffix(')'))
        .map(|e| {
            e.split(" or ")
                .filter_map(|p| p.strip_prefix("id eq '")?.strip_suffix('\''))
                .map(|p| p.replace("''", "'"))
                .collect()
        })
        .unwrap_or_default();
    let value: Vec<Value> = state
        .messages
        .iter()
        .filter(|(_, m)| m.folder == folder && !m.deleted)
        .filter(|(_, m)| m.json["internetMessageId"].as_str() == Some(wanted.as_str()))
        .map(|(id, m)| {
            let mut item = json!({ "id": id });
            for field in select.iter().filter(|f| **f != "id") {
                if let Some(value) = m.json.get(*field) {
                    item[*field] = value.clone();
                }
            }
            if !expanded.is_empty() {
                let found: Vec<Value> = m.json["singleValueExtendedProperties"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| {
                        p["id"]
                            .as_str()
                            .is_some_and(|id| expanded.iter().any(|e| e.eq_ignore_ascii_case(id)))
                    })
                    .cloned()
                    .collect();
                if !found.is_empty() {
                    item["singleValueExtendedProperties"] = found.into();
                }
            }
            item
        })
        .collect();
    ok(json!({ "value": value }))
}

/// A page of a folder's message list: live messages in `folder`, newest
/// first when `$orderby=receivedDateTime desc` (oldest first without `desc`), from `$skip`, at most `$top` (10 when it is
/// missing, capped by `max_page`); the next link carries the query with the next `$skip`.
fn message_list(
    state: &MailState,
    folder: &str,
    query: &HashMap<String, String>,
    unread_only: bool,
) -> Reply {
    let selects = |field: &str| {
        query
            .get("$select")
            .is_some_and(|s| s.split(',').any(|f| f == field))
    };
    if state.refused_fields.iter().any(|f| selects(f)) {
        return error(400, "BadRequest");
    }
    let number = |key: &str, default: usize| {
        query
            .get(key)
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(default)
    };
    let top = number("$top", 10)
        .min(state.max_page.unwrap_or(usize::MAX))
        .max(1);
    let skip = number("$skip", 0);
    let mut all: Vec<&FakeMessage> = state
        .messages
        .values()
        .filter(|m| m.folder == folder && !m.deleted)
        .filter(|m| !unread_only || m.json["isRead"] == false)
        .collect();
    let received = |m: &FakeMessage| m.json["receivedDateTime"].as_str().unwrap_or("").to_owned();
    match query.get("$orderby").map(String::as_str) {
        Some("receivedDateTime desc") => all.sort_by_key(|m| std::cmp::Reverse(received(m))),
        Some("receivedDateTime") => all.sort_by_key(|m| received(m)),
        _ => {}
    }
    let keep_headers = selects("internetMessageHeaders");
    let value: Vec<Value> = all
        .iter()
        .skip(skip)
        .take(top)
        .map(|m| {
            let mut item = m.json.clone();
            if !keep_headers && let Some(obj) = item.as_object_mut() {
                obj.remove("internetMessageHeaders");
            }
            item
        })
        .collect();
    let mut body = json!({ "value": value });
    if skip + top < all.len() {
        let mut next =
            reqwest::Url::parse(&format!("{ROOT}/me/mailFolders/{folder}/messages")).unwrap();
        for (key, value) in query.iter().filter(|(k, _)| *k != "$skip") {
            next.query_pairs_mut().append_pair(key, value);
        }
        next.query_pairs_mut()
            .append_pair("$skip", &(skip + top).to_string());
        body["@odata.nextLink"] = json!(next.to_string());
    }
    ok(body)
}

/// A page of `GET /me/messages`: every live message received before the
/// `receivedDateTime lt` edge, newest first, from `$skip`, at most `$top`.
fn all_messages(state: &MailState, query: &HashMap<String, String>) -> Reply {
    let Some(before) = query
        .get("$filter")
        .and_then(|f| f.strip_prefix("receivedDateTime lt "))
    else {
        return error(400, "BadRequest");
    };
    if query.get("$orderby").map(String::as_str) != Some("receivedDateTime desc") {
        return error(400, "BadRequest");
    }
    let number = |key: &str, default: usize| {
        query
            .get(key)
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(default)
    };
    let (top, skip) = (number("$top", 10).max(1), number("$skip", 0));
    let received = |m: &FakeMessage| m.json["receivedDateTime"].as_str().unwrap_or("").to_owned();
    let mut all: Vec<&FakeMessage> = state
        .messages
        .values()
        .filter(|m| !m.deleted && received(m).as_str() < before)
        .collect();
    all.sort_by_key(|m| std::cmp::Reverse(received(m)));
    let value: Vec<Value> = all
        .iter()
        .skip(skip)
        .take(top)
        .map(|m| m.json.clone())
        .collect();
    let mut body = json!({ "value": value });
    if skip + top < all.len() {
        let mut next = reqwest::Url::parse(&format!("{ROOT}/me/messages")).unwrap();
        for (key, value) in query.iter().filter(|(k, _)| *k != "$skip") {
            next.query_pairs_mut().append_pair(key, value);
        }
        next.query_pairs_mut()
            .append_pair("$skip", &(skip + top).to_string());
        body["@odata.nextLink"] = json!(next.to_string());
    }
    ok(body)
}

/// The id in `mailfolders('{id}')` (the fake's ids have no quote).
fn folder_key(segment: &str) -> Option<&str> {
    let (name, rest) = segment.split_at_checked("mailFolders".len())?;
    let id = rest.strip_prefix("('")?.strip_suffix("')")?;
    name.eq_ignore_ascii_case("mailFolders").then_some(id)
}

fn folder_list(
    state: &MailState,
    parent: Option<&str>,
    query: &HashMap<String, String>,
    request: &Request,
) -> Reply {
    if parent.is_some_and(|p| !state.folders.iter().any(|f| f.id == p)) {
        return error(404, "ErrorItemNotFound");
    }
    if let Some((status, code)) = parent.and_then(|p| state.refused_children.get(p)) {
        return error(*status, code);
    }
    let classes = match query.get("$expand").map(String::as_str) {
        None => false,
        Some("singleValueExtendedProperties($filter=id eq 'String 0x3613')") => {
            if let Some((status, code)) = state.refused_expand {
                return error(status, code);
            }
            true
        }
        Some(_) => return error(400, "BadRequest"),
    };
    let hidden = query
        .get("includeHiddenFolders")
        .is_some_and(|v| v == "true");
    let name = query
        .get("$filter")
        .and_then(|f| f.strip_prefix("displayName eq '"))
        .and_then(|f| f.strip_suffix('\''))
        .map(|f| f.replace("''", "'"));
    let children: Vec<&FakeFolder> = state
        .folders
        .iter()
        .filter(|f| f.parent.as_deref() == parent && (hidden || !f.hidden))
        .filter(|f| name.as_ref().is_none_or(|n| f.name.eq_ignore_ascii_case(n)))
        .collect();
    let from: usize = query
        .get("$skiptoken")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let page = state.folder_page.max(1);
    let value: Vec<Value> = children
        .iter()
        .skip(from)
        .take(page)
        .map(|f| {
            let mut row = folder_row(state, f);
            if let Some(class) = f.class.filter(|_| classes) {
                row["singleValueExtendedProperties"] =
                    json!([{ "id": "String 0x3613", "value": class }]);
            }
            for (field, value) in &f.odd {
                row[*field] = value.clone();
            }
            selected(row, query)
        })
        .collect();
    let mut body = json!({ "value": value });
    if from + page < children.len() {
        let path = request.url.path().trim_start_matches("/v1.0");
        let mut next = reqwest::Url::parse(&format!("{ROOT}{path}")).expect("a Graph URL");
        next.query_pairs_mut()
            .extend_pairs(query.iter().filter(|(name, _)| *name != "$skiptoken"))
            .append_pair("$skiptoken", &(from + page).to_string());
        body["@odata.nextLink"] = next.to_string().into();
    }
    ok(body)
}

/// A folder with every field but its class.
fn folder_row(state: &MailState, f: &FakeFolder) -> Value {
    let inside = |c: &&FakeFolder| c.parent.as_deref() == Some(&f.id);
    let mut row = json!({
        "id": f.id,
        "displayName": f.name,
        "parentFolderId": f.parent.as_deref().unwrap_or(ROOT_FOLDER),
        "childFolderCount": state.folders.iter().filter(inside).count(),
        "isHidden": f.hidden,
    });
    if f.search {
        row["@odata.type"] = "#microsoft.graph.mailSearchFolder".into();
    }
    row
}

/// The fields of `row` that `$select` names (all without it), the id and what `$expand` gave.
fn selected(mut row: Value, query: &HashMap<String, String>) -> Value {
    if let (Some(select), Some(fields)) = (query.get("$select"), row.as_object_mut()) {
        fields.retain(|name, _| {
            name == "id"
                || name.starts_with('@')
                || name == "singleValueExtendedProperties"
                || select.split(',').any(|s| s == name)
        });
    }
    row
}

/// `GET /me/mailFolders/delta`, in pages of [`MailState::folder_page`].
fn folder_delta(state: &mut MailState, query: &HashMap<String, String>) -> Reply {
    if let Some((status, code)) = state.refused_folder_delta {
        return error(status, code);
    }
    if query.contains_key("$expand") {
        return error(400, "BadRequest");
    }
    let number = |name: &str, tag: char| {
        let token = query.get(name)?;
        token.strip_prefix(tag)?.parse::<usize>().ok()
    };
    // A page link: "F{new snapshot}.{old snapshot}.{offset}", where the old one can be "-".
    let (now, since, offset) = if let Some(token) = query.get("$skiptoken") {
        let parts: Vec<Option<usize>> = token
            .trim_start_matches('F')
            .split('.')
            .map(|n| n.parse().ok())
            .collect();
        match parts.as_slice() {
            [Some(now), since, Some(offset)] if *now < state.folder_deltas.len() => {
                (*now, *since, *offset)
            }
            _ => return error(410, "syncStateNotFound"),
        }
    } else {
        let since = number("$deltatoken", 'F');
        if query.contains_key("$deltatoken")
            && since.is_none_or(|at| at >= state.folder_deltas.len())
        {
            return error(410, "syncStateNotFound");
        }
        let messages = |f: &FakeFolder| {
            let inside = |m: &&FakeMessage| !m.deleted && m.folder == f.id;
            state.messages.values().filter(inside).count()
        };
        let snapshot = state
            .folders
            .iter()
            .map(|f| (f.id.clone(), folder_row(state, f), messages(f)))
            .collect();
        state.folder_deltas.push(snapshot);
        (state.folder_deltas.len() - 1, since, 0)
    };
    let (snapshot, empty) = (&state.folder_deltas[now], Vec::new());
    let old = since.map_or(&empty, |at| &state.folder_deltas[at]);
    let same = |(id, row, count): &(String, Value, usize)| {
        old.iter().any(|(other, before, had)| {
            other == id && before == row && (count == had || !state.counts_in_delta)
        })
    };
    let mut rows: Vec<Value> = snapshot
        .iter()
        .filter(|folder| !same(folder))
        .map(|(_, row, _)| selected(row.clone(), query))
        .collect();
    rows.extend(
        old.iter()
            .filter(|(id, ..)| !snapshot.iter().any(|(other, ..)| other == id))
            .map(|(id, ..)| json!({ "id": id, "@removed": { "reason": "deleted" } })),
    );
    let page = state.folder_page.max(1);
    let value: Vec<Value> = rows.iter().skip(offset).take(page).cloned().collect();
    let mut next =
        reqwest::Url::parse(&format!("{ROOT}/me/mailFolders/delta")).expect("a Graph URL");
    let (link, token) = if offset + page < rows.len() {
        let since = since.map_or("-".into(), |at| at.to_string());
        let token = format!("F{now}.{since}.{}", offset + page);
        ("@odata.nextLink", ("$skiptoken", token))
    } else {
        ("@odata.deltaLink", ("$deltatoken", format!("F{now}")))
    };
    if let Some(select) = query.get("$select") {
        next.query_pairs_mut().append_pair("$select", select);
    }
    next.query_pairs_mut().append_pair(token.0, &token.1);
    ok(json!({ "value": value, link: next.to_string() }))
}

fn delta(
    state: &mut MailState,
    folder: &str,
    query: &HashMap<String, String>,
    prefer: &str,
) -> Reply {
    if !state.folders.iter().any(|f| f.id == folder) {
        return error(404, "ErrorItemNotFound");
    }
    if let Some((status, code)) = state.refused_folders.get(folder) {
        return error(*status, code);
    }
    let selects = |field: &str| {
        query
            .get("$select")
            .is_some_and(|s| s.split(',').any(|f| f == field))
    };
    if state.refused_fields.iter().any(|f| selects(f)) {
        return error(400, "BadRequest");
    }
    let expiry = state.expiry;
    let expired = || match expiry {
        Expiry::Gone => (
            410,
            vec![(
                "Location",
                format!("{ROOT}/me/mailFolders/{folder}/messages/delta"),
            )],
            json!({}),
        ),
        Expiry::SyncStateNotFound => error(400, "syncStateNotFound"),
    };
    let (round, offset) = if let Some(skip) = query.get("$skiptoken") {
        let parsed = skip.split_once('.').and_then(|(r, o)| {
            Some((
                r.strip_prefix('R')?.parse::<usize>().ok()?,
                o.parse::<usize>().ok()?,
            ))
        });
        match parsed {
            Some((round, offset))
                if state.rounds.get(round).is_some_and(|r| r.folder == folder) =>
            {
                (round, offset)
            }
            _ => return expired(),
        }
    } else {
        let (since, from) = match query.get("$deltatoken") {
            Some(token) => match state.deltas.get(token) {
                Some((f, version, from)) if f == folder => (Some(*version), from.clone()),
                _ => return expired(),
            },
            None => match query.get("$filter") {
                Some(filter) => match filter.strip_prefix("receivedDateTime ge ") {
                    Some(from) => (None, Some(from.to_owned())),
                    None => return error(400, "BadRequest"),
                },
                None => (None, None),
            },
        };
        let newest_first =
            query.get("$orderby").map(String::as_str) == Some("receivedDateTime desc");
        let mut entries = entries(state, folder, since, newest_first);
        if since.is_some() && state.silent == Some(folder) {
            entries.clear();
        }
        if let Some(from) = &from {
            entries.retain(|e| {
                e.get("@removed").is_some()
                    || e["receivedDateTime"]
                        .as_str()
                        .is_some_and(|r| r >= from.as_str())
            });
        }
        if !selects("internetMessageHeaders") {
            for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
                entry.remove("internetMessageHeaders");
            }
        }
        let (extra, kept) = std::mem::take(&mut state.extra_entries)
            .into_iter()
            .partition(|(f, _)| f == folder);
        state.extra_entries = kept;
        entries.extend(extra.into_iter().map(|(_, entry): (String, Value)| entry));
        state.rounds.push(Round {
            folder: folder.into(),
            entries,
            version: state.version,
            from,
        });
        (state.rounds.len() - 1, 0)
    };
    let size = prefer
        .split(',')
        .find_map(|p| {
            p.trim()
                .strip_prefix("odata.maxpagesize=")?
                .parse::<usize>()
                .ok()
        })
        .unwrap_or(10)
        .min(state.max_page.unwrap_or(usize::MAX))
        .max(1);
    let r = &state.rounds[round];
    let value: Vec<Value> = r.entries.iter().skip(offset).take(size).cloned().collect();
    let path = if state.slash_links {
        format!("{ROOT}/me/mailFolders/{folder}/messages/delta")
    } else {
        format!("{ROOT}/me/mailfolders('{folder}')/messages/delta")
    };
    let mut body = json!({ "value": value });
    if offset + size < r.entries.len() {
        body["@odata.nextLink"] = format!("{path}?$skiptoken=R{round}.{}", offset + size).into();
    } else {
        let token = format!("D{}", state.deltas.len());
        let (version, from) = (r.version, r.from.clone());
        state
            .deltas
            .insert(token.clone(), (folder.into(), version, from));
        body["@odata.deltaLink"] = format!("{path}?$deltatoken={token}").into();
    }
    ok(body)
}

/// The entries of a round of `folder`: every live message in it, or with `since`, every
/// message changed in it since then and an `@removed` for each one that left it.
fn entries(state: &MailState, folder: &str, since: Option<u64>, newest_first: bool) -> Vec<Value> {
    let mut live: Vec<&FakeMessage> = state
        .messages
        .values()
        .filter(|m| !m.deleted && m.folder == folder)
        .filter(|m| since.is_none_or(|v| m.version > v))
        .collect();
    if newest_first {
        live.sort_by(|a, b| {
            let at = |m: &FakeMessage| m.json["receivedDateTime"].as_str().unwrap_or("").to_owned();
            at(b).cmp(&at(a))
        });
    }
    let mut out: Vec<Value> = live.into_iter().map(|m| m.json.clone()).collect();
    if let Some(since) = since {
        for (id, m) in &state.messages {
            let left = m.left.iter().any(|(f, v)| f == folder && *v > since);
            if left && (m.deleted || m.folder != folder) {
                out.push(json!({ "id": id, "@removed": { "reason": "deleted" } }));
            }
        }
    }
    out
}
