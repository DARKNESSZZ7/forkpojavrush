//! Did the folder list change since the last one? `mailFolders/delta` answers it with one
//! request, where the list needs one for each folder with folders inside.
//!
//! The answer only saves requests. The list itself always comes from `folders.rs`: a refused
//! delta (Graph refuses it for a full mailbox, 403 `ErrorQuotaExceeded`), one that cannot be
//! read and an expired link all mean "read the list". Only what is about the account (no
//! connection, a refused sign-in, a busy Graph) is an error.
//!
//! The link is taken before the list is read, so a change in between comes again. A row is no
//! change when it says the same as the list: new mail can bring a row, because it changes the
//! counts of its folder.

use std::collections::{HashMap, HashSet};

use reqwest::{StatusCode, Url};
use serde_json::Value;

use super::GraphMail;
use super::folders::{MAX_FOLDERS, Row, is_about_the_account};
use crate::api::{self, Request};
use crate::error::{Asked, Result};

/// No `$expand` here: Graph can refuse a delta request with one.
const FIELDS: &str = "id,displayName,parentFolderId,childFolderCount";
/// The path of a delta link, in lower case.
const PATH: &str = "/v1.0/me/mailfolders/delta";

/// The place in the changes that belongs to one list.
#[derive(Debug, Clone)]
pub(super) struct Followed {
    link: Url,
    rows: Rows,
}

/// What the server said last of each folder, also of those that Hyperbox leaves out.
#[derive(Debug, Clone, Default)]
pub(super) struct Rows(HashMap<String, Facts>);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Facts {
    name: Option<String>,
    parent: Option<String>,
    children: Option<u64>,
}

pub(super) enum Told {
    Same(Followed),
    /// The place after the change, for the list that is read now.
    Changed(Followed),
    Expired,
    Refused,
}

impl Rows {
    /// Takes the values that `row` has; `true` when one of them is new.
    pub(super) fn take(&mut self, row: &Row) -> bool {
        let new = !self.0.contains_key(&row.id);
        let facts = self.0.entry(row.id.clone()).or_default();
        let before = facts.clone();
        facts.name = row.name.clone().or(facts.name.take());
        facts.parent = row.parent.clone().or(facts.parent.take());
        facts.children = row.children.or(facts.children);
        new || *facts != before
    }
}

impl Followed {
    pub(super) fn take_list(&mut self, rows: &[Row]) {
        for row in rows {
            self.rows.take(row);
        }
    }
}

impl GraphMail {
    /// The place before the next list. `None`: Graph refuses the question.
    pub(super) async fn follow_folders(&self) -> Result<Option<Followed>> {
        let mut url = self.api.url(&["me", "mailFolders", "delta"]);
        url.query_pairs_mut().append_pair("$select", FIELDS);
        Ok(match self.told(url, Rows::default()).await? {
            Told::Same(place) | Told::Changed(place) => Some(place),
            Told::Expired | Told::Refused => None,
        })
    }

    pub(super) async fn folder_changes(&self, place: Followed) -> Result<Told> {
        self.told(place.link, place.rows).await
    }

    async fn told(&self, first: Url, mut rows: Rows) -> Result<Told> {
        let mut changed = false;
        let mut links = HashSet::new();
        let mut url = first;
        loop {
            let answer = self
                .api
                .send(&Request::get(url.clone(), Asked::Folder))
                .await?;
            if is_about_the_account(&answer) {
                return Err(self.api.failure(&answer, Asked::Read).await);
            }
            if !answer.is_success() {
                log::info!("Microsoft Graph gives no folder changes: {}", answer.status);
                return Ok(match answer.status {
                    StatusCode::GONE => Told::Expired,
                    _ => Told::Refused,
                });
            }
            let Ok(body) = serde_json::from_slice::<Value>(&answer.body) else {
                return Ok(Told::Refused);
            };
            let Some(items) = body.get("value").and_then(Value::as_array) else {
                return Ok(Told::Refused);
            };
            for item in items {
                let Some(row) = Row::read(item) else {
                    return Ok(Told::Refused);
                };
                changed |= match item.get("@removed") {
                    Some(_) => rows.0.remove(&row.id).is_some(),
                    None => rows.take(&row),
                };
            }
            let link = |name| {
                let link = api::graph_link(body.get(name)?.as_str()?)?;
                link.path().eq_ignore_ascii_case(PATH).then_some(link)
            };
            if let Some(link) = link("@odata.deltaLink") {
                let place = Followed { link, rows };
                return Ok(match changed {
                    true => Told::Changed(place),
                    false => Told::Same(place),
                });
            }
            match link("@odata.nextLink") {
                Some(next) if links.insert(next.to_string()) && rows.0.len() <= MAX_FOLDERS => {
                    url = next;
                }
                _ => return Ok(Told::Refused),
            }
        }
    }
}
