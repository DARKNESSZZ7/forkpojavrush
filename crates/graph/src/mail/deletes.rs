//! The changes of [`MailSource::apply_all`](hyperbox_core::contract::source::MailSource::apply_all): many permanent deletes go in `$batch` requests, every
//! other change goes alone.
//!
//! Graph has no request that names the folders of many messages, and a look at each one costs as
//! much as its delete. So one page of the ids in Deleted Items or Junk Email is the look for the
//! [`BATCH`] deletes that follow it at once. Each of them names that folder in its path, as a
//! single delete does. In an account with a folder inside Deleted Items, a look at one message
//! first says which folder to read: the deletes of a whole folder come together.
//!
//! A message that no page shows, or whose delete Graph refuses, goes alone with its own
//! look ([`GraphMail::delete_forever`]).

use std::collections::{HashMap, HashSet};

use futures_util::{StreamExt, stream};
use hyperbox_core::contract::source::{Action, Applied};
use hyperbox_core::groups::stops_account;
use hyperbox_net::Lane;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use super::GraphMail;
use super::apply::{Place, removal};
use super::bins::Bins;
use crate::api::{BATCH, IMMUTABLE_ID, Request};
use crate::error::{self, Asked, Error, Result};

/// Fewer messages go alone: that costs about as much.
const FEW: usize = 4;
/// The most messages that a look asks for their folder: the rest goes alone.
const FOLDERS: usize = 8;
/// Single deletes on their way at the same time: what a mailbox may have.
const TOGETHER: usize = 4;
/// The ids of a page that looks for messages, the most that Graph gives.
const PAGE: usize = 1000;
/// The ids of a page where the page before had more than one batch.
const DENSE_PAGE: usize = 100;

type Results = [Option<Result<Applied>>];

/// A page of a folder's ids.
#[derive(Deserialize)]
struct Page {
    value: Vec<Id>,
    #[serde(rename = "@odata.nextLink")]
    next: Option<String>,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

/// The answer to a `$batch`: its parts come in any order.
#[derive(Deserialize)]
struct Answers {
    responses: Vec<Part>,
}

#[derive(Deserialize)]
struct Part {
    id: String,
    status: u16,
    #[serde(default)]
    headers: HashMap<String, Value>,
    #[serde(default)]
    body: Value,
}

impl Part {
    fn status(&self) -> StatusCode {
        StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// The seconds that Graph asks to wait.
    fn busy(&self) -> Option<u64> {
        let header = |(name, value): (&String, &Value)| {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            let name = HeaderName::from_bytes(name.as_bytes()).ok()?;
            Some((name, HeaderValue::from_str(&value).ok()?))
        };
        let headers: HeaderMap = self.headers.iter().filter_map(header).collect();
        error::busy(self.status(), &headers, &[])
    }
}

/// What a page and the batch after it did.
struct Round {
    /// The ids on the page, and how many of them are to delete.
    ids: usize,
    hits: usize,
    /// The folder has no page after this one.
    last: bool,
    /// The messages of the batch, each with the place of its result and its answer.
    parts: Vec<(usize, String, Option<Part>)>,
}

impl GraphMail {
    /// One result for each action, in the same order. After an error that stops the account, or
    /// one of the server for many messages, nothing more goes out: the rest gets this error.
    pub(super) async fn apply_actions(
        &self,
        actions: &[Action],
        lane: Lane,
    ) -> Vec<Result<Applied>> {
        let mut results = vec![None; actions.len()];
        let stop = self.apply_parts(actions, lane, &mut results).await.err();
        results
            .into_iter()
            .map(|result| result.or_else(|| stop.clone().map(Err)))
            .map(|result| result.expect("only a stop leaves an action out"))
            .map(|result| result.map_err(|e| self.contract(e)))
            .collect()
    }

    async fn apply_parts(
        &self,
        actions: &[Action],
        lane: Lane,
        results: &mut Results,
    ) -> Result<()> {
        let mut deletes = Vec::new();
        for (at, action) in actions.iter().enumerate() {
            match action {
                Action::Delete { remote_id } => deletes.push((at, remote_id.as_str())),
                _ => keep(results, at, self.apply_action(action).await)?,
            }
        }
        if deletes.is_empty() {
            return Ok(());
        }
        let bins = self.bins().await?;
        if deletes.len() >= FEW {
            self.delete_in_batches(&deletes, &bins, lane, results)
                .await?;
        }
        let open: Vec<(usize, &str)> = (deletes.into_iter())
            .filter(|(at, _)| results[*at].is_none())
            .collect();
        // Made before the stream: a closure of the stream that borrows gives no `Send` future.
        let requests: Vec<_> = (open.iter())
            .map(|(_, id)| self.delete_forever(id, &bins, lane))
            .collect();
        let mut answers = stream::iter(requests).buffered(TOGETHER);
        for (at, _) in &open {
            let Some(result) = answers.next().await else {
                break;
            };
            keep(results, *at, result)?;
        }
        Ok(())
    }

    /// Deletes the messages that the pages of their folders show. One without a clear answer gets
    /// no result.
    async fn delete_in_batches(
        &self,
        deletes: &[(usize, &str)],
        bins: &Bins,
        lane: Lane,
        results: &mut Results,
    ) -> Result<()> {
        let mut open: HashMap<&str, usize> = deletes.iter().map(|(at, id)| (*id, *at)).collect();
        // A page without a hit is a request that single deletes do not need.
        let mut empty_pages = 0;
        if !self.has_folder_in_trash() {
            for bin in &bins.special {
                let pages = self.delete_on_pages(bin, &mut open, &mut empty_pages, lane, results);
                if !pages.await? {
                    return Ok(());
                }
            }
            return Ok(());
        }
        let mut read = HashSet::new();
        let mut looks = 0;
        for (_, id) in deletes {
            if !open.contains_key(id) {
                continue;
            }
            if looks == FOLDERS || open.len() < FEW {
                break;
            }
            looks += 1;
            let answer = self.api.send(&self.look_at(id, lane)).await?;
            if !answer.is_success() {
                match self.api.failure(&answer, Asked::Write).await {
                    Error::Rejected(_) | Error::NotFound(_) => continue,
                    error => return Err(error),
                }
            }
            let folder = Place::read(&answer.body)?.parent_folder_id;
            if !self.is_bin(bins, &folder).await? || !read.insert(folder.clone()) {
                continue;
            }
            let pages = self.delete_on_pages(&folder, &mut open, &mut empty_pages, lane, results);
            if !pages.await? {
                break;
            }
        }
        Ok(())
    }

    /// Reads the pages of `bin` and deletes what is in `open`. `false`: Graph takes none of them
    /// this way.
    async fn delete_on_pages(
        &self,
        bin: &str,
        open: &mut HashMap<&str, usize>,
        empty_pages: &mut usize,
        lane: Lane,
        results: &mut Results,
    ) -> Result<bool> {
        let (mut skip, mut top) = (0, PAGE);
        while !open.is_empty() && *empty_pages < open.len() {
            let Some(round) = self.delete_page(bin, skip, top, open, lane).await? else {
                break;
            };
            for (_, id, _) in &round.parts {
                open.remove(id.as_str());
            }
            let left = self.read_parts(&round.parts, results).await?;
            if left == 0 && !round.parts.is_empty() {
                return Ok(false);
            }
            if round.hits > BATCH {
                // The same place again: the deleted ones are not there any more.
                top = DENSE_PAGE;
                continue;
            }
            if round.last {
                break;
            }
            *empty_pages += usize::from(round.hits == 0);
            top = PAGE;
            skip += round.ids - left;
        }
        Ok(true)
    }

    /// Reads one page of `bin` and deletes the first [`BATCH`] messages of `open` on it. `None`:
    /// Graph does not show this page, or does not take the batch.
    async fn delete_page(
        &self,
        bin: &str,
        skip: usize,
        top: usize,
        open: &HashMap<&str, usize>,
        lane: Lane,
    ) -> Result<Option<Round>> {
        let mut url = self.api.url(&["me", "mailFolders", bin, "messages"]);
        url.query_pairs_mut()
            .append_pair("$select", "id")
            .append_pair("$top", &top.to_string())
            .append_pair("$orderby", "receivedDateTime")
            .append_pair("$skip", &skip.to_string());
        let look = Request {
            lane,
            ..Request::get(url, Asked::Write)
        };
        let hits = |page: &Page| -> Vec<(usize, String)> {
            (page.value.iter())
                .filter_map(|m| Some((*open.get(m.id.as_str())?, m.id.clone())))
                .collect()
        };
        let batch = |body: &[u8]| {
            let ids = hits(&page(body)?);
            let parts: Vec<Value> = (ids.iter().take(BATCH).enumerate())
                .map(|(n, (_, id))| self.batched(n, bin, id))
                .collect();
            Ok((!parts.is_empty()).then(|| Request {
                lane,
                ..Request::write(
                    Method::POST,
                    self.api.url(&["$batch"]),
                    Some(json!({ "requests": parts })),
                )
            }))
        };
        let (look, answer) = self.api.look_then_batch(&look, batch).await?;
        if !look.is_success() {
            return match self.api.failure(&look, Asked::Write).await {
                Error::Rejected(_) | Error::NotFound(_) => Ok(None),
                error => Err(error),
            };
        }
        let page = page(&look.body)?;
        let mut answers = HashMap::new();
        if let Some(answer) = answer {
            if !answer.is_success() {
                return match self.api.failure(&answer, Asked::Write).await {
                    Error::Rejected(_) | Error::NotFound(_) => Ok(None),
                    error => Err(error),
                };
            }
            let parsed: Answers =
                serde_json::from_slice(&answer.body).map_err(|_| error::unreadable())?;
            answers.extend(parsed.responses.into_iter().map(|p| (p.id.clone(), p)));
        }
        let hits = hits(&page);
        Ok(Some(Round {
            ids: page.value.len(),
            hits: hits.len(),
            last: page.next.is_none() || page.value.is_empty(),
            parts: (hits.into_iter().take(BATCH).enumerate())
                .map(|(n, (at, id))| (at, id, answers.remove(&n.to_string())))
                .collect(),
        }))
    }

    /// One delete of a batch. The headers of the batch are not for its parts.
    fn batched(&self, n: usize, bin: &str, id: &str) -> Value {
        let url = self.api.url(&removal(bin, id));
        let version = self.api.url(&[]);
        let path = url
            .path()
            .trim_start_matches(version.path().trim_end_matches('/'));
        json!({
            "id": n.to_string(),
            "method": "POST",
            "url": path,
            "headers": { "Prefer": IMMUTABLE_ID },
        })
    }

    /// Keeps the results of a batch and says how many of its messages are not in the folder any
    /// more. An error is for all messages without a result.
    async fn read_parts(
        &self,
        parts: &[(usize, String, Option<Part>)],
        results: &mut Results,
    ) -> Result<usize> {
        let mut left = 0;
        let mut stop = None;
        for (at, _, part) in parts {
            let Some(part) = part else { continue };
            let (status, body) = (part.status(), part.body.to_string());
            let busy = part.busy();
            if status.is_success() {
                results[*at] = Some(Ok(Applied::Gone));
                left += 1;
            } else if error::is_item_not_found(status, body.as_bytes()) {
                left += 1;
            } else if let Some(seconds) = busy {
                let wait = stop.as_ref().map_or(0, |(wait, _)| *wait).max(seconds);
                let error = error::from_status(status, Some(wait), body.as_bytes(), Asked::Write);
                stop = Some((wait, error));
            } else if status.is_server_error() {
                let error = error::from_status(status, None, body.as_bytes(), Asked::Write);
                results[*at] = Some(Err(error));
            }
        }
        if let Some((wait, error)) = stop {
            self.api.hold(wait).await;
            return Err(error);
        }
        // A server that did none of them does not get the others.
        let failed = parts
            .iter()
            .find_map(|(at, ..)| results[*at].clone()?.err());
        match failed {
            Some(error) if left == 0 => Err(error),
            _ => Ok(left),
        }
    }
}

fn page(body: &[u8]) -> Result<Page> {
    serde_json::from_slice(body).map_err(|_| error::unreadable())
}

/// An error that stops the account is for all messages that are left, not for this one only.
fn keep(results: &mut Results, at: usize, result: Result<Applied>) -> Result<()> {
    match result {
        Err(error) if stops_account(&error) => Err(error),
        result => {
            results[at] = Some(result);
            Ok(())
        }
    }
}
