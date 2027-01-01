//! The part of [`create_folder`](crate::contract::source::MailSource::create_folder),
//! [`rename_folder`](crate::contract::source::MailSource::rename_folder),
//! [`move_folder`](crate::contract::source::MailSource::move_folder),
//! [`trash_folder`](crate::contract::source::MailSource::trash_folder) and
//! [`delete_folder`](crate::contract::source::MailSource::delete_folder) that is the same for each
//! provider: never a second Folder with the name, also when the answer of the server is lost.

use crate::contract::model::FolderRole;
use crate::contract::source::RemoteFolder;
use crate::contract::{Error, Result};

/// The refusal of a name that a Folder has already.
pub const EXISTS: &str = "A folder with this name exists already.";

/// What a rename or a move changes of a Folder. For a provider whose ids are paths both are the
/// same request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change<'a> {
    Name(&'a str),
    /// The Folder around it. `None`: the top level.
    Parent(Option<&'a str>),
    /// Both in one request: into Trash under a free name, and back.
    Into {
        parent: Option<&'a str>,
        name: &'a str,
    },
}

/// Looks for the Folder, makes it, and looks again when the answer does not say that it is there.
/// `list` reads the Folders from the server, `is_it` knows the new one among them, and `make` gets
/// the list from before.
pub async fn create_once<L, Listed, M, Made>(
    parent: Option<&str>,
    list: L,
    is_it: impl Fn(&RemoteFolder) -> bool,
    make: M,
) -> Result<RemoteFolder>
where
    L: Fn() -> Listed,
    Listed: Future<Output = Result<Vec<RemoteFolder>>>,
    M: FnOnce(Vec<RemoteFolder>) -> Made,
    Made: Future<Output = Result<RemoteFolder>>,
{
    let folders = list().await?;
    if folders.iter().any(&is_it) {
        return Err(Error::Rejected(EXISTS.into()));
    }
    if let Some(parent) = parent {
        let Some(parent) = folders.iter().find(|f| f.remote_id == parent) else {
            return Err(Error::NotFound(
                "The server does not have the folder around it.".into(),
            ));
        };
        if !parent.rights.add_folder {
            return Err(Error::Rejected(
                "This folder cannot have folders inside.".into(),
            ));
        }
    }
    let refusal = match make(folders).await {
        Err(e) if !matches!(e, Error::Auth(_)) => e,
        answer => return answer,
    };
    // The server can have made it and then lost the connection. A client that sent the request
    // again by itself gets a refusal because of its own first one.
    let found = match list().await {
        Ok(folders) => folders.into_iter().find(is_it),
        Err(_) => None,
    };
    found.ok_or(refusal)
}

/// The Folder `id` of `folders`, when it can have the name `name` in its place.
pub fn renamable<'a>(
    folders: &'a [RemoteFolder],
    id: &str,
    name: &str,
) -> Result<&'a RemoteFolder> {
    let Some(target) = folders.iter().find(|f| f.remote_id == id) else {
        return Err(Error::NotFound(
            "The server does not have this folder.".into(),
        ));
    };
    if target.role.is_some() || !target.rights.rename {
        return Err(Error::Rejected("This folder keeps its name.".into()));
    }
    let near = |f: &&RemoteFolder| f.parent == target.parent && f.remote_id != id;
    if folders.iter().filter(near).any(|f| same(&f.name, name)) {
        return Err(Error::Rejected(EXISTS.into()));
    }
    Ok(target)
}

/// People do not see two names that differ only in the case as two.
pub fn same(one: &str, two: &str) -> bool {
    one.to_lowercase() == two.to_lowercase()
}

/// [`rename_folder`](crate::contract::source::MailSource::rename_folder) for a provider that does
/// it in one request: checks the list, sends, and looks again when the answer is an error.
pub async fn rename_once<L, Listed, Sent>(
    id: &str,
    name: &str,
    list: L,
    send: impl FnOnce() -> Sent,
) -> Result<RemoteFolder>
where
    L: Fn() -> Listed,
    Listed: Future<Output = Result<Vec<RemoteFolder>>>,
    Sent: Future<Output = Result<()>>,
{
    let folders = list().await?;
    let target = renamable(&folders, id, name)?;
    let renamed = RemoteFolder {
        name: name.to_owned(),
        ..target.clone()
    };
    if target.name == name {
        return Ok(renamed);
    }
    let refusal = match send().await {
        Ok(()) => return Ok(renamed),
        Err(e @ Error::Auth(_)) => return Err(e),
        Err(e) => e,
    };
    // The server can have done it and then lost the connection.
    let done = |f: &RemoteFolder| f.remote_id == id && f.name == name;
    match list().await {
        Ok(folders) if folders.iter().any(done) => Ok(renamed),
        _ => Err(refusal),
    }
}

/// The Folder `id` of `folders`, when it can go into `parent`.
pub fn movable<'a>(
    folders: &'a [RemoteFolder],
    id: &str,
    parent: Option<&str>,
) -> Result<&'a RemoteFolder> {
    movable_as(folders, id, parent, None)
}

/// [`movable`], for a Folder that gets the name `name` there.
pub fn movable_as<'a>(
    folders: &'a [RemoteFolder],
    id: &str,
    parent: Option<&str>,
    name: Option<&str>,
) -> Result<&'a RemoteFolder> {
    let Some(target) = folders.iter().find(|f| f.remote_id == id) else {
        return Err(Error::NotFound(
            "The server does not have this folder.".into(),
        ));
    };
    let name = name.unwrap_or(&target.name);
    if target.parent.as_deref() == parent && target.name == name {
        return Ok(target);
    }
    if target.role.is_some() || !target.rights.rename {
        return Err(Error::Rejected("This folder keeps its place.".into()));
    }
    if let Some(parent) = parent {
        let Some(place) = folders.iter().find(|f| f.remote_id == parent) else {
            return Err(Error::Rejected(
                "The server does not have the new place.".into(),
            ));
        };
        if !place.rights.add_folder {
            return Err(Error::Rejected(
                "This folder cannot have folders inside.".into(),
            ));
        }
        if is_inside(folders, parent, id) {
            return Err(Error::Rejected(
                "A folder cannot go into a folder inside it.".into(),
            ));
        }
    }
    let near = |f: &&RemoteFolder| f.parent.as_deref() == parent && f.remote_id != id;
    if folders.iter().filter(near).any(|f| same(&f.name, name)) {
        return Err(Error::Rejected(EXISTS.into()));
    }
    Ok(target)
}

/// `folder` is `around` or is somewhere inside it.
pub fn is_inside(folders: &[RemoteFolder], folder: &str, around: &str) -> bool {
    let mut at = Some(folder);
    // A list from a server can have a ring.
    for _ in 0..=folders.len() {
        let Some(id) = at else { return false };
        if id == around {
            return true;
        }
        let row = folders.iter().find(|f| f.remote_id == id);
        at = row.and_then(|f| f.parent.as_deref());
    }
    false
}

/// [`move_folder`](crate::contract::source::MailSource::move_folder) for a provider that does it
/// in one request: checks the list, sends, and looks again when the answer is an error. `send`
/// gives the id that the Folder has now.
pub async fn move_once<L, Listed, Sent>(
    id: &str,
    parent: Option<&str>,
    list: L,
    send: impl FnOnce() -> Sent,
) -> Result<RemoteFolder>
where
    L: Fn() -> Listed,
    Listed: Future<Output = Result<Vec<RemoteFolder>>>,
    Sent: Future<Output = Result<String>>,
{
    let before = list().await?;
    let target = movable(&before, id, parent)?;
    if target.parent.as_deref() == parent {
        return Ok(target.clone());
    }
    let moved = |id: String| RemoteFolder {
        remote_id: id,
        parent: parent.map(str::to_owned),
        ..target.clone()
    };
    let refusal = match send().await {
        Ok(id) => return Ok(moved(id)),
        Err(e @ Error::Auth(_)) => return Err(e),
        Err(e) => e,
    };
    // The server can have done it and then lost the connection.
    let Ok(now) = list().await else {
        return Err(refusal);
    };
    if let Some(id) = arrived(&before, &now, id, parent, &target.name) {
        return Ok(moved(id));
    }
    Err(match refusal {
        // Not every server says which one of the two is gone.
        Error::NotFound(message) => match movable(&now, id, parent) {
            Err(reason) => reason,
            Ok(_) => Error::Rejected(message),
        },
        other => other,
    })
}

/// The id in `now` of the Folder that was `id` in `before`, when it is in `parent` as `name`.
fn arrived(
    before: &[RemoteFolder],
    now: &[RemoteFolder],
    id: &str,
    parent: Option<&str>,
    name: &str,
) -> Option<String> {
    let there = |f: &&RemoteFolder| f.parent.as_deref() == parent;
    if let Some(f) = now.iter().find(|f| f.remote_id == id) {
        return there(&f).then(|| id.to_owned());
    }
    // With a new id it is a Folder that the list before did not have.
    let is_new = |f: &&RemoteFolder| before.iter().all(|b| b.remote_id != f.remote_id);
    let mut news = now.iter().filter(there).filter(is_new);
    news.find(|f| f.name == name).map(|f| f.remote_id.clone())
}

/// The Folder `id` of `folders`, when it can be deleted.
pub fn deletable<'a>(folders: &'a [RemoteFolder], id: &str) -> Result<&'a RemoteFolder> {
    let Some(target) = folders.iter().find(|f| f.remote_id == id) else {
        return Err(Error::NotFound(
            "The server does not have this folder.".into(),
        ));
    };
    if target.role.is_some() || !target.rights.delete {
        return Err(Error::Rejected("This folder cannot be deleted.".into()));
    }
    // Trash itself, or the Folder that Hyperbox sends or archives to.
    let special = |f: &&RemoteFolder| f.role.is_some();
    let mut special = folders.iter().filter(special);
    if special.any(|f| is_inside(folders, &f.remote_id, id)) {
        return Err(Error::Rejected(
            "A folder that the account needs is inside it.".into(),
        ));
    }
    Ok(target)
}

/// `name` or "`name` 2", "`name` 3": the first one that no Folder of `taken` has.
/// Whether a Folder that was called `name` can be called `found` in Trash.
pub fn is_name_in_trash(found: &str, name: &str) -> bool {
    let number = || found.strip_prefix(name)?.strip_prefix(' ')?.parse().ok();
    same(found, name) || number().is_some_and(|n: u32| n > 1)
}

fn free_name<'a>(name: &str, taken: impl Iterator<Item = &'a RemoteFolder> + Clone) -> String {
    let free = |wanted: &String| !taken.clone().any(|f| same(&f.name, wanted));
    std::iter::once(name.to_owned())
        .chain((2..).map(|n| format!("{name} {n}")))
        .find(free)
        .expect("a list of folders ends")
}

/// [`trash_folder`](crate::contract::source::MailSource::trash_folder) for a provider where Trash
/// is a Folder: checks the list, sends, and looks again when the answer is an error. `send` gets
/// the Folder as it is, the id of Trash and the new name that it needs there. It gives the id that
/// the Folder has now.
pub async fn trash_once<L, Listed, Sent>(
    id: &str,
    list: L,
    send: impl FnOnce(RemoteFolder, String, Option<String>) -> Sent,
) -> Result<RemoteFolder>
where
    L: Fn() -> Listed,
    Listed: Future<Output = Result<Vec<RemoteFolder>>>,
    Sent: Future<Output = Result<String>>,
{
    let before = list().await?;
    let trash = before.iter().find(|f| f.role == Some(FolderRole::Trash));
    let trash = trash.map(|f| f.remote_id.clone());
    if let Some(trash) = &trash
        && trash != id
        && is_inside(&before, id, trash)
        && let Some(there) = before.iter().find(|f| f.remote_id == id)
    {
        return Ok(there.clone());
    }
    let target = deletable(&before, id)?;
    let trash = trash.ok_or_else(|| Error::Rejected("This account has no Trash.".into()))?;
    // A server that renames in a request of its own needs a name that is free in both places.
    let near = |f: &&RemoteFolder| {
        let parent = f.parent.as_deref();
        parent == Some(&*trash) || (parent == target.parent.as_deref() && f.remote_id != id)
    };
    let in_trash = |f: &&RemoteFolder| f.parent.as_deref() == Some(&*trash);
    let mut name = free_name(&target.name, before.iter().filter(in_trash));
    if name != target.name {
        name = free_name(&target.name, before.iter().filter(near).chain([target]));
    }
    let moved = |id: String| RemoteFolder {
        remote_id: id,
        name: name.clone(),
        parent: Some(trash.clone()),
        ..target.clone()
    };
    let new_name = (name != target.name).then(|| name.clone());
    let refusal = match send(target.clone(), trash.clone(), new_name).await {
        Ok(id) => return Ok(moved(id)),
        Err(e @ Error::Auth(_)) => return Err(e),
        Err(e) => e,
    };
    // The server can have done it and then lost the connection.
    let Ok(now) = list().await else {
        return Err(refusal);
    };
    if let Some(id) = arrived(&before, &now, id, Some(&trash), &name) {
        return Ok(moved(id));
    }
    Err(match refusal {
        // Not every server says which one of the two is gone.
        Error::NotFound(message) if now.iter().any(|f| f.remote_id == id) => {
            Error::Rejected(message)
        }
        other => other,
    })
}

/// [`delete_folder`](crate::contract::source::MailSource::delete_folder): checks the list, sends,
/// and looks again when the answer is an error. `send` looks for mail in the Folder right before
/// its request, and refuses with [`not_empty`].
pub async fn delete_once<L, Listed, Sent>(
    id: &str,
    list: L,
    send: impl FnOnce() -> Sent,
) -> Result<()>
where
    L: Fn() -> Listed,
    Listed: Future<Output = Result<Vec<RemoteFolder>>>,
    Sent: Future<Output = Result<()>>,
{
    let before = list().await?;
    if before.iter().all(|f| f.remote_id != id) {
        return Ok(());
    }
    deletable(&before, id)?;
    if before.iter().any(|f| f.parent.as_deref() == Some(id)) {
        return Err(not_empty());
    }
    let refusal = match send().await {
        Ok(()) => return Ok(()),
        Err(e @ Error::Auth(_)) => return Err(e),
        Err(e) => e,
    };
    // The server can have done it and then lost the connection.
    match (list().await, refusal) {
        (Ok(now), _) if now.iter().all(|f| f.remote_id != id) => Ok(()),
        (Ok(_), Error::NotFound(message)) => Err(Error::Rejected(message)),
        (Err(unread), Error::NotFound(_)) => Err(unread),
        (_, refusal) => Err(refusal),
    }
}

/// The refusal of a Folder with mail or a Folder in it.
pub fn not_empty() -> Error {
    Error::Rejected("This folder is not empty.".into())
}

/// A name with the character that the server puts between the levels of a path.
pub fn separator(sign: &str) -> Error {
    Error::Rejected(format!("This server does not allow “{sign}” in a name."))
}

/// A provider whose refusals have only a status or a code: everything in the request but the name
/// is the same each time, so the name is the reason.
pub fn refused_name(refusal: Error) -> Error {
    match refusal {
        Error::Rejected(message) => {
            log::warn!("the name of a folder: {message}");
            Error::Rejected("The server does not allow this name.".into())
        }
        other => other,
    }
}

/// [`refused_name`] for a move: the new place is the only part of the request that changes.
pub fn refused_place(refusal: Error) -> Error {
    match refusal {
        Error::Rejected(message) => {
            log::warn!("the place of a folder: {message}");
            Error::Rejected("The server does not allow this place.".into())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::source::FolderRights;
    use std::cell::RefCell;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// Nothing here waits.
    fn now<T>(future: impl Future<Output = T>) -> T {
        match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("the future waits"),
        }
    }

    /// Makes "Acme" in `parent` on a server with `before`. `made` says if the server made it, and
    /// `answer` is what it said.
    fn create(
        before: Vec<RemoteFolder>,
        parent: Option<&str>,
        made: bool,
        answer: Result<()>,
    ) -> (Result<RemoteFolder>, usize) {
        let server = RefCell::new(before);
        let acme = || RemoteFolder {
            parent: parent.map(String::from),
            ..RemoteFolder::new("acme", "Acme", None)
        };
        let result = now(create_once(
            parent,
            async || Ok(server.borrow().clone()),
            |f| f.name == "Acme" && f.parent.as_deref() == parent,
            async |_| {
                if made {
                    server.borrow_mut().push(acme());
                }
                answer.map(|()| acme())
            },
        ));
        let folders = server.into_inner();
        let count = folders.iter().filter(|f| f.name == "Acme").count();
        (result, count)
    }

    #[test]
    fn a_folder_that_is_there_is_never_made_again() {
        let there = vec![RemoteFolder::new("1", "Acme", None)];
        let (result, count) = create(there.clone(), None, true, Ok(()));
        assert!(matches!(result, Err(Error::Rejected(_))));
        assert_eq!(count, 1);
        // The same name in another place is another folder.
        let inside = [there, vec![RemoteFolder::new("2", "Clients", None)]].concat();
        let (result, count) = create(inside, Some("2"), true, Ok(()));
        assert_eq!(result.unwrap().parent.as_deref(), Some("2"));
        assert_eq!(count, 2);
    }

    #[test]
    fn a_lost_answer_gives_the_folder_that_the_server_made() {
        let lost = || Err(Error::Offline("cut off".into()));
        let (result, count) = create(Vec::new(), None, true, lost());
        assert_eq!(result.unwrap().remote_id, "acme");
        assert_eq!(count, 1);
        let (result, count) = create(Vec::new(), None, false, lost());
        assert!(matches!(result, Err(Error::Offline(_))));
        assert_eq!(count, 0);
    }

    #[test]
    fn the_folder_around_it_must_be_there_and_allow_it() {
        let (result, count) = create(Vec::new(), Some("gone"), true, Ok(()));
        assert!(matches!(result, Err(Error::NotFound(_))));
        assert_eq!(count, 0);
        let closed = RemoteFolder {
            rights: FolderRights {
                add_folder: false,
                ..FolderRights::all()
            },
            ..RemoteFolder::new("1", "Team", None)
        };
        let (result, count) = create(vec![closed], Some("1"), true, Ok(()));
        assert!(matches!(result, Err(Error::Rejected(_))));
        assert_eq!(count, 0);
    }

    /// Renames "Acme" (the id `1`) on a server that has also "Beta" and an Inbox. `done` says if
    /// the server did it, and `answer` is what it said. Also how many requests it got.
    fn rename(name: &str, done: bool, answer: Result<()>) -> (Result<RemoteFolder>, usize) {
        let inbox = RemoteFolder::new(
            "3",
            "Inbox",
            Some(crate::contract::model::FolderRole::Inbox),
        );
        let server = RefCell::new(vec![
            RemoteFolder::new("1", "Acme", None),
            RemoteFolder::new("2", "Beta", None),
            inbox,
        ]);
        let asked = RefCell::new(0);
        let result = now(rename_once(
            "1",
            name,
            async || Ok(server.borrow().clone()),
            async || {
                *asked.borrow_mut() += 1;
                if done {
                    server.borrow_mut()[0].name = name.to_owned();
                }
                answer
            },
        ));
        (result, asked.into_inner())
    }

    #[test]
    fn a_rename_checks_the_list_before_the_request() {
        for name in ["Beta", "BETA", "inbox"] {
            let (result, asked) = rename(name, true, Ok(()));
            assert!(matches!(&result, Err(Error::Rejected(e)) if e == EXISTS));
            assert_eq!(asked, 0, "{name}");
        }
        // The same name needs nothing, and only other capitals are a new name.
        assert_eq!(rename("Acme", true, Ok(())).1, 0);
        let (result, asked) = rename("ACME", true, Ok(()));
        assert_eq!((result.unwrap().name.as_str(), asked), ("ACME", 1));
    }

    #[test]
    fn a_lost_answer_to_a_rename_looks_at_the_folder() {
        let lost = || Err(Error::Offline("cut off".into()));
        let (result, asked) = rename("Gamma", true, lost());
        assert_eq!((result.unwrap().name.as_str(), asked), ("Gamma", 1));
        let (result, asked) = rename("Gamma", false, lost());
        assert!(matches!(result, Err(Error::Offline(_))));
        assert_eq!(asked, 1);
    }

    #[test]
    fn a_folder_that_keeps_its_name_or_is_gone_is_refused() {
        let inbox = RemoteFolder::new(
            "3",
            "Inbox",
            Some(crate::contract::model::FolderRole::Inbox),
        );
        let mut closed = RemoteFolder::new("4", "Closed", None);
        closed.rights.rename = false;
        let folders = [inbox, closed];
        for id in ["3", "4"] {
            assert!(matches!(
                renamable(&folders, id, "New"),
                Err(Error::Rejected(_))
            ));
        }
        assert!(matches!(
            renamable(&folders, "5", "New"),
            Err(Error::NotFound(_))
        ));
    }

    /// "Acme" (`1`) with "2026" (`2`) inside, "Team" (`3`) and a second "acme" (`4`) in "Team".
    fn tree() -> Vec<RemoteFolder> {
        let at = |id, name, parent: Option<&str>| RemoteFolder {
            parent: parent.map(str::to_owned),
            ..RemoteFolder::new(id, name, None)
        };
        vec![
            at("1", "Acme", None),
            at("2", "2026", Some("1")),
            at("3", "Team", None),
            at("4", "acme", Some("3")),
            at("5", "Home", None),
        ]
    }

    /// Moves a Folder of [`tree`]. `done` is the id that it has after the server did it.
    fn put(
        id: &str,
        parent: Option<&str>,
        done: Option<&str>,
        answer: Result<()>,
    ) -> (Result<RemoteFolder>, usize) {
        let server = RefCell::new(tree());
        let asked = RefCell::new(0);
        let result = now(move_once(
            id,
            parent,
            async || Ok(server.borrow().clone()),
            async || {
                *asked.borrow_mut() += 1;
                if let Some(new) = done {
                    let mut server = server.borrow_mut();
                    let row = server.iter_mut().find(|f| f.remote_id == id).unwrap();
                    row.parent = parent.map(str::to_owned);
                    row.remote_id = new.to_owned();
                }
                answer.map(|()| done.unwrap_or(id).to_owned())
            },
        ));
        (result, asked.into_inner())
    }

    #[test]
    fn a_move_checks_the_list_before_the_request() {
        for (id, parent) in [("1", "1"), ("1", "2"), ("1", "3"), ("1", "gone")] {
            let (result, asked) = put(id, Some(parent), Some(id), Ok(()));
            assert!(matches!(result, Err(Error::Rejected(_))), "{id} {parent}");
            assert_eq!(asked, 0);
        }
        let (result, asked) = put("gone", None, None, Ok(()));
        assert!(matches!(result, Err(Error::NotFound(_))));
        assert_eq!(asked, 0);
        // It is there already.
        let (result, asked) = put("2", Some("1"), Some("2"), Ok(()));
        assert_eq!((result.unwrap().parent.as_deref(), asked), (Some("1"), 0));
        let (result, asked) = put("2", None, Some("2"), Ok(()));
        assert_eq!((result.unwrap().parent, asked), (None, 1));
    }

    #[test]
    fn a_folder_without_the_right_keeps_its_place() {
        let mut folders = tree();
        folders[0].rights.rename = false;
        folders[4].rights.add_folder = false;
        for (id, parent) in [("1", Some("5")), ("3", Some("5"))] {
            let refused = movable(&folders, id, parent);
            assert!(matches!(refused, Err(Error::Rejected(_))), "{id}");
        }
    }

    #[test]
    fn a_lost_answer_to_a_move_looks_at_the_folder() {
        let lost = || Err(Error::Offline("cut off".into()));
        for new in ["1", "9"] {
            let (result, asked) = put("1", Some("5"), Some(new), lost());
            let moved = result.unwrap();
            assert_eq!(
                (&*moved.remote_id, moved.parent.as_deref()),
                (new, Some("5"))
            );
            assert_eq!(asked, 1);
        }
        let (result, _) = put("1", Some("5"), None, lost());
        assert!(matches!(result, Err(Error::Offline(_))));
        // Both are there, so this is no folder that is gone.
        let (result, _) = put("1", Some("5"), None, Err(Error::NotFound("404".into())));
        assert!(matches!(result, Err(Error::Rejected(_))));
    }

    /// Puts "Acme" (`1`) of [`tree`] in the Trash of a server that has also `more`. `done` is the
    /// id that it has after the server did it. Also the name that the request asked for.
    fn trash(
        id: &str,
        more: Vec<RemoteFolder>,
        done: Option<&str>,
        answer: Result<()>,
    ) -> (Result<RemoteFolder>, Option<Option<String>>) {
        let bin = RemoteFolder::new("t", "Trash", Some(FolderRole::Trash));
        let server = RefCell::new([tree(), vec![bin], more].concat());
        let asked = RefCell::new(None);
        let result = now(trash_once(
            id,
            async || Ok(server.borrow().clone()),
            async |_, trash, name| {
                *asked.borrow_mut() = Some(name.clone());
                if let Some(new) = done {
                    let mut server = server.borrow_mut();
                    let row = server.iter_mut().find(|f| f.remote_id == id).unwrap();
                    row.parent = Some(trash);
                    row.remote_id = new.to_owned();
                    row.name = name.unwrap_or_else(|| row.name.clone());
                }
                answer.map(|()| done.unwrap_or(id).to_owned())
            },
        ));
        (result, asked.into_inner())
    }

    fn inside(id: &str, name: &str, parent: &str) -> RemoteFolder {
        RemoteFolder {
            parent: Some(parent.to_owned()),
            ..RemoteFolder::new(id, name, None)
        }
    }

    #[test]
    fn a_folder_gets_a_name_that_is_free_in_trash() {
        let (result, asked) = trash("1", vec![], Some("1"), Ok(()));
        let there = result.unwrap();
        assert_eq!((&*there.name, there.parent.as_deref()), ("Acme", Some("t")));
        assert_eq!(asked, Some(None));
        // "Acme 2" is free in Trash, and a folder beside the old place has it.
        let more = vec![
            inside("6", "acme", "t"),
            RemoteFolder::new("7", "Acme 2", None),
        ];
        let (result, asked) = trash("1", more, Some("1"), Ok(()));
        assert_eq!(result.unwrap().name, "Acme 3");
        assert_eq!(asked, Some(Some("Acme 3".into())));
    }

    #[test]
    fn a_name_in_trash_can_have_a_number() {
        for found in ["Work", "work", "Work 2", "Work 13"] {
            assert!(is_name_in_trash(found, "Work"), "{found}");
        }
        for found in ["Work 1", "Work2", "Work 2b", "Work ", "Works"] {
            assert!(!is_name_in_trash(found, "Work"), "{found}");
        }
    }

    #[test]
    fn a_folder_in_trash_needs_no_request() {
        let more = vec![inside("6", "Old", "t"), inside("7", "Older", "6")];
        for id in ["6", "7"] {
            let (result, asked) = trash(id, more.clone(), Some(id), Ok(()));
            assert_eq!(result.unwrap().remote_id, id);
            assert_eq!(asked, None);
        }
    }

    #[test]
    fn a_folder_that_the_account_needs_is_not_deleted() {
        let mut closed = RemoteFolder::new("8", "Closed", None);
        closed.rights.delete = false;
        let archive = RemoteFolder {
            role: Some(FolderRole::Archive),
            ..inside("9", "Archive", "5")
        };
        for id in ["8", "5", "9", "t"] {
            let more = vec![closed.clone(), archive.clone()];
            let (result, asked) = trash(id, more, Some(id), Ok(()));
            assert!(matches!(result, Err(Error::Rejected(_))), "{id}");
            assert_eq!(asked, None);
        }
        let (result, _) = trash("gone", vec![], None, Ok(()));
        assert!(matches!(result, Err(Error::NotFound(_))));
        // Nothing to go to.
        let folders = async || Ok(tree());
        let result = now(trash_once("1", folders, async |_, _, _| {
            panic!("a request")
        }));
        assert!(matches!(result, Err(Error::Rejected(_))));
    }

    #[test]
    fn a_lost_answer_to_a_delete_looks_at_the_folder() {
        let lost = || Err(Error::Offline("cut off".into()));
        for new in ["1", "9"] {
            let more = vec![inside("6", "Acme", "t")];
            let there = trash("1", more, Some(new), lost()).0.unwrap();
            assert_eq!((&*there.remote_id, &*there.name), (new, "Acme 2"));
        }
        let (result, _) = trash("1", vec![], None, lost());
        assert!(matches!(result, Err(Error::Offline(_))));
        let (result, _) = trash("1", vec![], None, Err(Error::NotFound("404".into())));
        assert!(matches!(result, Err(Error::Rejected(_))));
    }

    #[test]
    fn a_ring_in_a_list_ends() {
        let mut folders = tree();
        folders[0].parent = Some("2".into());
        assert!(!is_inside(&folders, "2", "3"));
    }

    /// Deletes the folder `id` of a server where "Old" (`6`) with "June" (`7`) and "Empty" (`8`)
    /// are in Trash. Also if the server got the request.
    fn delete(id: &str, done: bool, answer: Result<()>) -> (Result<()>, bool) {
        let server = RefCell::new(
            [
                tree(),
                vec![
                    RemoteFolder::new("t", "Trash", Some(FolderRole::Trash)),
                    inside("6", "Old", "t"),
                    inside("7", "June", "6"),
                    inside("8", "Empty", "t"),
                ],
            ]
            .concat(),
        );
        let asked = RefCell::new(false);
        let result = now(delete_once(
            id,
            async || Ok(server.borrow().clone()),
            async || {
                *asked.borrow_mut() = true;
                if done {
                    server.borrow_mut().retain(|f| f.remote_id != id);
                }
                answer
            },
        ));
        (result, asked.into_inner())
    }

    #[test]
    fn only_a_folder_with_none_inside_goes_for_good() {
        for id in ["5", "7", "8"] {
            assert_eq!(delete(id, true, Ok(())), (Ok(()), true));
        }
        for id in ["6", "1", "t"] {
            let (result, asked) = delete(id, true, Ok(()));
            assert!(matches!(result, Err(Error::Rejected(_))), "{id}");
            assert!(!asked, "{id}");
        }
        // Another device was first.
        assert_eq!(delete("gone", true, Ok(())), (Ok(()), false));
    }

    #[test]
    fn a_lost_answer_to_a_delete_for_good_looks_at_the_list() {
        let lost = || Err(Error::Offline("cut off".into()));
        let missing = || Err(Error::NotFound("404".into()));
        assert_eq!(delete("8", true, lost()).0, Ok(()));
        assert_eq!(delete("8", true, missing()).0, Ok(()));
        assert_eq!(delete("8", false, lost()).0, lost());
        let (result, _) = delete("8", false, missing());
        assert!(matches!(result, Err(Error::Rejected(_))));
    }
}
