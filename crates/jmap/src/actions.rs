//! Changes to messages: read, flag, answered, move, archive, trash and permanent delete, many of
//! them in one `Email/set` (RFC 8621 §4.6); and a copy stored in a mailbox (`Email/import`).
//!
//! - The updates of one `Email/set` are independent of each other (RFC 8620 §5.3): the server can
//!   refuse one Email and change the others, and its answer names each of them.
//! - A flag change patches only the keywords that changed (`keywords/$seen`), so a change made
//!   in another client stays. A keyword is removed with `null`, never `false`: some servers
//!   refuse `false` as an invalid property.
//! - A move patches only the mailboxes added and removed (`mailboxIds/<id>`). An Email can be
//!   in several mailboxes, so labels work too. Archive is such a move.
//! - Trash sets the Email's mailboxes to the Trash mailbox alone, found by its role. Nothing is
//!   destroyed: the server decides when trashed mail goes, or the person deletes it for good.
//! - A permanent delete destroys an Email only while it is in the Trash or in Spam, and in no
//!   other mailbox. `ifInState` makes the look and the delete one step.
//! - Every change is safe to send again after a lost answer: a patch sets a value and never
//!   toggles one, and a `null` for a keyword or a mailbox that is not there does nothing. So the
//!   same patch gives the same Email. JMAP ids survive a move, so the id never changes (`Applied::Unchanged`).
//! - An Email that the server has no more (`notFound`) is a success: the change has nothing
//!   left to do, and the next sync removes it.

use std::collections::HashSet;

use hyperbox_core::bins::Bins;
use hyperbox_core::contract::model::{FlagChanges, Flags};
use hyperbox_core::contract::source::{Action, Applied};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::groups::stops_account;
use hyperbox_net::Lane;
use serde_json::{Map, Value, json};

use crate::api::{Api, Body, Call};
use crate::session::is_id;
use crate::{error, folders, sync};

/// The looks at some Emails right before their delete. Each change of mail in the account after a
/// look, also a new message, needs a new one.
const LOOKS: usize = 5;

/// The change of one Email in an `Email/set`.
struct Update<'a> {
    /// The place of its action, and of its result.
    at: usize,
    id: &'a str,
    patch: Value,
}

type Results = [Option<Result<Applied>>];

pub(crate) async fn apply(api: &Api, action: &Action) -> Result<Applied> {
    apply_all(api, std::slice::from_ref(action), Lane::Now)
        .await
        .remove(0)
}

/// One result for each action, in the same order. After an error of the server or the connection
/// for a whole request, nothing more goes out: the actions without an answer get this error.
pub(crate) async fn apply_all(api: &Api, actions: &[Action], lane: Lane) -> Vec<Result<Applied>> {
    let mut results = vec![None; actions.len()];
    let stop = change(api, actions, lane, &mut results).await.err();
    results
        .into_iter()
        .map(|result| result.or_else(|| stop.clone().map(Err)))
        .map(|result| result.expect("only a stop leaves an action out"))
        .collect()
}

/// Fills `results`. `Err`: the error that ended the call.
async fn change(api: &Api, actions: &[Action], lane: Lane, results: &mut Results) -> Result<()> {
    // Found again for each call: another client can replace the Trash.
    let mut trash_folder = None;
    let mut updates = Vec::new();
    let mut deletes = Vec::new();
    for (at, action) in actions.iter().enumerate() {
        // Two changes of one Email keep their order.
        if matches!(action, Action::Delete { .. }) {
            update(api, &std::mem::take(&mut updates), lane, results).await?;
        } else {
            delete_forever(api, &std::mem::take(&mut deletes), lane, results).await?;
        }
        let (id, patch) = match action {
            Action::SetFlags { remote_id, changes } => (remote_id, Ok(flags(changes))),
            Action::Move {
                remote_id,
                add,
                remove,
            } => (remote_id, moved(add, remove)),
            Action::Trash { remote_id } => {
                if trash_folder.is_none() {
                    trash_folder = Some(or_stop(trash(api, lane).await)?);
                }
                let folder = trash_folder.clone().expect("found above");
                (
                    remote_id,
                    folder.map(|trash| json!({ "mailboxIds": { trash: true } })),
                )
            }
            Action::Delete { remote_id } => {
                if is_id(remote_id) {
                    deletes.push((at, remote_id.as_str()));
                } else {
                    results[at] = Some(Err(Error::Invalid("not a JMAP message id".into())));
                }
                continue;
            }
        };
        match patch {
            Err(error) => results[at] = Some(Err(error)),
            Ok(_) if !is_id(id) => {
                results[at] = Some(Err(Error::Invalid("not a JMAP message id".into())));
            }
            Ok(patch) if patch.as_object().is_some_and(Map::is_empty) => {
                results[at] = Some(Ok(Applied::Unchanged));
            }
            Ok(patch) => updates.push(Update { at, id, patch }),
        }
    }
    update(api, &updates, lane, results).await?;
    delete_forever(api, &deletes, lane, results).await
}

/// An error that stops the account ends the call; any other one is the action's own.
fn or_stop<T>(result: Result<T>) -> Result<Result<T>> {
    match result {
        Err(error) if stops_account(&error) => Err(error),
        result => Ok(result),
    }
}

/// Sends the updates in as few `Email/set` as the server takes, in order. A part that is too large
/// goes again in smaller ones. A part that the server refuses for another reason goes again in two
/// halves, until the Email that it does not take is alone.
async fn update(
    api: &Api,
    updates: &[Update<'_>],
    lane: Lane,
    results: &mut Results,
) -> Result<()> {
    let mut most = usize::MAX;
    // The parts that are left, the first one last.
    let mut parts = vec![updates];
    while let Some(part) = parts.pop() {
        if part.is_empty() {
            continue;
        }
        // An answer can say that the session changed, so each request asks for it.
        let session = api.session_in(lane).await?;
        let fits = distinct(part).min(most).min(session.limits.set_objects);
        if part.len() > fits {
            let (now, later) = part.split_at(fits);
            parts.extend([later, now]);
            continue;
        }
        let patches: Map<_, _> = part
            .iter()
            .map(|one| (one.id.to_owned(), one.patch.clone()))
            .collect();
        let call = Call {
            name: "Email/set",
            args: json!({ "accountId": session.account, "update": patches }),
        };
        match api.set(call, lane).await {
            Ok(Some(answer)) => read(&answer, part, results),
            Ok(None) if part.len() > 1 => {
                most = part.len() / 2;
                parts.push(part);
            }
            Ok(None) => results[part[0].at] = Some(Err(error::call_too_large())),
            Err(error) if stops_account(&error) || matches!(error, Error::Server { .. }) => {
                return Err(error);
            }
            Err(error) if part.len() == 1 => results[part[0].at] = Some(Err(error)),
            Err(_) => {
                let (first, second) = part.split_at(part.len() / 2);
                parts.extend([second, first]);
            }
        }
    }
    Ok(())
}

/// How many of the first updates are for different Emails: one `Email/set` names an Email once.
fn distinct(updates: &[Update<'_>]) -> usize {
    let mut seen = HashSet::new();
    updates.iter().take_while(|one| seen.insert(one.id)).count()
}

/// What `Email/set` did with each Email of `part`. One that the answer does not name is not done.
fn read(answer: &Value, part: &[Update<'_>], results: &mut Results) {
    let mut unnamed = None;
    for one in part {
        // The value in `updated` can be null.
        let result = if answer["updated"].get(one.id).is_some() {
            Ok(Applied::Unchanged)
        } else {
            match answer["notUpdated"].get(one.id) {
                Some(refusal) if refusal["type"] == "notFound" => Ok(Applied::Unchanged),
                Some(refusal) => Err(error::from_set("Email/set", refusal)),
                None => Err(unnamed.get_or_insert_with(error::unreadable).clone()),
            }
        };
        results[one.at] = Some(result);
    }
}

/// Destroys the Emails that are only in the Trash, in Spam or in one mailbox inside the Trash
/// ([`Bins::leaves`]). One that is also in another mailbox only leaves these, and one that is in
/// none of them stays. Each id comes with the place of its result.
///
/// The change names the state of the look (`ifInState`). When any mail of the account changed after
/// it, the server refuses the whole change, and Hyperbox looks again. So an Email that leaves the
/// Trash right before its delete stays.
///
/// A part that the server refuses goes again in two halves, as in [`update`].
async fn delete_forever(
    api: &Api,
    deletes: &[(usize, &str)],
    lane: Lane,
    results: &mut Results,
) -> Result<()> {
    if deletes.is_empty() {
        return Ok(());
    }
    let bins = match or_stop(folders::bins(api, lane).await)? {
        Ok(bins) => bins,
        Err(error) => {
            for (at, _) in deletes {
                results[*at] = Some(Err(error.clone()));
            }
            return Ok(());
        }
    };
    // The parts that are left, the first one last.
    let mut parts = vec![deletes];
    while let Some(part) = parts.pop() {
        let session = api.session_in(lane).await?;
        let fits = session.limits.objects.min(session.limits.set_objects);
        if part.len() > fits.max(1) {
            let (now, later) = part.split_at(fits.max(1));
            parts.extend([later, now]);
            continue;
        }
        match delete_part(api, &session.account, &bins, part, lane, results).await {
            Ok(()) => {}
            Err(error) if stops_account(&error) || matches!(error, Error::Server { .. }) => {
                return Err(error);
            }
            Err(error) if part.len() == 1 => results[part[0].0] = Some(Err(error)),
            Err(_) => {
                let (first, second) = part.split_at(part.len() / 2);
                parts.extend([second, first]);
            }
        }
    }
    Ok(())
}

/// One look and one `Email/set`, again while the mail of the account changes between the two.
async fn delete_part(
    api: &Api,
    account: &str,
    bins: &Bins,
    part: &[(usize, &str)],
    lane: Lane,
    results: &mut Results,
) -> Result<()> {
    let mut ids: Vec<String> = part.iter().map(|(_, id)| (*id).to_owned()).collect();
    ids.sort_unstable();
    ids.dedup();
    for _ in 0..LOOKS {
        let (state, found) = sync::look(api, account, &ids, lane).await?;
        let mut destroy = Vec::new();
        let mut update = Map::new();
        let mut asked = Vec::new();
        for &(at, id) in part {
            let Some(mailboxes) = found.get(id) else {
                results[at] = Some(Ok(Applied::Gone));
                continue;
            };
            let leaves = bins.leaves(mailboxes.iter().map(String::as_str));
            let (leaves, stays): (Vec<_>, Vec<_>) =
                (mailboxes.iter().cloned()).partition(|m| leaves.contains(&&**m));
            if leaves.is_empty() {
                results[at] = Some(Ok(Applied::Unchanged));
                continue;
            }
            if !stays.is_empty() {
                update.insert(id.to_owned(), moved(&[], &leaves)?);
            } else if !destroy.contains(&id) {
                destroy.push(id);
            }
            asked.push((at, id));
        }
        if asked.is_empty() {
            return Ok(());
        }
        let set = Call {
            name: "Email/set",
            args: json!({
                "accountId": account,
                "ifInState": state,
                "destroy": destroy,
                "update": update,
            }),
        };
        if let Some(answer) = api.set_in_state(set, lane).await? {
            for (at, id) in asked {
                results[at] = Some(deleted(&answer, id));
            }
            return Ok(());
        }
    }
    Err(Error::Server {
        message: "the mail of this account changes all the time".into(),
        retry_after: None,
    })
}

/// What `Email/set` did with the Email `id`, which it destroys or takes out of the Trash.
fn deleted(answer: &Value, id: &str) -> Result<Applied> {
    let destroyed = answer["destroyed"].as_array();
    if destroyed.is_some_and(|ids| ids.iter().any(|one| one == id)) {
        return Ok(Applied::Gone);
    }
    if answer["updated"].get(id).is_some() {
        return Ok(Applied::Unchanged);
    }
    let refusal = answer["notDestroyed"]
        .get(id)
        .or_else(|| answer["notUpdated"].get(id));
    match refusal {
        Some(refusal) if refusal["type"] == "notFound" => Ok(Applied::Gone),
        Some(refusal) => Err(error::from_set("Email/set", refusal)),
        None => Err(error::unreadable()),
    }
}

/// Stores `raw` in the mailbox `folder` with `flags` (`Email/import`).
pub(crate) async fn append(api: &Api, folder: &str, raw: &[u8], flags: Flags) -> Result<()> {
    if !is_id(folder) {
        return Err(Error::Invalid("not a JMAP mailbox id".into()));
    }
    let blob = api
        .upload(Body {
            bytes: raw.to_vec(),
            kind: "message/rfc822",
        })
        .await?;
    let mut keywords = Map::new();
    for (keyword, on) in [
        ("$seen", flags.seen),
        ("$flagged", flags.starred),
        ("$answered", flags.answered),
        ("$draft", flags.draft),
    ] {
        if on {
            keywords.insert(keyword.into(), Value::Bool(true));
        }
    }
    let session = api.session_in(Lane::Now).await?;
    let call = Call {
        name: "Email/import",
        args: json!({
            "accountId": session.account,
            "emails": { "m": { "blobId": blob, "mailboxIds": { folder: true }, "keywords": keywords } },
        }),
    };
    let answer = api.call_in(&[call], Lane::Now).await?.remove(0);
    if answer["created"].get("m").is_some() {
        return Ok(());
    }
    Err(error::from_set("Email/set", &answer["notCreated"]["m"]))
}

/// The keywords that change, as patch paths; `null` removes one.
fn flags(changes: &FlagChanges) -> Value {
    let mut patch = Map::new();
    for (keyword, change) in [
        ("$seen", changes.seen),
        ("$flagged", changes.starred),
        ("$answered", changes.answered),
    ] {
        if let Some(on) = change {
            let value = if on { Value::Bool(true) } else { Value::Null };
            patch.insert(format!("keywords/{keyword}"), value);
        }
    }
    Value::Object(patch)
}

/// The mailboxes added and removed, as patch paths. A mailbox both added and removed is added.
fn moved(add: &[String], remove: &[String]) -> Result<Value> {
    let mut patch = Map::new();
    for id in remove.iter().chain(add) {
        if !is_id(id) {
            return Err(Error::Invalid("not a JMAP mailbox id".into()));
        }
    }
    for id in remove {
        patch.insert(format!("mailboxIds/{id}"), Value::Null);
    }
    for id in add {
        patch.insert(format!("mailboxIds/{id}"), Value::Bool(true));
    }
    Ok(Value::Object(patch))
}

/// The id of the mailbox with the `trash` role.
async fn trash(api: &Api, lane: Lane) -> Result<String> {
    let session = api.session_in(lane).await?;
    let call = Call {
        name: "Mailbox/query",
        args: json!({ "accountId": session.account, "filter": { "role": "trash" } }),
    };
    let answer = api.call_in(&[call], lane).await?.remove(0);
    let id = answer["ids"]
        .as_array()
        .and_then(|ids| ids.first())
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Rejected("this account has no Trash folder".into()))?;
    if !is_id(id) {
        return Err(error::unreadable());
    }
    Ok(id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_patch_only_what_changed_and_remove_with_null() {
        let patch = flags(&FlagChanges {
            seen: Some(true),
            starred: Some(false),
            answered: None,
        });
        assert_eq!(
            patch,
            json!({ "keywords/$seen": true, "keywords/$flagged": null })
        );
        assert_eq!(flags(&FlagChanges::default()), json!({}));
    }

    #[test]
    fn a_move_patches_the_mailboxes_and_refuses_a_bad_id() {
        let patch = moved(&["mb-archive".into()], &["mb-inbox".into()]).unwrap();
        assert_eq!(
            patch,
            json!({ "mailboxIds/mb-inbox": null, "mailboxIds/mb-archive": true })
        );
        assert!(matches!(
            moved(&["a/b".into()], &[]),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn set_errors_map_to_what_the_app_does() {
        assert!(matches!(
            error::from_set("Email/set", &json!({ "type": "rateLimit" })),
            Error::Server { .. }
        ));
        for kind in [
            "invalidProperties",
            "tooManyMailboxes",
            "forbidden",
            "",
            "x",
        ] {
            assert!(
                matches!(
                    error::from_set("Email/set", &json!({ "type": kind })),
                    Error::Rejected(_)
                ),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_message_is_gone_only_when_the_server_says_so() {
        let gone = [
            json!({ "destroyed": ["m1"] }),
            json!({ "destroyed": null, "notDestroyed": { "m1": { "type": "notFound" } } }),
            json!({ "notUpdated": { "m1": { "type": "notFound" } } }),
        ];
        for answer in gone {
            let applied = deleted(&answer, "m1").unwrap();
            assert_eq!(applied, Applied::Gone, "{answer}");
        }
        let left = json!({ "updated": { "m1": null }, "destroyed": [] });
        assert_eq!(deleted(&left, "m1").unwrap(), Applied::Unchanged);
        let refused = json!({ "notDestroyed": { "m1": { "type": "forbidden" } } });
        assert!(matches!(deleted(&refused, "m1"), Err(Error::Rejected(_))));
        let unclear = [
            json!({}),
            json!({ "destroyed": [] }),
            json!({ "destroyed": "m1" }),
            json!({ "destroyed": ["m2"], "updated": { "m2": null } }),
            json!({ "notDestroyed": { "m2": { "type": "notFound" } } }),
        ];
        for answer in unclear {
            let result = deleted(&answer, "m1");
            assert!(matches!(result, Err(Error::Server { .. })), "{answer}");
        }
    }
}
