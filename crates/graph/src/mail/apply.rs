//! Changes to one message: read, flag, move, archive, trash and delete.
//!
//! - A flag change is one `PATCH /me/messages/{id}` with only the flags that changed, so a
//!   change made in another client stays. Graph v1.0 has no "answered" state to write, and the
//!   sync reports none (as the Gmail API): `answered` is not sent.
//! - A Graph message is in exactly one folder. A move is `POST /me/messages/{id}/move` to the
//!   one folder it is added to; archive is such a move (`ArchiveMode::MoveToArchive`). Trash is
//!   a move to the well-known `deleteditems`, never a `DELETE`.
//! - Only `Action::Delete` deletes for good (`permanentDelete`), and only a message that the look
//!   right before it shows in Deleted Items, in a folder inside it or in Junk Email (`bins.rs`).
//!   Many at once: `deletes.rs`.
//! - Every change is safe to send again after a lost answer: the same flags, or a move to the
//!   folder the message is in already, which changes nothing. Immutable ids stay on a move, so
//!   the id never changes (`Applied::Unchanged`); the engine then keeps the message through a
//!   full sync's sweep, which may have read its new folder before the move.
//! - Success is the 2xx status. The answer's body (the whole message) is not read: a large
//!   message never turns a change Graph made into an error. A trash of a message Graph has no
//!   more (404 `ErrorItemNotFound`) has reached its goal: a success too.

use hyperbox_core::contract::model::FlagChanges;
use hyperbox_core::contract::source::{Action, Applied};
use hyperbox_net::{Answer, Lane};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::GraphMail;
use super::bins::Bins;
use crate::api::{Body, Request};
use crate::error::{self, Asked, Result};

/// Graph's well-known name of the Deleted Items folder; `move` takes it as a destination.
const DELETED_ITEMS: &str = "deleteditems";
/// The looks at a message that leaves the folder right before its delete, or that is in a folder
/// inside Deleted Items.
const LOOKS: usize = 3;

/// Where a message is.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Place {
    pub(super) parent_folder_id: String,
}

impl Place {
    pub(super) fn read(body: &[u8]) -> Result<Self> {
        serde_json::from_slice(body).map_err(|_| error::unreadable())
    }
}

impl GraphMail {
    pub(crate) async fn apply_action(&self, action: &Action) -> Result<Applied> {
        match action {
            Action::SetFlags { remote_id, changes } => {
                if let Some(body) = flags_body(changes) {
                    let url = self.api.url(&["me", "messages", remote_id]);
                    self.write(Request::write(Method::PATCH, url, Some(body)), false)
                        .await?;
                }
            }
            Action::Move {
                remote_id,
                add,
                remove,
            } => {
                if let Some(target) = target(add, remove)? {
                    self.write(self.move_to(remote_id, target), false).await?;
                    self.own_moves.note(remote_id, target);
                }
            }
            Action::Trash { remote_id } => {
                self.write(self.move_to(remote_id, DELETED_ITEMS), true)
                    .await?;
                if let Some(trash) = self.known_trash() {
                    self.own_moves.note(remote_id, &trash);
                }
            }
            Action::Delete { remote_id } => {
                let bins = self.bins().await?;
                return self.delete_forever(remote_id, &bins, Lane::Now).await;
            }
        }
        Ok(Applied::Unchanged)
    }

    /// Deletes a message for good while it is in Deleted Items, in a folder inside it or in Junk
    /// Email. In every other folder it stays, also in one below Junk Email.
    pub(super) async fn delete_forever(
        &self,
        remote_id: &str,
        bins: &Bins,
        lane: Lane,
    ) -> Result<Applied> {
        let look = self.look_at(remote_id, lane);
        // Graph does not say what it does with a message that is not in the folder of the path,
        // so this path is only the second guard.
        let delete = |body: &[u8]| {
            let place = Place::read(body)?;
            let path = removal(&place.parent_folder_id, remote_id);
            Ok(bins.has(&place.parent_folder_id).then(|| Request {
                body: Some(Body::Empty),
                ..Request::write(Method::POST, self.api.url(&path), None)
            }))
        };
        for _ in 0..LOOKS {
            let (seen, deleted) = self.api.look_then(&look, delete).await?;
            let missing = |a: &Answer| error::is_item_not_found(a.status, &a.body);
            match deleted {
                Some(answer) if answer.status.is_success() => return Ok(Applied::Gone),
                // It left this folder: only a new look says if it is in another one.
                Some(answer) if missing(&answer) => {}
                Some(answer) => return Err(self.api.failure(&answer, Asked::Write).await),
                // Only the list of the folders says if this one is inside Deleted Items.
                None if seen.is_success() => {
                    let place = Place::read(&seen.body)?;
                    if !self.is_bin(bins, &place.parent_folder_id).await? {
                        return Ok(Applied::Unchanged);
                    }
                }
                None if missing(&seen) => return Ok(Applied::Gone),
                None if seen.status == StatusCode::NOT_FOUND => break,
                None => return Err(self.api.failure(&seen, Asked::Write).await),
            }
        }
        Err(error::message_missing())
    }

    /// The request for the folder of a message.
    pub(super) fn look_at(&self, remote_id: &str, lane: Lane) -> Request {
        let mut url = self.api.url(&["me", "messages", remote_id]);
        url.query_pairs_mut()
            .append_pair("$select", "id,parentFolderId");
        Request {
            lane,
            ..Request::get(url, Asked::Write)
        }
    }

    fn move_to(&self, remote_id: &str, folder: &str) -> Request {
        let url = self.api.url(&["me", "messages", remote_id, "move"]);
        Request::write(Method::POST, url, Some(json!({ "destinationId": folder })))
    }

    /// Sends one change. With `gone_ok`, a message Graph has no more (404
    /// `ErrorItemNotFound`) is a success.
    async fn write(&self, request: Request, gone_ok: bool) -> Result<()> {
        let answer = self.api.send(&request).await?;
        if answer.status.is_success()
            || gone_ok && error::is_item_not_found(answer.status, &answer.body)
        {
            return Ok(());
        }
        Err(self.api.failure(&answer, Asked::Write).await)
    }
}

/// The path that deletes the message `remote_id` of `folder` for good.
pub(super) fn removal<'a>(folder: &'a str, remote_id: &'a str) -> [&'a str; 6] {
    [
        "me",
        "mailFolders",
        folder,
        "messages",
        remote_id,
        "permanentDelete",
    ]
}

/// The JSON of a flag change; `None` when nothing Graph keeps changes.
fn flags_body(changes: &FlagChanges) -> Option<Value> {
    let mut body = Map::new();
    if let Some(seen) = changes.seen {
        body.insert("isRead".into(), seen.into());
    }
    if let Some(starred) = changes.starred {
        let status = if starred { "flagged" } else { "notFlagged" };
        body.insert("flag".into(), json!({ "flagStatus": status }));
    }
    (!body.is_empty()).then_some(Value::Object(body))
}

/// The folder a move puts the message in; `None` when the move changes nothing. A message is
/// in one folder: a move to two folders, or out of a folder to none, is refused before any
/// request.
fn target<'a>(add: &'a [String], remove: &[String]) -> Result<Option<&'a str>> {
    let mut targets: Vec<&str> = add
        .iter()
        .filter(|f| !remove.contains(f))
        .map(String::as_str)
        .collect();
    targets.dedup();
    match targets.as_slice() {
        [] if remove.iter().all(|f| add.contains(f)) => Ok(None),
        [] => Err(error::rejected(
            "an Outlook message must stay in a folder: choose a folder to move it to",
        )),
        [one] => Ok(Some(one)),
        _ => Err(error::rejected(
            "an Outlook message is in one folder: it cannot go to two",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_move_has_one_target_or_none() {
        let ok = |add: &[&str], remove: &[&str]| {
            target(&list(add), &list(remove))
                .unwrap()
                .map(str::to_owned)
        };
        assert_eq!(ok(&["a"], &["inbox"]).as_deref(), Some("a"));
        assert_eq!(ok(&["a"], &[]).as_deref(), Some("a"));
        assert_eq!(ok(&["a", "a"], &["inbox"]).as_deref(), Some("a"));
        assert_eq!(ok(&[], &[]), None);
        assert_eq!(ok(&["a"], &["a"]), None);
        for (add, remove) in [
            (&[][..], &["inbox"][..]),
            (&["a", "b"][..], &[][..]),
            (&["a", "b", "a"][..], &["inbox"][..]),
        ] {
            assert!(
                matches!(
                    target(&list(add), &list(remove)),
                    Err(error::Error::Rejected(_))
                ),
                "{add:?} {remove:?}"
            );
        }
    }

    #[test]
    fn a_flag_change_sends_only_what_changed() {
        let body = |seen, starred, answered| {
            flags_body(&FlagChanges {
                seen,
                starred,
                answered,
            })
        };
        assert_eq!(
            body(Some(true), None, None),
            Some(json!({ "isRead": true }))
        );
        assert_eq!(
            body(Some(false), Some(true), Some(true)),
            Some(json!({ "isRead": false, "flag": { "flagStatus": "flagged" } }))
        );
        assert_eq!(
            body(None, Some(false), None),
            Some(json!({ "flag": { "flagStatus": "notFlagged" } }))
        );
        assert_eq!(body(None, None, Some(true)), None);
        assert_eq!(body(None, None, None), None);
    }
}
