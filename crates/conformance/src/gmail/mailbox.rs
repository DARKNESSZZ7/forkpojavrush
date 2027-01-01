//! A Gmail mailbox with labels and history on its own threads, so also a test with paused time can
//! use it. It counts the requests and their quota units.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use hyperbox_gmail::GmailSource;
use serde_json::{Value, json};

use super::{FakeToken, TOKEN};
use crate::listing::ListPages;

const SYSTEM: [&str; 8] = [
    "IMPORTANT",
    "INBOX",
    "SENT",
    "DRAFT",
    "TRASH",
    "SPAM",
    "STARRED",
    "UNREAD",
];
/// The records in one page of `history.list`.
const HISTORY_PAGE: usize = 500;

/// What a `batchModify` with the id of a Message that is gone does. Google does not say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnknownIds {
    /// 400 for the whole request, and no Message changes.
    #[default]
    Refuse,
    Skip,
}

/// What a `batchModify` that adds `TRASH` does. Google does not say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BatchTrash {
    #[default]
    Works,
    /// The answer is a success, and the Messages keep their labels.
    Ignored,
    Refused,
}

/// The answer to one change, in the place of the real one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The status, `Retry-After`, and Google's reason. Nothing changes.
    Status(u16, Option<u64>, &'static str),
    /// The change happens, and then the connection ends without an answer.
    Cut,
}

/// What another program does.
type Change = Box<dyn FnOnce(&mut Mailbox) + Send>;

#[derive(Default)]
pub struct Mailbox {
    /// The labels of each Message.
    pub messages: BTreeMap<String, BTreeSet<String>>,
    /// The person's own labels.
    pub labels: BTreeSet<String>,
    /// The fields of a label that `labels.patch` set.
    pub label_settings: HashMap<String, serde_json::Map<String, Value>>,
    pub unknown_ids: UnknownIds,
    pub batch_trash: BatchTrash,
    /// By the number of the change, the first one is 0.
    pub trouble: HashMap<usize, Trouble>,
    /// So many of the next `labels.list` get no answer, after `skip_label_lists` that do.
    pub cut_label_lists: usize,
    pub skip_label_lists: usize,
    /// The next `messages.get` gets this status.
    pub fail_next_read: Option<u16>,
    /// The pages of `messages.list`.
    pub lists: ListPages<Mailbox>,
    /// `(request, change)`: another program's change right before the next such request.
    pub before: Option<(String, Change)>,
    /// An older sign-in, which may not delete for good.
    pub keeps_mail: bool,
    /// `messages.list` still gives these Messages in the trash.
    pub old_trash: BTreeSet<String>,
    /// Before each answer.
    pub delay: Duration,
    /// Fewer records in one page of `history.list`.
    pub history_page: Option<usize>,
    /// Method and path below `users/me/`.
    pub requests: Vec<String>,
    pub units: u64,
    /// The Messages in each `batchModify`.
    pub batches: Vec<usize>,
    /// Every POST, PATCH and DELETE.
    changes: usize,
    history: Vec<Value>,
}

impl Mailbox {
    pub fn add(&mut self, id: &str, labels: &[&str]) {
        let labels = labels.iter().map(|label| (*label).to_owned()).collect();
        self.messages.insert(id.to_owned(), labels);
        self.record("messagesAdded", id);
    }

    /// Another program deletes the Message for good.
    pub fn delete(&mut self, id: &str) {
        if self.messages.remove(id).is_some() {
            self.record("messagesDeleted", id);
        }
    }

    /// Another program changes the labels, or a request does.
    pub fn change(&mut self, id: &str, add: &[&str], remove: &[&str]) {
        let Some(labels) = self.messages.get_mut(id) else {
            return;
        };
        let before = labels.clone();
        for label in remove {
            labels.remove(*label);
        }
        labels.extend(add.iter().map(|label| (*label).to_owned()));
        if add.contains(&"TRASH") {
            labels.remove("INBOX");
        }
        let (removed, added) = (
            before.difference(labels).next().is_some(),
            labels.difference(&before).next().is_some(),
        );
        if removed {
            self.record("labelsRemoved", id);
        }
        if added {
            self.record("labelsAdded", id);
        }
    }

    pub fn has(&self, id: &str, label: &str) -> bool {
        (self.messages.get(id)).is_some_and(|labels| labels.contains(label))
    }

    /// How many requests had this method and path. A `*` is any one part of the path.
    pub fn count(&self, request: &str) -> usize {
        let same = |sent: &&String| {
            let (mut sent, mut want) = (sent.split(['/', ' ']), request.split(['/', ' ']));
            loop {
                match (sent.next(), want.next()) {
                    (None, None) => return true,
                    (Some(sent), Some(want)) if want == "*" || want == sent => {}
                    _ => return false,
                }
            }
        };
        self.requests.iter().filter(same).count()
    }

    /// Forgets the requests until now.
    pub fn count_from_now(&mut self) {
        self.requests.clear();
        self.units = 0;
        self.batches.clear();
        self.changes = 0;
    }

    pub fn history_id(&self) -> usize {
        1000 + self.history.len()
    }

    fn record(&mut self, kind: &str, id: &str) {
        let labels = self.messages.get(id);
        let message = json!({"message": {"id": id, "threadId": id, "labelIds": labels}});
        let record = json!({"id": (self.history_id() + 1).to_string(), kind: [message]});
        self.history.push(record);
    }

    fn knows(&self, label: &str) -> bool {
        SYSTEM.contains(&label) || self.labels.contains(label)
    }

    fn modify(&mut self, ids: &[&str], body: &Value, batch: bool) -> (u16, Value) {
        let list = |key: &str| -> Vec<&str> {
            let list = body[key].as_array().into_iter().flatten();
            list.filter_map(Value::as_str).collect()
        };
        let (add, remove) = (list("addLabelIds"), list("removeLabelIds"));
        let gone = ids.iter().any(|id| !self.messages.contains_key(*id));
        if ids.is_empty() || ids.len() > 1000 {
            return invalid("ids");
        }
        if !add.iter().chain(&remove).all(|label| self.knows(label)) {
            return invalid("Invalid label");
        }
        if gone && !batch {
            return (404, json!({}));
        }
        if gone && self.unknown_ids == UnknownIds::Refuse {
            return invalid("Invalid ids");
        }
        if batch && add.contains(&"TRASH") {
            match self.batch_trash {
                BatchTrash::Works => {}
                BatchTrash::Ignored => return (204, Value::Null),
                BatchTrash::Refused => return invalid("Invalid label: TRASH"),
            }
        }
        for id in ids {
            self.change(id, &add, &remove);
        }
        (if batch { 204 } else { 200 }, json!({"id": ids[0]}))
    }

    fn answer(&mut self, request: &Request) -> (u16, Value) {
        let path: Vec<&str> = request.path.split('/').collect();
        let format = request.query("format").unwrap_or_default();
        let (units, answer) = match (request.method.as_str(), &path[..]) {
            ("GET", ["profile"]) => {
                let profile = json!({
                    "historyId": self.history_id().to_string(),
                    "messagesTotal": self.messages.len(),
                    "emailAddress": "me@example.com",
                });
                (1, (200, profile))
            }
            ("GET", ["labels"]) => {
                let system = SYSTEM
                    .iter()
                    .map(|id| json!({"id": id, "name": id, "type": "system"}));
                let own = self.labels.iter().map(|id| {
                    let mut label = json!({"id": id, "name": id, "type": "user"});
                    for (key, value) in self.label_settings.get(id).into_iter().flatten() {
                        label[key] = value.clone();
                    }
                    label
                });
                let labels: Vec<Value> = system.chain(own).collect();
                (1, (200, json!({ "labels": labels })))
            }
            ("POST", ["labels"]) => (5, self.create_label(&request.body)),
            ("PATCH", ["labels", id]) => (5, self.patch_label(id, &request.body)),
            ("DELETE", ["labels", id]) => (5, self.delete_label(id)),
            ("GET", ["history"]) => (2, (200, self.read_history(request))),
            ("GET", ["messages"]) => (5, self.list(request)),
            ("GET", ["messages", id]) => {
                let units = if format == "minimal" || format == "metadata" {
                    20
                } else {
                    60
                };
                (units, self.message(id, &format))
            }
            ("DELETE", ["messages", _]) | ("POST", ["messages", "batchDelete"])
                if self.keeps_mail =>
            {
                let refused = "Request had insufficient authentication scopes.";
                (10, google_error(403, "insufficientPermissions", refused))
            }
            ("POST", ["messages", "batchDelete"]) => {
                let ids = request.body["ids"].as_array().into_iter().flatten();
                let ids: Vec<&str> = ids.filter_map(Value::as_str).collect();
                self.batches.push(ids.len());
                if ids.is_empty() || ids.len() > 1000 {
                    (50, invalid("ids"))
                } else {
                    // Google: "Provides no guarantees that messages were not already deleted".
                    ids.iter().for_each(|id| self.delete(id));
                    (50, (204, Value::Null))
                }
            }
            ("DELETE", ["messages", id]) => {
                let known = self.messages.contains_key(*id);
                self.delete(id);
                (10, (if known { 204 } else { 404 }, Value::Null))
            }
            ("POST", ["messages", "batchModify"]) => {
                let ids = request.body["ids"].as_array().into_iter().flatten();
                let ids: Vec<&str> = ids.filter_map(Value::as_str).collect();
                self.batches.push(ids.len());
                (50, self.modify(&ids, &request.body, true))
            }
            ("POST", ["messages", id, "modify"]) => (5, self.modify(&[id], &request.body, false)),
            ("POST", ["messages", id, "trash"]) => (
                20,
                self.modify(&[id], &json!({"addLabelIds": ["TRASH"]}), false),
            ),
            _ => (0, (404, json!({}))),
        };
        self.units += units;
        answer
    }

    /// A name that is there is refused, and a parent that is not there is not (as Gmail).
    fn create_label(&mut self, fields: &Value) -> (u16, Value) {
        let fields = fields.as_object().cloned().unwrap_or_default();
        let name = fields["name"].as_str().unwrap_or_default().to_owned();
        if self.has_label(&name, None) {
            return (409, json!({}));
        }
        let id = format!("Label_made_{}", self.labels.len() + 1);
        self.labels.insert(id.clone());
        self.label_settings.insert(id.clone(), fields);
        (200, json!({"id": id, "name": name}))
    }

    /// The name of a label: its id, until a request gives it another one.
    pub fn label_name<'a>(&'a self, id: &'a str) -> &'a str {
        let settings = self.label_settings.get(id);
        let own = settings.and_then(|s| s.get("name")?.as_str());
        own.unwrap_or(id)
    }

    /// Whether a label other than `but` has this name.
    fn has_label(&self, name: &str, but: Option<&str>) -> bool {
        let mut others = self.labels.iter().filter(|id| Some(id.as_str()) != but);
        others.any(|id| self.label_name(id).eq_ignore_ascii_case(name))
    }

    /// Changes only this label, also when others have its name in their path (as Gmail).
    fn patch_label(&mut self, id: &str, fields: &Value) -> (u16, Value) {
        if SYSTEM.contains(&id) {
            return invalid("Invalid label");
        }
        if !self.labels.contains(id) {
            return (404, json!({}));
        }
        let name = fields.get("name").and_then(Value::as_str);
        if name.is_some_and(|name| self.has_label(name, Some(id))) {
            return (409, json!({}));
        }
        let settings = self.label_settings.entry(id.into()).or_default();
        settings.extend(fields.as_object().cloned().unwrap_or_default());
        (200, json!({"id": id}))
    }

    /// Only this label: one with a longer path stays. The emails stay too, without it.
    fn delete_label(&mut self, id: &str) -> (u16, Value) {
        if SYSTEM.contains(&id) {
            return invalid("Invalid delete request");
        }
        if !self.labels.remove(id) {
            return (404, json!({}));
        }
        self.label_settings.remove(id);
        let of_label = self.messages.iter().filter(|(_, l)| l.contains(id));
        let of_label: Vec<String> = of_label.map(|(id, _)| id.clone()).collect();
        for message in of_label {
            self.change(&message, &[], &[id]);
        }
        (204, Value::Null)
    }

    fn read_history(&self, request: &Request) -> Value {
        let number = |key| request.query(key).and_then(|n| n.parse::<usize>().ok());
        let since = number("startHistoryId").unwrap_or(1000).max(1000) - 1000;
        let from = number("pageToken").unwrap_or(since);
        let to = (from + self.history_page.unwrap_or(HISTORY_PAGE)).min(self.history.len());
        let kinds: Vec<&String> = (request.query.iter())
            .filter_map(|(key, value)| (key == "historyTypes").then_some(value))
            .collect();
        let of_kind = |record: &&Value| {
            // `labelRemoved` gives `labelsRemoved`.
            let listed = |kind: &&String| {
                let key = match kind.as_str() {
                    "messageAdded" => "messagesAdded",
                    "messageDeleted" => "messagesDeleted",
                    "labelAdded" => "labelsAdded",
                    _ => "labelsRemoved",
                };
                record.get(key).is_some()
            };
            kinds.is_empty() || kinds.iter().any(listed)
        };
        let records: Vec<&Value> = (self.history.get(from..to).into_iter().flatten())
            .filter(of_kind)
            .collect();
        let mut page = json!({
            "historyId": self.history_id().to_string(),
            "history": records,
        });
        if to < self.history.len() {
            page["nextPageToken"] = json!(to.to_string());
        }
        page
    }

    fn list(&self, request: &Request) -> (u16, Value) {
        let number = |key| request.query(key).and_then(|n| n.parse::<usize>().ok());
        let wanted: Vec<&String> = (request.query.iter())
            .filter_map(|(key, value)| (key == "labelIds").then_some(value))
            .collect();
        if !wanted.iter().all(|label| self.knows(label)) {
            return invalid("Invalid label");
        }
        let shown = |labels: &BTreeSet<String>| wanted.iter().all(|label| labels.contains(*label));
        let old = |id: &String| wanted == ["TRASH"] && self.old_trash.contains(id);
        let found = (self.messages.iter()).filter(|(id, labels)| shown(labels) || old(id));
        let ids: Vec<&String> = found.map(|(id, _)| id).collect();
        let from = number("pageToken").unwrap_or(0).min(ids.len());
        let to = (from + number("maxResults").unwrap_or(100)).min(ids.len());
        let page: Vec<Value> = (ids[from..to].iter())
            .map(|id| json!({"id": id, "threadId": id}))
            .collect();
        let mut page = json!({"messages": page, "resultSizeEstimate": ids.len()});
        if to < ids.len() {
            page["nextPageToken"] = json!(to.to_string());
        }
        (200, page)
    }

    fn message(&self, id: &str, format: &str) -> (u16, Value) {
        let Some(labels) = self.messages.get(id) else {
            return (404, json!({}));
        };
        let mut message = json!({"id": id, "threadId": id, "labelIds": labels});
        if format == "raw" {
            message["raw"] = json!("RnJvbTogbGluYUBleGFtcGxlLmNvbQ0KDQpIaQ0K");
        } else if format != "minimal" {
            message["internalDate"] = json!("1794391200000");
            message["snippet"] = json!("Gate change");
            message["payload"] = json!({"mimeType": "text/plain", "headers": [
                {"name": "From", "value": "Lina Haddad <lina@example.com>"},
                {"name": "Subject", "value": format!("Parcel {id}")},
                {"name": "Message-ID", "value": format!("<{id}@example.com>")},
            ]});
        }
        (200, message)
    }
}

fn invalid(message: &str) -> (u16, Value) {
    google_error(400, "invalidArgument", message)
}

fn google_error(code: u16, reason: &str, message: &str) -> (u16, Value) {
    let error = json!({"code": code, "message": message, "errors": [{"reason": reason}]});
    (code, json!({ "error": error }))
}

/// The mailbox behind a server on this machine. The server ends with the test process.
pub struct FakeMailbox {
    uri: String,
    mailbox: Arc<Mutex<Mailbox>>,
}

impl FakeMailbox {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let uri = format!("http://{}", listener.local_addr().unwrap());
        let mailbox = Arc::<Mutex<Mailbox>>::default();
        let shared = Arc::clone(&mailbox);
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let shared = Arc::clone(&shared);
                // An error is the end of the connection.
                std::thread::spawn(move || serve(connection, &shared));
            }
        });
        Self { uri, mailbox }
    }

    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn source(&self) -> GmailSource {
        GmailSource::new(FakeToken::new(TOKEN), &self.uri).unwrap()
    }

    pub fn mailbox(&self) -> MutexGuard<'_, Mailbox> {
        lock(&self.mailbox)
    }
}

fn lock(mailbox: &Mutex<Mailbox>) -> MutexGuard<'_, Mailbox> {
    mailbox.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Request {
    method: String,
    /// Below `users/me/`.
    path: String,
    query: Vec<(String, String)>,
    body: Value,
}

impl Request {
    fn query(&self, key: &str) -> Option<String> {
        let found = self.query.iter().find(|(name, _)| name == key);
        found.map(|(_, value)| value.clone())
    }
}

fn read_request(from: &mut impl BufRead) -> std::io::Result<Option<Request>> {
    let mut first = String::new();
    if from.read_line(&mut first)? == 0 {
        return Ok(None);
    }
    let mut length = 0;
    loop {
        let mut line = String::new();
        from.read_line(&mut line)?;
        let Some((name, value)) = line.trim().split_once(':') else {
            break;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    let mut words = first.split(' ');
    let method = words.next().unwrap_or_default().to_owned();
    let target = format!("http://localhost{}", words.next().unwrap_or_default());
    let url = reqwest::Url::parse(&target).map_err(std::io::Error::other)?;
    Ok(Some(Request {
        method,
        path: url
            .path()
            .trim_start_matches("/gmail/v1/users/me/")
            .to_owned(),
        query: url.query_pairs().into_owned().collect(),
        body: serde_json::from_slice(&body).unwrap_or_default(),
    }))
}

fn serve(connection: TcpStream, mailbox: &Mutex<Mailbox>) -> std::io::Result<()> {
    connection.set_nodelay(true)?;
    let mut from = BufReader::new(connection.try_clone()?);
    let mut to = connection;
    while let Some(request) = read_request(&mut from)? {
        let (delay, retry_after, (status, body)) = {
            let mut mailbox = lock(mailbox);
            (mailbox.requests).push(format!("{} {}", request.method, request.path));
            let sent = format!("{} {}", request.method, request.path);
            if let Some((_, change)) = mailbox.before.take_if(|(before, _)| *before == sent) {
                change(&mut mailbox);
            }
            let mut trouble = None;
            if request.method == "GET" {
                if request.path == "labels" && mailbox.cut_label_lists > 0 {
                    if mailbox.skip_label_lists > 0 {
                        mailbox.skip_label_lists -= 1;
                    } else {
                        mailbox.cut_label_lists -= 1;
                        trouble = Some(Trouble::Cut);
                    }
                } else if request.path.starts_with("messages/") {
                    let status = mailbox.fail_next_read.take();
                    trouble = status.map(|status| Trouble::Status(status, None, "backendError"));
                } else if request.path == "messages" {
                    trouble = mailbox.lists.ask().map(|refusal| match refusal.status() {
                        Some((status, wait)) => Trouble::Status(status, wait, "refused"),
                        None => Trouble::Cut,
                    });
                }
            } else {
                let number = mailbox.changes;
                mailbox.changes += 1;
                trouble = mailbox.trouble.remove(&number);
            }
            match trouble {
                Some(Trouble::Status(status, retry_after, reason)) => {
                    let error = google_error(status, reason, reason);
                    (mailbox.delay, retry_after, error)
                }
                Some(Trouble::Cut) => {
                    mailbox.answer(&request);
                    return Ok(());
                }
                None => {
                    let answer = mailbox.answer(&request);
                    if request.method == "GET"
                        && request.path == "messages"
                        && let Some(change) = mailbox.lists.change()
                    {
                        change(&mut mailbox);
                    }
                    (mailbox.delay, None, answer)
                }
            }
        };
        std::thread::sleep(delay);
        let body = if status == 204 {
            String::new()
        } else {
            body.to_string()
        };
        let retry_after = retry_after.map_or(String::new(), |s| format!("Retry-After: {s}\r\n"));
        let length = body.len();
        write!(
            to,
            "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\n{retry_after}Content-Length: {length}\r\n\r\n{body}"
        )?;
    }
    Ok(())
}
