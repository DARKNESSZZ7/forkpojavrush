//! All messages of a folder by their ids, for a change of every email of it.
//!
//! Graph pages this list with a number of messages (`$skip`). A message that leaves the folder
//! between two pages would move the one after the page to a place that was read already. So the
//! list goes from the oldest message, where new mail comes at the end, and each page starts with
//! the last message of the page before. When another message is there, the list starts again, and
//! the ids so far stay.

use std::collections::HashSet;

use hyperbox_net::Lane;
use reqwest::Url;
use serde_json::Value;

use super::GraphMail;
use crate::api::Request;
use crate::error::{self, Asked, Result};

/// Graph's message list gives at most 1000.
const PAGE: &str = "1000";
/// How many times a list starts again.
const STARTS: usize = 5;

impl GraphMail {
    /// The ids of the messages in `folder`, or of its unread ones.
    pub(crate) async fn list_ids(&self, folder: &str, unread_only: bool) -> Result<Vec<String>> {
        let target = self.resolve_folder(folder).await?;
        let mut ids = HashSet::new();
        for _ in 0..STARTS {
            if self.list_once(&target, unread_only, &mut ids).await? {
                return Ok(ids.into_iter().collect());
            }
        }
        Err(error::list_changes())
    }

    /// Reads the list one time. `false`: it changed under the pages.
    async fn list_once(
        &self,
        folder: &str,
        unread_only: bool,
        ids: &mut HashSet<String>,
    ) -> Result<bool> {
        let mut last: Option<(usize, String)> = None;
        loop {
            let skip = last.as_ref().map_or(0, |(at, _)| *at);
            let request = Request {
                lane: Lane::Bulk,
                ..Request::get(self.ids_link(folder, unread_only, skip), Asked::Read)
            };
            let answer = self.api().send(&request).await?;
            if !answer.is_success() {
                return Err(self.folder_page_error(&answer).await);
            }
            let body: Value =
                serde_json::from_slice(&answer.body).map_err(|_| error::unreadable())?;
            let items = body.get("value").and_then(Value::as_array);
            let page = items
                .ok_or_else(error::unreadable)?
                .iter()
                .map(|item| item.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect::<Option<Vec<String>>>()
                .ok_or_else(error::unreadable)?;
            if let Some((_, id)) = &last
                && page.first() != Some(id)
            {
                return Ok(false);
            }
            let end = (skip + page.len()).checked_sub(1).zip(page.last().cloned());
            ids.extend(page);
            if body.get("@odata.nextLink").is_none() {
                return Ok(true);
            }
            if end.as_ref().is_none_or(|(at, _)| *at == skip) {
                // More mail, and no page that brings it.
                return Err(error::link_loop());
            }
            last = end;
        }
    }

    fn ids_link(&self, folder: &str, unread_only: bool, skip: usize) -> Url {
        let mut url = self.api().url(&["me", "mailFolders", folder, "messages"]);
        let mut query = url.query_pairs_mut();
        query.append_pair("$select", "id").append_pair("$top", PAGE);
        if unread_only {
            // Graph takes a filter with an order only when the filter names the property of the
            // order first.
            let filter = "receivedDateTime ge 1900-01-01T00:00:00Z and isRead eq false";
            query.append_pair("$filter", filter);
        }
        query.append_pair("$orderby", "receivedDateTime");
        if skip > 0 {
            query.append_pair("$skip", &skip.to_string());
        }
        drop(query);
        url
    }
}
