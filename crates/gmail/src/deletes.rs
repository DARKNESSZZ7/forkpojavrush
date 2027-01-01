//! The permanent deletes of [`MailSource::apply_all`](hyperbox_core::contract::source::MailSource::apply_all).
//!
//! `messages.batchDelete` takes 1,000 Messages and deletes each one wherever it is, and its answer
//! names none. A look at the labels of each Message costs more than its delete. So the lists of the
//! trash and of Spam name the Messages that may go, and the history right before the delete names
//! the ones that left these two since ([`Api::delete_listed`](crate::http::Api::delete_listed)).
//! The history starts before the lists, at the start of the last sync or at the look of the delete
//! before, so a list that is a little old does no harm.
//!
//! A Message that is in no list, or that left, goes alone, with a look at its labels.

use std::collections::HashMap;
use std::sync::PoisonError;

use futures_util::{StreamExt, stream};
use hyperbox_core::contract::source::Applied;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::groups::stops_account;
use hyperbox_net::Lane;
use reqwest::Method;

use crate::GmailSource;
use crate::http::LABELS_ONLY;
use crate::labels;
use crate::many::{Part, Results, TOGETHER, keep};
use crate::quota;
use crate::sync::{self, MAX_PAGE};

/// Fewer Messages go alone: that costs about as much.
const FEW: usize = 4;

/// The quota units of one Message alone: the look and the delete.
fn alone() -> usize {
    let look = quota::cost(&Method::GET, &["messages", ""], LABELS_ONLY);
    (look + quota::cost(&Method::DELETE, &["messages", ""], &[])) as usize
}

impl GmailSource {
    /// A history id that is older than every list from now on. `None`: Gmail does not have the
    /// history of the last one any more.
    pub(crate) fn note_history(&self, id: Option<String>) {
        *self.history.lock().unwrap_or_else(PoisonError::into_inner) = id;
    }

    fn noted_history(&self) -> Option<String> {
        let noted = self.history.lock().unwrap_or_else(PoisonError::into_inner);
        noted.clone()
    }

    /// Deletes one Message for good while it is in the trash or in Spam.
    pub(crate) async fn delete_one(&self, id: &str, lane: Lane) -> Result<Applied> {
        let deleted = self.api.delete_message(id, labels::in_trash_or_spam, lane);
        match deleted.await {
            Ok(true) | Err(Error::NotFound(_)) => Ok(Applied::Gone),
            Ok(false) => Ok(Applied::Unchanged),
            Err(e) => Err(e),
        }
    }

    /// At most 1,000 Messages. An error is for every one that has no result yet.
    pub(crate) async fn delete_many(
        &self,
        part: Part<'_>,
        lane: Lane,
        results: &mut Results,
    ) -> Result<()> {
        if part.len() >= FEW {
            let since = match self.noted_history() {
                Some(since) => since,
                None => {
                    let now = sync::history_id(&self.api, lane).await?;
                    self.note_history(Some(now.clone()));
                    now
                }
            };
            self.delete_together(part, &since, lane, results).await?;
            let open = part.iter().filter(|(at, _)| results[*at].is_none());
            if open.count() >= FEW {
                // An answer can get lost after the delete.
                let deleted = self.api.deleted_since(&since, lane).await?;
                for (at, id) in part {
                    if deleted.contains(*id) {
                        results[*at].get_or_insert(Ok(Applied::Gone));
                    }
                }
            }
        }
        let open: Vec<(usize, &str)> = (part.iter().copied())
            .filter(|(at, _)| results[*at].is_none())
            .collect();
        // Made before the stream: a closure of the stream that borrows gives no `Send` future.
        let requests: Vec<_> = open
            .iter()
            .map(|(_, id)| self.delete_one(id, lane))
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

    /// Deletes the Messages that are in the lists of the trash and Spam. The others get no result.
    async fn delete_together(
        &self,
        part: Part<'_>,
        since: &str,
        lane: Lane,
        results: &mut Results,
    ) -> Result<()> {
        let listed = self.in_the_bins(part, lane).await?;
        if listed.len() < FEW {
            return Ok(());
        }
        let ids: Vec<&str> = listed.iter().map(|(_, id)| *id).collect();
        match self.api.delete_listed(&ids, since, lane).await {
            Ok(Some(look)) => {
                for (at, id) in listed {
                    if !look.left.contains(id) {
                        results[at] = Some(Ok(Applied::Gone));
                    }
                }
                // The next lists are newer than this look, and the history is long after it.
                if let Some(now) = look.now {
                    self.note_history(Some(now));
                }
                Ok(())
            }
            Ok(None) => {
                self.note_history(None);
                Ok(())
            }
            Err(error) if stops_account(&error) || matches!(error, Error::Server { .. }) => {
                Err(error)
            }
            // The sign-in may not delete for good.
            Err(error @ Error::Rejected(_)) if error == crate::error::may_not_delete() => {
                for (at, _) in listed {
                    results[at] = Some(Err(error.clone()));
                }
                Ok(())
            }
            // Gmail does not take one of the ids: each one alone shows which.
            Err(_) => Ok(()),
        }
    }

    /// The Messages of `part` that the lists of the trash and Spam have. It reads no more pages
    /// than what the rest costs alone.
    async fn in_the_bins<'a>(&self, part: Part<'a>, lane: Lane) -> Result<Vec<(usize, &'a str)>> {
        let mut open: HashMap<&str, usize> = part.iter().map(|(at, id)| (*id, *at)).collect();
        let mut listed = Vec::new();
        let page_units = quota::cost(&Method::GET, &["messages"], &[]) as usize;
        let mut spent = 0;
        for label in [labels::TRASH, labels::SPAM] {
            let mut page: Option<String> = None;
            while !open.is_empty() && spent < open.len() * alone() {
                spent += page_units;
                let only = [label];
                let list = sync::list(&self.api, lane, None, &only, page.as_deref(), MAX_PAGE);
                let list = match list.await {
                    Err(Error::Rejected(_) | Error::CursorExpired(_) | Error::NotFound(_)) => break,
                    list => list?,
                };
                for message in list.messages {
                    if let Some((id, at)) = open.remove_entry(message.id.as_str()) {
                        listed.push((at, id));
                    }
                }
                match list.next_page_token {
                    Some(next) if page.as_ref() != Some(&next) => page = Some(next),
                    _ => break,
                }
            }
        }
        Ok(listed)
    }
}
