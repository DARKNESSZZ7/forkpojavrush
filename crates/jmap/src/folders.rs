//! The folder list: `Mailbox/query` for the ids, page by page, then `Mailbox/get` in chunks
//! of `maxObjectsInGet` (RFC 8621 §2).
//!
//! A mailbox list that changed between two query pages (a new `queryState`) is `Server`: a
//! later try reads it whole. A missing folder would look like a deleted one to the engine.
//!
//! `isSubscribed` says which folders are hidden. On a server that does not subscribe a user to
//! each new mailbox, it says something only when one folder without a role has it.

use std::collections::HashSet;

use hyperbox_core::bins::Bins;
use hyperbox_core::contract::model::FolderRole;
use hyperbox_core::contract::source::{FolderRights, RemoteFolder};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::{folder_names, new_folder};
use hyperbox_net::Lane;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::api::{Api, Call};
use crate::error;
use crate::session::is_id;

/// More folders than this is not a mailbox this crate lists.
const MAX_FOLDERS: usize = 10_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Query {
    query_state: String,
    ids: Vec<String>,
}

#[derive(Deserialize)]
struct Got {
    list: Vec<Mailbox>,
}

/// The place, the subscription and the rights are read value by value: a wrong one counts as a
/// missing one, because an account must not stop for them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Mailbox {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    parent_id: Value,
    #[serde(default)]
    sort_order: Value,
    #[serde(default)]
    is_subscribed: Value,
    #[serde(default)]
    my_rights: Value,
}

/// The folders whose mail can be deleted for good.
pub(crate) async fn bins(api: &Api, lane: Lane) -> Result<Bins> {
    Ok(Bins::of(&folders(api, lane).await?))
}

pub(crate) async fn folders(api: &Api, lane: Lane) -> Result<Vec<RemoteFolder>> {
    let mut folders = listed(api, lane).await?;
    let count = subscriptions_count(api, &folders);
    for folder in &mut folders {
        folder.hidden &= count && folder.role.is_none();
    }
    Ok(folders)
}

fn subscriptions_count(api: &Api, listed: &[RemoteFolder]) -> bool {
    api.subscribes_new_mailboxes() || listed.iter().any(|f| f.role.is_none() && !f.hidden)
}

/// Makes one folder. It gets a subscription only when the others have theirs: the first one of an
/// account would hide all folders without one.
pub(crate) async fn create(api: &Api, parent: Option<&str>, name: &str) -> Result<RemoteFolder> {
    const SET: &str = "Mailbox/set";
    let is_it = |f: &RemoteFolder| f.name == name && f.parent.as_deref() == parent;
    let list = || listed(api, Lane::Now);
    let made = new_folder::create_once(parent, list, is_it, |listed| async move {
        let session = api.session_in(Lane::Now).await?;
        let folder = json!({
            "name": name,
            "parentId": parent,
            "isSubscribed": subscriptions_count(api, &listed),
        });
        let call = Call {
            name: SET,
            args: json!({ "accountId": session.account, "create": { "new": folder } }),
        };
        let answer = api.set(call, Lane::Now).await?;
        let answer = answer.ok_or_else(error::call_too_large)?;
        if let Some(refusal) = answer["notCreated"].get("new") {
            return Err(new_folder::refused_name(error::from_set(SET, refusal)));
        }
        let made = &answer["created"]["new"];
        let id = made["id"].as_str().filter(|id| is_id(id));
        // The server gives only the values that it chose by itself.
        let order = made["sortOrder"].as_u64().unwrap_or(0);
        Ok(RemoteFolder {
            parent: parent.map(str::to_owned),
            order: order.try_into().ok(),
            rights: rights(&made["myRights"]),
            ..RemoteFolder::new(id.ok_or_else(error::unreadable)?, name, None)
        })
    });
    Ok(RemoteFolder {
        hidden: false,
        ..made.await?
    })
}

/// The mailboxes inside keep their parent, so one change is all.
pub(crate) async fn rename(api: &Api, id: &str, name: &str) -> Result<RemoteFolder> {
    let list = || folders(api, Lane::Now);
    new_folder::rename_once(id, name, list, || async move {
        let answer = update(api, &[id], &json!({ "name": name }))
            .await?
            .remove(0);
        answer.map_err(new_folder::refused_name)
    })
    .await
}

/// The mailboxes inside keep their parent, so one change is all.
pub(crate) async fn put_into(api: &Api, id: &str, parent: Option<&str>) -> Result<RemoteFolder> {
    let list = || folders(api, Lane::Now);
    new_folder::move_once(id, parent, list, || async move {
        let answer = update(api, &[id], &json!({ "parentId": parent }))
            .await?
            .remove(0);
        answer.map_err(new_folder::refused_place)?;
        Ok(id.to_owned())
    })
    .await
}

/// The new name goes in the same change, so the server never has the one without the other.
pub(crate) async fn trash(api: &Api, id: &str) -> Result<RemoteFolder> {
    let list = || folders(api, Lane::Now);
    new_folder::trash_once(id, list, |_, trash, name| async move {
        let mut change = json!({ "parentId": trash });
        if let Some(name) = name {
            change["name"] = name.into();
        }
        let answer = update(api, &[id], &change).await?.remove(0);
        answer.map_err(new_folder::refused_place)?;
        Ok(id.to_owned())
    })
    .await
}

/// Deletes a mailbox without mail and without one inside. The server looks at both in the same
/// step (`mailboxHasEmail`, `mailboxHasChild`), so an email that comes in meanwhile is safe.
pub(crate) async fn delete(api: &Api, id: &str) -> Result<()> {
    const SET: &str = "Mailbox/set";
    let list = || folders(api, Lane::Now);
    new_folder::delete_once(id, list, || async move {
        let session = api.session_in(Lane::Now).await?;
        let call = Call {
            name: SET,
            args: json!({
                "accountId": session.account,
                "destroy": [id],
                "onDestroyRemoveEmails": false,
            }),
        };
        let answer = api.set(call, Lane::Now).await?;
        let answer = answer.ok_or_else(error::call_too_large)?;
        let destroyed = answer["destroyed"].as_array();
        if destroyed.is_some_and(|ids| ids.iter().any(|one| one == id)) {
            return Ok(());
        }
        Err(match answer["notDestroyed"].get(id) {
            Some(refusal) => match refusal["type"].as_str() {
                Some("notFound") => gone(),
                Some("mailboxHasEmail" | "mailboxHasChild") => new_folder::not_empty(),
                _ => error::from_set(SET, refusal),
            },
            None => error::unreadable(),
        })
    })
    .await
}

/// Hides one folder, or shows it. Each other one stays as it is for the user.
pub(crate) async fn set_hidden(api: &Api, id: &str, hidden: bool) -> Result<()> {
    let listed = listed(api, Lane::Now).await?;
    let Some(target) = listed.iter().find(|f| f.remote_id == id) else {
        return Err(gone());
    };
    if target.role.is_some() {
        return Err(Error::Rejected("this folder always shows".into()));
    }
    let known = api.subscribes_new_mailboxes();
    let others = || {
        let others = listed.iter().filter(|f| f.role.is_none());
        others.filter(|f| f.remote_id != id)
    };
    if hidden && !known && !others().any(|f| !f.hidden) {
        // Without one other folder that shows, no value says that this one is hidden.
        let all: Vec<&str> = others().map(|f| &*f.remote_id).collect();
        if all.is_empty() || subscriptions_count(api, &listed) {
            return Err(Error::Rejected(
                "this server does not hide the only folder that shows".into(),
            ));
        }
        return subscribe_all(api, &all).await;
    }
    if target.hidden == hidden || !subscriptions_count(api, &listed) {
        return Ok(());
    }
    subscribe(api, &[id], !hidden).await?.remove(0)
}

/// Subscribes to all of these, or to none: with only a part of them, the others go away.
async fn subscribe_all(api: &Api, ids: &[&str]) -> Result<()> {
    let answers = subscribe(api, ids, true).await?;
    let done = ids.iter().zip(&answers).filter(|(_, a)| a.is_ok());
    let done: Vec<&str> = done.map(|(id, _)| *id).collect();
    // A folder that is gone needs nothing.
    let refused = |a: &Result<()>| a.is_err() && !matches!(a, Err(Error::NotFound(_)));
    let Some(refusal) = answers.into_iter().find(refused) else {
        return Ok(());
    };
    subscribe(api, &done, false).await?;
    refusal
}

async fn subscribe(api: &Api, ids: &[&str], on: bool) -> Result<Vec<Result<()>>> {
    update(api, ids, &json!({ "isSubscribed": on })).await
}

/// Makes the same change to each folder. The answer of the server for each.
async fn update(api: &Api, ids: &[&str], change: &Value) -> Result<Vec<Result<()>>> {
    const SET: &str = "Mailbox/set";
    let session = api.session_in(Lane::Now).await?;
    let mut answers = Vec::with_capacity(ids.len());
    for part in ids.chunks(session.limits.set_objects) {
        let patch = |id: &&str| ((*id).to_owned(), change.clone());
        let update: Map<_, _> = part.iter().map(patch).collect();
        let call = Call {
            name: SET,
            args: json!({ "accountId": session.account, "update": update }),
        };
        let answer = api.set(call, Lane::Now).await?;
        let answer = answer.ok_or_else(error::call_too_large)?;
        answers.extend(part.iter().map(|id| {
            // The value in `updated` can be null.
            if answer["updated"].get(id).is_some() {
                return Ok(());
            }
            match answer["notUpdated"].get(id) {
                Some(refusal) if refusal["type"] == "notFound" => Err(gone()),
                Some(refusal) => Err(error::from_set(SET, refusal)),
                None => Err(error::unreadable()),
            }
        }));
    }
    Ok(answers)
}

fn gone() -> Error {
    Error::NotFound("the server does not have this folder".into())
}

/// The folders with `isSubscribed` as the server gives it: `hidden` is only its opposite here.
async fn listed(api: &Api, lane: Lane) -> Result<Vec<RemoteFolder>> {
    let session = api.session_in(lane).await?;
    let account = session.account.clone();
    let page = session.limits.objects;

    let mut ids: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let mut state: Option<String> = None;
    loop {
        let call = Call {
            name: "Mailbox/query",
            args: json!({ "accountId": account, "position": ids.len(), "limit": page }),
        };
        let answer = api.call_in(&[call], lane).await?.remove(0);
        let query: Query = serde_json::from_value(answer).map_err(|_| error::unreadable())?;
        if state.get_or_insert_with(|| query.query_state.clone()) != &query.query_state {
            return Err(changed());
        }
        let got = query.ids.len();
        for id in query.ids {
            if !is_id(&id) {
                return Err(error::unreadable());
            }
            if seen.insert(id.clone()) {
                ids.push(id);
            }
        }
        if ids.len() > MAX_FOLDERS {
            return Err(Error::Rejected(
                "this account has more folders than this app lists".into(),
            ));
        }
        if got < page {
            break;
        }
    }

    let calls: Vec<Call> = ids
        .chunks(page)
        .map(|chunk| Call {
            name: "Mailbox/get",
            args: json!({
                "accountId": account,
                "ids": chunk,
                "properties": [
                    "id", "name", "role", "parentId", "sortOrder", "isSubscribed", "myRights",
                ],
            }),
        })
        .collect();
    let mut roles = HashSet::new();
    let mut top = HashSet::new();
    let mut folders = Vec::with_capacity(ids.len());
    for answer in api.call_in(&calls, lane).await? {
        let got: Got = serde_json::from_value(answer).map_err(|_| error::unreadable())?;
        for mailbox in got.list {
            if !seen.contains(&mailbox.id) {
                return Err(error::unreadable());
            }
            // Two folders with one role: the first keeps it.
            let role = mailbox
                .role
                .as_deref()
                .and_then(role)
                .filter(|role| roles.insert(*role));
            let parent = mailbox.parent_id.as_str();
            if parent.is_none() {
                top.insert(mailbox.id.clone());
            }
            folders.push(RemoteFolder {
                parent: parent.filter(|id| seen.contains(*id)).map(str::to_owned),
                hidden: mailbox.is_subscribed == false,
                order: mailbox.sort_order.as_u64().and_then(|n| n.try_into().ok()),
                rights: rights(&mailbox.my_rights),
                ..RemoteFolder::new(mailbox.id, mailbox.name.unwrap_or_default(), role)
            });
        }
    }
    // A server that gives a mailbox no role (a self-hosted one, a folder made by hand): names
    // give the roles that no mailbox has; a localized one only at the top level.
    folder_names::assign_roles(&mut folders, |f| top.contains(&f.remote_id));
    Ok(folders)
}

/// `myRights`: only a `false` takes a right away.
fn rights(mine: &Value) -> FolderRights {
    let may = |right: &str| mine[right] != false;
    FolderRights {
        add_mail: may("mayAddItems"),
        remove_mail: may("mayRemoveItems"),
        add_folder: may("mayCreateChild"),
        rename: may("mayRename"),
        delete: may("mayDelete"),
    }
}

/// A JMAP mailbox role (the IANA "IMAP Mailbox Name Attributes" registry, lowercase).
fn role(role: &str) -> Option<FolderRole> {
    Some(match role.to_ascii_lowercase().as_str() {
        "inbox" => FolderRole::Inbox,
        "sent" => FolderRole::Sent,
        "drafts" => FolderRole::Drafts,
        "archive" => FolderRole::Archive,
        "trash" => FolderRole::Trash,
        "junk" => FolderRole::Spam,
        "all" => FolderRole::All,
        "flagged" => FolderRole::Starred,
        "important" => FolderRole::Important,
        _ => return None,
    })
}

fn changed() -> Error {
    Error::Server {
        message: "the folder list changed while this app read it".into(),
        retry_after: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_map_from_the_registry_names() {
        for (name, want) in [
            ("inbox", FolderRole::Inbox),
            ("Sent", FolderRole::Sent),
            ("drafts", FolderRole::Drafts),
            ("archive", FolderRole::Archive),
            ("trash", FolderRole::Trash),
            ("junk", FolderRole::Spam),
            ("all", FolderRole::All),
            ("flagged", FolderRole::Starred),
            ("important", FolderRole::Important),
        ] {
            assert_eq!(role(name), Some(want), "{name}");
        }
        for name in ["", "spam", "subscribed", "inbox "] {
            assert_eq!(role(name), None, "{name}");
        }
    }
}
