//! The read sync (RFC 8621 §4.3, §4.4, §4.5), headers only.
//!
//! - **First sync.** The Email state is read first (`Email/get` with no ids), then the Inbox's
//!   id. Then `Email/query` over the whole account, newest first, gives the ids page by page,
//!   and `Email/get` their headers (`Change::Summary`). A page continues after the last id of
//!   the page before (`anchor`, `anchorOffset: 1`): mail that arrives or goes during the
//!   sync does not move the pages, and the changes since the saved state give it later. When
//!   the query ends, `more` stays true: the changes since that state come next, in the same
//!   round.
//! - **Changes.** `Email/changes` since the saved state, at most `limit` or [`CHANGES`], and the
//!   Emails it names by result reference, in one request; `hasMoreChanges` is `more`. `created`
//!   gives a `Summary` (`arrived` when it is in the Inbox); `updated` gives `Flags` and `Folders`
//!   (JMAP does not say which property changed).
//! - **A delete is checked.** An Email keeps its id when it moves (§4.1.1: `id` is immutable,
//!   and a move is an update of `mailboxIds`), so `destroyed` names Emails that left the
//!   account. Still, each destroyed id is asked for again, and only the server's own
//!   `notFound` gives `Deleted`; an Email that the server still has gives its flags and
//!   folders. An id the server leaves out of both lists is an error: the page comes again.
//! - **Expired.** `cannotCalculateChanges` and `anchorNotFound` (`error.rs`), a cursor of
//!   another account, of another window or that this crate did not make: `CursorExpired`, and
//!   the engine syncs from the start.
//! - **Window.** With `Jmap::with_window`, the first sync asks only for mail received on or
//!   after the window edge (`after`); `older` gives the mail before it (`before`), page by
//!   page with the same anchor.

use std::collections::{HashMap, HashSet};

use hyperbox_core::contract::source::{Change, Changes, SyncCursor};
use hyperbox_core::contract::{Error, Result};
use hyperbox_net::Lane;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{Api, Call, call_id};
use crate::email::{self, Email};
use crate::error;
use crate::session::is_id;

const CURSOR_TAG: &str = "jmap-mail1";
const OLDER_TAG: &str = "jmap-older1";
const FOLDER_TAG: &str = "jmap-folder1";
/// The most Emails in one page: headers only, a few KB each.
const PAGE: usize = 200;
/// The changes that one sync asks for at least. Most of them are only flags and Mailboxes: after a
/// move of 5,000 Emails, pages of the engine's size keep the new mail behind them waiting.
const CHANGES: usize = 250;
/// The longest state string kept in a cursor.
const MAX_STATE: usize = 1024;
const DAY: i64 = 86_400;

/// The sync cursor as JSON in [`SyncCursor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    tag: String,
    account: String,
    /// The Email state: the one read before the first sync, then each `newState`.
    email: String,
    inbox: Option<String>,
    /// The sync window in days the cursor was made with; `None`: all mail.
    days: Option<u32>,
    /// Set while the first sync reads its pages.
    first: Option<First>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct First {
    /// The window edge in Unix seconds; `None`: all mail.
    after: Option<i64>,
    /// The last id of the page before.
    anchor: Option<String>,
}

/// The cursor of `older` as JSON.
#[derive(Debug, Serialize, Deserialize)]
struct Older {
    tag: String,
    account: String,
    /// The window edge in Unix seconds.
    before: i64,
    anchor: Option<String>,
}

/// The cursor of `folder_page` as JSON: the folder it belongs to, and the last id given.
#[derive(Debug, Serialize, Deserialize)]
struct Page {
    tag: String,
    account: String,
    folder: String,
    anchor: String,
}

impl State {
    fn read(cursor: &SyncCursor, account: &str, days: Option<u32>) -> Result<Self> {
        let state: State = serde_json::from_str(&cursor.0).map_err(|_| expired())?;
        let anchor_ok = state
            .first
            .as_ref()
            .and_then(|f| f.anchor.as_deref())
            .is_none_or(is_id);
        if state.tag != CURSOR_TAG
            || state.account != account
            || state.days != days
            || !anchor_ok
            || state.inbox.as_deref().is_some_and(|i| !is_id(i))
        {
            return Err(expired());
        }
        Ok(state)
    }

    fn cursor(&self) -> SyncCursor {
        SyncCursor(serde_json::to_string(self).expect("the cursor is plain JSON"))
    }
}

fn expired() -> Error {
    Error::CursorExpired("this mail cursor cannot be used: sync from the start".into())
}

pub(crate) async fn sync(
    api: &Api,
    days: Option<u32>,
    since: Option<&SyncCursor>,
    limit: usize,
) -> Result<Changes> {
    let account = api.session().await?.account.clone();
    let state = match since {
        Some(cursor) => State::read(cursor, &account, days)?,
        None => start(api, &account, days).await?,
    };
    match state.first.clone() {
        Some(first) => first_page(api, state, first, limit).await,
        None => changes(api, state, limit).await,
    }
}

/// A first sync: the Email state before any page, and the Inbox.
async fn start(api: &Api, account: &str, days: Option<u32>) -> Result<State> {
    let calls = [
        Call {
            name: "Email/get",
            args: json!({ "accountId": account, "ids": [], "properties": ["id"] }),
        },
        Call {
            name: "Mailbox/query",
            args: json!({ "accountId": account, "filter": { "role": "inbox" } }),
        },
    ];
    let mut answers = api.call(&calls).await?.into_iter();
    let got = answers.next().ok_or_else(|| error::unreadable())?;
    let inbox = answers.next().ok_or_else(|| error::unreadable())?;
    let inbox = match inbox.get("ids").and_then(Value::as_array) {
        Some(ids) => ids.first().map(id).transpose()?,
        None => return Err(error::unreadable()),
    };
    Ok(State {
        tag: CURSOR_TAG.into(),
        account: account.to_owned(),
        email: state_of(&got, "state")?,
        inbox,
        days,
        first: Some(First {
            after: days.map(window_edge),
            anchor: None,
        }),
    })
}

async fn first_page(api: &Api, mut state: State, first: First, limit: usize) -> Result<Changes> {
    let filter = first.after.map(|after| json!({ "after": utc(after) }));
    let (ids, done) = query(api, &state.account, filter, first.anchor.as_deref(), limit).await?;
    let mut changes = Vec::with_capacity(ids.len());
    let got = get(api, &state.account, &[(&ids, email::SUMMARY)]).await?;
    for found in got.into_iter().flat_map(|g| g.found) {
        changes.push(Change::Summary(found.summary(false)?));
    }
    state.first = match (done, ids.last()) {
        (false, Some(last)) => Some(First {
            anchor: Some(last.clone()),
            ..first
        }),
        _ => None,
    };
    // After the last page, the changes since the state read at the start are waiting.
    Ok(Changes {
        changes,
        cursor: state.cursor(),
        more: true,
        unopened: Vec::new(),
    })
}

async fn changes(api: &Api, mut state: State, limit: usize) -> Result<Changes> {
    let objects = api.session().await?.limits.objects;
    // One round trip: the changes, then the Emails that `created` and `updated` name, by
    // result reference. Each list holds at most `maxChanges` ids, so each `Email/get` stays
    // within `maxObjectsInGet`. `destroyed` is asked apart, and only when it names any: a
    // server can refuse a reference to it (Stalwart 1.3 does).
    let of = |path: &str, properties: &[&str]| Call {
        name: "Email/get",
        args: json!({
            "accountId": state.account,
            "#ids": { "resultOf": call_id(0), "name": "Email/changes", "path": path },
            "properties": properties,
        }),
    };
    let calls = [
        Call {
            name: "Email/changes",
            args: json!({
                "accountId": state.account,
                "sinceState": state.email,
                "maxChanges": limit.max(CHANGES).clamp(1, objects),
            }),
        },
        of("/created", email::SUMMARY),
        of("/updated", email::STATE),
    ];
    let mut answers = api.linked(&calls, Lane::Sync).await?.into_iter();
    let answer = answers.next().ok_or_else(|| error::unreadable())?;
    let new_state = state_of(&answer, "newState")?;
    let more = answer
        .get("hasMoreChanges")
        .and_then(Value::as_bool)
        .ok_or_else(|| error::unreadable())?;
    let list = |key: &str| -> Result<Vec<String>> {
        let ids = answer.get(key).and_then(Value::as_array);
        let ids = ids.ok_or_else(|| error::unreadable())?.iter().map(id);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for id in ids {
            let id = id?;
            if seen.insert(id.clone()) {
                out.push(id);
            }
        }
        Ok(out)
    };
    let (created, updated, destroyed) = (list("created")?, list("updated")?, list("destroyed")?);
    let mut next = |ids: &[String]| -> Result<Got> {
        got(answers.next().ok_or_else(|| error::unreadable())?, ids)
    };
    let (new, changed) = (next(&created)?, next(&updated)?);
    let gone = get(api, &state.account, &[(&destroyed, email::STATE)])
        .await?
        .pop()
        .unwrap_or_default();

    let made: HashSet<&String> = created.iter().collect();
    let mut changes = Vec::new();
    for found in new.found {
        let arrived = state.inbox.as_deref().is_some_and(|i| found.in_folder(i));
        changes.push(Change::Summary(found.summary(arrived)?));
    }
    // An Email made in this page is new already; one named twice is told once.
    let mut told = HashSet::new();
    for found in changed.found.into_iter().chain(gone.found) {
        if made.contains(&found.id) || !told.insert(found.id.clone()) {
            continue;
        }
        changes.push(Change::Flags {
            remote_id: found.id.clone(),
            flags: found.flags(),
        });
        changes.push(Change::Folders {
            folders: found.folders()?,
            remote_id: found.id,
        });
    }
    // A destroyed Email the server still has gave its state above; only the server's own
    // `notFound` is a delete. A created or updated Email that is gone now was destroyed after
    // `newState`: the next changes name it.
    for id in &destroyed {
        if gone.not_found.contains(id) {
            changes.push(Change::Deleted {
                remote_id: id.clone(),
            });
        }
    }
    state.email = new_state;
    Ok(Changes {
        changes,
        cursor: state.cursor(),
        more,
        unopened: Vec::new(),
    })
}

/// One page of the mail received before the window edge, newest first.
pub(crate) async fn older(
    api: &Api,
    days: Option<u32>,
    from: Option<&SyncCursor>,
    limit: usize,
) -> Result<Changes> {
    let Some(days) = days else {
        return Ok(Changes {
            changes: Vec::new(),
            cursor: from.cloned().unwrap_or(SyncCursor(String::new())),
            more: false,
            unopened: Vec::new(),
        });
    };
    let account = api.session().await?.account.clone();
    let mut state = match from {
        None => Older {
            tag: OLDER_TAG.into(),
            account: account.clone(),
            before: window_edge(days),
            anchor: None,
        },
        Some(cursor) => {
            let state: Older = serde_json::from_str(&cursor.0).map_err(|_| expired())?;
            if state.tag != OLDER_TAG
                || state.account != account
                || state.anchor.as_deref().is_some_and(|a| !is_id(a))
            {
                return Err(expired());
            }
            state
        }
    };
    let filter = Some(json!({ "before": utc(state.before) }));
    let (ids, done) = query(api, &account, filter, state.anchor.as_deref(), limit).await?;
    let mut changes = Vec::with_capacity(ids.len());
    for found in get(api, &account, &[(&ids, email::SUMMARY)])
        .await?
        .into_iter()
        .flat_map(|g| g.found)
    {
        changes.push(Change::Summary(found.summary(false)?));
    }
    state.anchor = ids.last().cloned();
    Ok(Changes {
        changes,
        cursor: SyncCursor(serde_json::to_string(&state).expect("the cursor is plain JSON")),
        more: !done,
        unopened: Vec::new(),
    })
}

/// One page of the open folder, newest first (`MailSource::folder_page`): only read, it never
/// moves the account's sync. A cursor of another folder or account is `CursorExpired`.
pub(crate) async fn folder_page(
    api: &Api,
    folder: &str,
    from: Option<&SyncCursor>,
    limit: usize,
) -> Result<Changes> {
    if !is_id(folder) {
        return Err(Error::Invalid("not a JMAP mailbox id".into()));
    }
    let account = api.session().await?.account.clone();
    let anchor = match from {
        None => None,
        Some(cursor) => {
            let page: Page = serde_json::from_str(&cursor.0).map_err(|_| expired())?;
            if page.tag != FOLDER_TAG
                || page.account != account
                || page.folder != folder
                || !is_id(&page.anchor)
            {
                return Err(expired());
            }
            Some(page.anchor)
        }
    };
    let filter = Some(json!({ "inMailbox": folder }));
    let (ids, done) = query(api, &account, filter, anchor.as_deref(), limit).await?;
    let mut changes = Vec::with_capacity(ids.len());
    for found in get(api, &account, &[(&ids, email::SUMMARY)])
        .await?
        .into_iter()
        .flat_map(|g| g.found)
    {
        changes.push(Change::Summary(found.summary(false)?));
    }
    let anchor = ids.last().cloned().or(anchor).unwrap_or_default();
    let page = Page {
        tag: FOLDER_TAG.into(),
        account,
        folder: folder.to_owned(),
        anchor,
    };
    Ok(Changes {
        changes,
        cursor: SyncCursor(serde_json::to_string(&page).expect("the cursor is plain JSON")),
        more: !done,
        unopened: Vec::new(),
    })
}

/// How many times [`folder_ids`] starts again when the last Email of a page leaves the list.
const STARTS: usize = 5;
/// Ids in one page of [`folder_ids`]. A server that gives fewer says so or gives the total.
const IDS: usize = 5000;

/// The ids of all Emails in a mailbox, or of its unread ones. A page continues after the last id of
/// the page before, so mail that comes or goes meanwhile moves no other Email between the pages.
/// When that last Email itself left the list, the list starts again and the ids so far stay.
pub(crate) async fn folder_ids(api: &Api, folder: &str, unread_only: bool) -> Result<Vec<String>> {
    if !is_id(folder) {
        return Err(Error::Invalid("not a JMAP mailbox id".into()));
    }
    let account = api.session_in(Lane::Bulk).await?.account.clone();
    let mailbox = || Call {
        name: "Mailbox/get",
        args: json!({ "accountId": account, "ids": [folder], "properties": ["id"] }),
    };
    let mut filter = json!({ "inMailbox": folder });
    if unread_only {
        filter["notKeyword"] = json!("$seen");
    }
    let mut ids = HashSet::new();
    let mut starts = 0;
    let mut anchor: Option<String> = None;
    let mut anchors = HashSet::new();
    loop {
        let mut args = json!({
            "accountId": account,
            "filter": filter,
            "sort": [{ "property": "receivedAt", "isAscending": false }],
            "collapseThreads": false,
            "calculateTotal": true,
            "limit": IDS,
        });
        let mut calls = Vec::new();
        match &anchor {
            Some(anchor) => {
                args["anchor"] = json!(anchor);
                args["anchorOffset"] = json!(1);
            }
            None => {
                args["position"] = json!(0);
                calls.push(mailbox());
            }
        }
        calls.push(Call {
            name: "Email/query",
            args,
        });
        let answers = match api.call_in(&calls, Lane::Bulk).await {
            Err(Error::CursorExpired(message)) => {
                starts += 1;
                if starts == STARTS {
                    return Err(Error::Server {
                        message,
                        retry_after: None,
                    });
                }
                anchor = None;
                anchors.clear();
                continue;
            }
            Err(Error::Rejected(refused)) if anchor.is_none() => {
                exists(&api.call_in(&[mailbox()], Lane::Bulk).await?.remove(0))?;
                return Err(Error::Rejected(refused));
            }
            answers => answers?,
        };
        if anchor.is_none() {
            exists(&answers[0])?;
        }
        let answer = answers.last().ok_or_else(error::unreadable)?;
        let page = answer.get("ids").and_then(Value::as_array);
        let page = page.ok_or_else(error::unreadable)?;
        let number = |key: &str| answer.get(key).and_then(Value::as_u64);
        let last = page.last().map(id).transpose()?;
        for value in page {
            ids.insert(id(value)?);
        }
        let read_all = match (number("position"), number("total")) {
            (Some(position), Some(total)) => position + page.len() as u64 >= total,
            _ => false,
        };
        match last {
            Some(last) if !read_all => {
                if !anchors.insert(last.clone()) {
                    return Err(error::unreadable());
                }
                anchor = Some(last);
            }
            // Without a total, an empty page is the end.
            None if !read_all && number("total").is_some() => return Err(error::unreadable()),
            _ => return Ok(ids.into_iter().collect()),
        }
    }
}

/// `NotFound` when `answer`, a `Mailbox/get` of one mailbox, does not have it.
fn exists(answer: &Value) -> Result<()> {
    let list = answer.get("list").and_then(Value::as_array);
    match list.ok_or_else(error::unreadable)?.is_empty() {
        true => Err(Error::NotFound(
            "the JMAP server has no such mailbox".into(),
        )),
        false => Ok(()),
    }
}

/// The current state of the Emails `ids` (`MailSource::recheck_members`): the flags and
/// folders of each one the server has, `Deleted` for each one its own `notFound` names.
pub(crate) async fn recheck(api: &Api, ids: &[String]) -> Result<Vec<Change>> {
    if ids.iter().any(|id| !is_id(id)) {
        return Err(Error::Invalid("not a JMAP message id".into()));
    }
    let account = api.session().await?.account.clone();
    let got = get(api, &account, &[(ids, email::STATE)])
        .await?
        .pop()
        .unwrap_or_default();
    let mut changes = Vec::with_capacity(ids.len() * 2);
    for found in got.found {
        changes.push(Change::Flags {
            remote_id: found.id.clone(),
            flags: found.flags(),
        });
        changes.push(Change::Folders {
            folders: found.folders()?,
            remote_id: found.id,
        });
    }
    for id in ids {
        if got.not_found.contains(id) {
            changes.push(Change::Deleted {
                remote_id: id.clone(),
            });
        }
    }
    Ok(changes)
}

/// About how many Emails a first sync brings.
pub(crate) async fn total(api: &Api, days: Option<u32>) -> Result<Option<u64>> {
    let account = api.session().await?.account.clone();
    let filter = days.map(|d| json!({ "after": utc(window_edge(d)) }));
    let call = Call {
        name: "Email/query",
        args: json!({
            "accountId": account, "filter": filter, "limit": 0, "calculateTotal": true,
        }),
    };
    let answer = api.call(&[call]).await?.remove(0);
    Ok(answer.get("total").and_then(Value::as_u64))
}

/// One page of `Email/query`, newest first, after `anchor`: the ids, and whether it was the
/// last page.
async fn query(
    api: &Api,
    account: &str,
    filter: Option<Value>,
    anchor: Option<&str>,
    limit: usize,
) -> Result<(Vec<String>, bool)> {
    let objects = api.session().await?.limits.objects;
    let page = limit.clamp(1, PAGE.min(objects));
    let mut args = json!({
        "accountId": account,
        "filter": filter,
        "sort": [{ "property": "receivedAt", "isAscending": false }],
        "collapseThreads": false,
        "limit": page,
    });
    match anchor {
        Some(anchor) => {
            args["anchor"] = json!(anchor);
            args["anchorOffset"] = json!(1);
        }
        None => args["position"] = json!(0),
    }
    let answer = api
        .call(&[Call {
            name: "Email/query",
            args,
        }])
        .await?
        .remove(0);
    let listed = answer.get("ids").and_then(Value::as_array);
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for value in listed.ok_or_else(|| error::unreadable())? {
        let id = id(value)?;
        if seen.insert(id.clone()) {
            ids.push(id);
        }
    }
    // A server may clamp the limit and says so (RFC 8620 §5.5).
    let asked = answer
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(page, |l| (l as usize).clamp(1, page));
    if ids.len() > page {
        return Err(error::unreadable());
    }
    let done = ids.len() < asked;
    Ok((ids, done))
}

/// One `Email/get` answer for exactly `ids`.
fn got(answer: Value, ids: &[String]) -> Result<Got> {
    let mut reading = Reading::new(ids);
    reading.add(&answer)?;
    reading.done()
}

/// One look at some Emails, as many as one `Email/get` takes: the Email state of the account (for
/// `ifInState`), and the mailboxes that hold each Email. One that the server does not have is not
/// in the answer.
pub(crate) async fn look(
    api: &Api,
    account: &str,
    ids: &[String],
    lane: Lane,
) -> Result<(String, HashMap<String, Vec<String>>)> {
    let get = Call {
        name: "Email/get",
        args: json!({ "accountId": account, "ids": ids, "properties": ["id", "mailboxIds"] }),
    };
    let answer = api.call_in(&[get], lane).await?.remove(0);
    let state = state_of(&answer, "state")?;
    let found = got(answer, ids)?.found.into_iter();
    let found = found.map(|email| Ok((email.id.clone(), email.folders()?)));
    Ok((state, found.collect::<Result<_>>()?))
}

/// The answers of `Email/get` for a set of asked ids: every one is found or not found, once,
/// and nothing else comes, else the answer is unreadable.
struct Reading<'a> {
    asked: HashSet<&'a String>,
    answered: HashSet<String>,
    got: Got,
}

impl<'a> Reading<'a> {
    fn new(ids: &'a [String]) -> Self {
        Self {
            asked: ids.iter().collect(),
            answered: HashSet::new(),
            got: Got::default(),
        }
    }

    fn add(&mut self, answer: &Value) -> Result<()> {
        let list = answer.get("list").and_then(Value::as_array);
        for value in list.ok_or_else(|| error::unreadable())? {
            let email = Email::parse(value)?;
            if !self.asked.contains(&email.id) || !self.answered.insert(email.id.clone()) {
                return Err(error::unreadable());
            }
            self.got.found.push(email);
        }
        match answer.get("notFound") {
            None | Some(Value::Null) => {}
            Some(Value::Array(missing)) => {
                for value in missing {
                    let id = id(value)?;
                    if !self.asked.contains(&id) || !self.answered.insert(id.clone()) {
                        return Err(error::unreadable());
                    }
                    self.got.not_found.insert(id);
                }
            }
            Some(_) => return Err(error::unreadable()),
        }
        Ok(())
    }

    fn done(self) -> Result<Got> {
        if self.answered.len() != self.asked.len() {
            return Err(error::unreadable());
        }
        Ok(self.got)
    }
}

/// What one `Email/get` group gave.
#[derive(Default)]
struct Got {
    found: Vec<Email>,
    not_found: HashSet<String>,
}

/// `Email/get` of each group's ids with its properties, in chunks of `maxObjectsInGet`, in
/// one batch of calls. Every asked id is in `found` or `not_found`, else the answer is
/// unreadable.
async fn get(api: &Api, account: &str, groups: &[(&[String], &[&str])]) -> Result<Vec<Got>> {
    let objects = api.session().await?.limits.objects;
    let mut calls = Vec::new();
    let mut chunks = Vec::new();
    for (ids, properties) in groups {
        let before = calls.len();
        for chunk in ids.chunks(objects) {
            calls.push(Call {
                name: "Email/get",
                args: json!({ "accountId": account, "ids": chunk, "properties": properties }),
            });
        }
        chunks.push(calls.len() - before);
    }
    if calls.is_empty() {
        return Ok(groups.iter().map(|_| Got::default()).collect());
    }
    let mut answers = api.call(&calls).await?.into_iter();
    let mut out = Vec::with_capacity(groups.len());
    for ((ids, _), n) in groups.iter().zip(chunks) {
        let mut reading = Reading::new(ids);
        for answer in answers.by_ref().take(n) {
            reading.add(&answer)?;
        }
        out.push(reading.done()?);
    }
    Ok(out)
}

fn id(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|id| is_id(id))
        .map(str::to_owned)
        .ok_or_else(|| error::unreadable())
}

fn state_of(answer: &Value, key: &str) -> Result<String> {
    answer
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| (1..=MAX_STATE).contains(&s.len()))
        .map(str::to_owned)
        .ok_or_else(|| error::unreadable())
}

/// The window edge of `days`, in Unix seconds.
fn window_edge(days: u32) -> i64 {
    (jiff::Timestamp::now().as_second() - i64::from(days) * DAY).max(0)
}

/// Unix seconds as a JMAP `UTCDate` (`2026-11-20T08:00:00Z`).
fn utc(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds)
        .map(|t| t.to_string())
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_of_another_account_window_or_maker_is_expired() {
        let state = State {
            tag: CURSOR_TAG.into(),
            account: "a1".into(),
            email: "s1".into(),
            inbox: Some("mb-inbox".into()),
            days: Some(30),
            first: Some(First {
                after: Some(5),
                anchor: Some("e9".into()),
            }),
        };
        assert_eq!(State::read(&state.cursor(), "a1", Some(30)).unwrap(), state);
        let mut tag = state.clone();
        tag.tag = "graph-mail1".into();
        let mut anchor = state.clone();
        anchor.first.as_mut().unwrap().anchor = Some("e/9".into());
        for (bad, account, days) in [
            (state.cursor(), "a2", Some(30)),
            (state.cursor(), "a1", None),
            (state.cursor(), "a1", Some(7)),
            (tag.cursor(), "a1", Some(30)),
            (anchor.cursor(), "a1", Some(30)),
            (SyncCursor("{}".into()), "a1", Some(30)),
            (SyncCursor("12345".into()), "a1", Some(30)),
        ] {
            assert!(
                matches!(
                    State::read(&bad, account, days),
                    Err(Error::CursorExpired(_))
                ),
                "{bad:?}"
            );
        }
    }

    /// Fuzz-style: mangled `/get` and `/changes` answers never panic; they are an error or a
    /// value.
    #[test]
    fn untrusted_answers_never_panic() {
        let good = json!({
            "state": "s2", "newState": "s3", "hasMoreChanges": false,
            "created": ["e1"], "updated": ["e2"], "destroyed": ["e3"], "notFound": ["e3"],
            "ids": ["e1", "e2"], "limit": 2,
            "list": [{
                "id": "e1", "threadId": "t1", "mailboxIds": { "mb-inbox": true },
                "keywords": { "$seen": true }, "size": 10, "receivedAt": "2026-11-20T09:00:00Z",
                "preview": "hi", "headers": [{ "name": "Subject", "value": " Hi" }]
            }]
        })
        .to_string()
        .into_bytes();
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let noise = b"{}[]\",:0nul\\\x00\xff\xc3 trueidlist\r\n";
        for round in 0..20_000 {
            let mut bytes = good.clone();
            for _ in 0..(random() % 8 + 1) {
                let at = (random() as usize) % bytes.len();
                match random() % 3 {
                    0 => bytes[at] = noise[(random() as usize) % noise.len()],
                    1 => {
                        bytes.remove(at);
                    }
                    _ => bytes.insert(at, noise[(random() as usize) % noise.len()]),
                }
            }
            if round % 7 == 0 {
                bytes.truncate((random() as usize) % bytes.len());
            }
            let Ok(answer) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let _ = state_of(&answer, "newState");
            for value in answer
                .get("list")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Ok(email) = Email::parse(value) {
                    let summary = email.summary(true).unwrap();
                    let headers = String::from_utf8(summary.headers).unwrap();
                    assert!(headers.ends_with("\r\n"), "{headers:?}");
                    assert_eq!(
                        headers.matches("\r\n\r\n").count(),
                        usize::from(headers != "\r\n")
                    );
                }
            }
            for value in answer
                .get("ids")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let _ = id(value);
            }
        }
    }
}
