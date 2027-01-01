//! A new name or a new place of a Folder: RENAME. The id of a Folder is its path, so the Folder,
//! the Folders inside it and their mail get new ids. [`ImapSource::moved_folders`] says which
//! Folders the server has on their new paths, and [`new_ids`] and [`new_cursor`] give the stored
//! mail its new ids without a download.
//!
//! Nothing here remembers a rename that was cut off. The server has the old path or the new one,
//! so a second call with the same change finds what is left.

use std::collections::HashMap;

use hyperbox_core::contract::source::{RemoteFolder, SyncCursor};
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::{self, Change};

use crate::ImapSource;
use crate::create::place;
use crate::cursor::{State, moved_id};
use crate::folders::{encode_utf7, is_no_mailbox, path_of};
use crate::session::{Session, same_mailbox};
use crate::subscriptions::Subscriptions;

/// The path of a Folder before and after, on the server.
#[derive(Debug, PartialEq, Eq)]
struct Paths {
    old: String,
    new: String,
    /// What comes before the last level in `new`.
    above: String,
    /// The name after it, as the person reads it.
    name: String,
    delimiter: Option<String>,
}

/// Where a mailbox is after a RENAME without a clear answer.
enum Asked {
    Done,
    Refused(Error),
    /// The server did not tell.
    Unsure(Error),
}

impl Paths {
    /// `name` at the place of `id`.
    fn renamed(id: &str, name: &str, delimiter: Option<String>, gmail: bool) -> Result<Self> {
        let old = path_of(id).to_owned();
        let Some(d) = delimiter.as_deref() else {
            let new = encode_utf7(name);
            return Ok(Self {
                old,
                new,
                above: String::new(),
                name: name.to_owned(),
                delimiter,
            });
        };
        let above = old.trim_end_matches(d).rfind(d).map(|at| at + d.len());
        let above = &old[..above.unwrap_or(0)];
        // Gmail shows a label without the one above it with its whole path ("Work/2026").
        let level = match name.strip_prefix(&*shown(above)) {
            Some(level) if gmail && !above.is_empty() => level,
            _ => name,
        };
        if level.contains(d) || level.is_empty() {
            return Err(new_folder::separator(d));
        }
        let (above, new) = (above.to_owned(), format!("{above}{}", encode_utf7(level)));
        Ok(Self {
            old,
            new,
            above,
            name: name.to_owned(),
            delimiter,
        })
    }

    /// The Folder `id` with its name, or with `name`, after `above`, which ends with the delimiter.
    /// A name that does not change stays as the server wrote it.
    fn moved_to(
        id: &str,
        name: Option<&str>,
        above: String,
        delimiter: Option<String>,
        gmail: bool,
        listed: &[RemoteFolder],
    ) -> Self {
        let old = path_of(id).to_owned();
        let level = match delimiter.as_deref() {
            None => old.as_str(),
            Some(d) => {
                let mut levels = old.trim_end_matches(d).rmatch_indices(d);
                // A label takes along what Gmail shows as its name: the levels without a label.
                let around = levels.find(|(at, _)| !gmail || row(listed, &old[..*at]).is_some());
                around.map_or(old.as_str(), |(at, d)| &old[at + d.len()..])
            }
        };
        let (level, name) = match (name, shown(level)) {
            (Some(name), now) if name != now => (encode_utf7(name), name.to_owned()),
            (_, now) => (level.to_owned(), now),
        };
        Self {
            new: format!("{above}{level}"),
            above,
            name,
            delimiter,
            old,
        }
    }

    /// The path after the rename of the Folder itself and of everything inside it.
    fn moved(&self, path: &str) -> Option<String> {
        self.replaced(path, &self.old, &self.new)
    }

    /// The path before the rename.
    fn before(&self, path: &str) -> Option<String> {
        self.replaced(path, &self.new, &self.old)
    }

    fn replaced(&self, path: &str, from: &str, to: &str) -> Option<String> {
        let rest = path.strip_prefix(from)?;
        let inside = || {
            self.delimiter
                .as_deref()
                .is_some_and(|d| rest.starts_with(d))
        };
        (rest.is_empty() || inside()).then(|| format!("{to}{rest}"))
    }
}

/// The name that a move gives, when it gives one.
fn new_name(change: Change<'_>) -> Option<&str> {
    match change {
        Change::Into { name, .. } => Some(name),
        Change::Name(_) | Change::Parent(_) => None,
    }
}

/// A path as the person reads it.
fn shown(path: &str) -> String {
    crate::folders::decode_utf7(path).unwrap_or_else(|| path.to_owned())
}

fn row<'a>(listed: &'a [RemoteFolder], path: &str) -> Option<&'a RemoteFolder> {
    listed.iter().find(|f| path_of(&f.remote_id) == path)
}

/// The mailboxes on the old paths, without the ones inside another of them: those go with it.
fn left(listed: &[RemoteFolder], at: &Paths) -> Vec<String> {
    let mut paths: Vec<&str> = listed
        .iter()
        .filter(|f| !is_no_mailbox(&f.remote_id))
        .map(|f| f.remote_id.as_str())
        .filter(|path| at.moved(path).is_some())
        .collect();
    paths.sort_by_key(|path| path.len());
    let mut top: Vec<&str> = Vec::new();
    for path in paths {
        let inside = |above: &&str| {
            let rest = path.strip_prefix(*above);
            let d = at.delimiter.as_deref().unwrap_or_default();
            rest.is_some_and(|rest| !d.is_empty() && rest.starts_with(d))
        };
        if !top.iter().any(inside) {
            top.push(path);
        }
    }
    top.into_iter().map(str::to_owned).collect()
}

impl ImapSource {
    /// The new name or the new place. An answer with the old name or the old parent says that the
    /// server has not done all of it: the next call looks at the list and goes on.
    pub(crate) async fn change_path(
        &self,
        folder: &str,
        change: Change<'_>,
    ) -> Result<RemoteFolder> {
        let listed = self.list_folders().await?;
        let at = self.paths(folder, change, &listed).await?;
        // The list can show the top level as the inside of a Folder (`around`).
        let done = |folder: RemoteFolder| match change {
            Change::Name(_) => folder,
            Change::Parent(asked) | Change::Into { parent: asked, .. } => RemoteFolder {
                parent: asked.map(str::to_owned),
                ..folder
            },
        };
        let Some(target) = row(&listed, &at.old) else {
            if row(&listed, &at.new).is_none() {
                return Err(Error::NotFound(
                    "The server does not have this folder.".into(),
                ));
            }
            // An earlier call did it, and its answer was lost.
            return self.complete(&at, listed).await.map(done);
        };
        // The first ones of a parent without mail can be on the new path already.
        let begun = |f: &RemoteFolder| {
            is_no_mailbox(&target.remote_id)
                && is_no_mailbox(&f.remote_id)
                && path_of(&f.remote_id) == at.new
        };
        let others: Vec<RemoteFolder> = listed.iter().filter(|f| !begun(f)).cloned().collect();
        let unfinished = || Ok(target.clone());
        match change {
            Change::Name(name) => {
                new_folder::renamable(&others, &target.remote_id, name)?;
            }
            Change::Parent(parent) | Change::Into { parent, .. } => {
                let parent = self.around(&listed, parent, &at);
                let name = new_name(change);
                new_folder::movable_as(&others, &target.remote_id, parent, name)?;
                if target.parent.as_deref() == parent && name.is_none_or(|name| name == target.name)
                {
                    return Ok(done(target.clone()));
                }
                if self
                    .folder_root
                    .is_some_and(|root| !at.old.starts_with(root))
                {
                    return Err(Error::Rejected("This folder keeps its place.".into()));
                }
            }
        }
        if at.old == at.new {
            return Ok(done(target.clone()));
        }
        self.drop_stale_subscriptions(&listed, &at).await?;
        let refused = |e| match change {
            Change::Name(_) => e,
            Change::Parent(_) | Change::Into { .. } => new_folder::refused_place(e),
        };
        match self.ask(&at.old, &at.new).await? {
            Asked::Done => {}
            Asked::Refused(Error::Rejected(reason))
                if is_no_mailbox(&target.remote_id) && self.is_own(target).await? =>
            {
                log::info!("IMAP: a parent without mail keeps its name: {reason}");
                if let Some(answer) = self.each_inside(&listed, &at).await {
                    return answer.map_err(refused).and_then(|()| unfinished());
                }
            }
            Asked::Refused(e) => return Err(refused(e)),
            // Perhaps the server did it: the next call looks first.
            Asked::Unsure(e) => {
                log::warn!("IMAP: no answer to a rename: {e}");
                return unfinished();
            }
        }
        let answer = match self.list_folders().await {
            Ok(listed) => self.complete(&at, listed).await.map(done),
            Err(e) => Err(e),
        };
        answer.or_else(|e| {
            log::warn!("IMAP: the end of a rename waits: {e}");
            unfinished()
        })
    }

    /// The ids of the `stored` Folders that the server has on their new path now, each with the
    /// new one. `folder` and `change` are the ones of the rename or of the move.
    pub async fn moved_folders(
        &self,
        stored: &[String],
        folder: &str,
        change: Change<'_>,
    ) -> Result<Vec<(String, String)>> {
        let listed = self.list_folders().await?;
        let at = self.paths(folder, change, &listed).await?;
        let moved = stored.iter().filter_map(|id| {
            let path = path_of(id);
            let new = at.moved(path).filter(|new| new != path)?;
            if row(&listed, path).is_some() {
                return None;
            }
            Some((id.clone(), row(&listed, &new)?.remote_id.clone()))
        });
        Ok(moved.collect())
    }

    /// The Folders got new ids, and the store has them: what this source knows of their mail from
    /// the last sync gets them too.
    pub async fn rename_known(&self, folders: &[(String, String)]) {
        self.copy_marks.lock().await.repath(folders);
        let moved = by_path(folders);
        let new = |id: String| moved_id(&id, &moved).unwrap_or(id);
        let mut known = self.closed_copies.lock().expect("no panic holds it");
        let copies = std::mem::take(&mut *known).into_iter();
        *known = copies.map(|(id, copy)| (new(id), copy.map(new))).collect();
    }

    async fn paths(
        &self,
        folder: &str,
        change: Change<'_>,
        listed: &[RemoteFolder],
    ) -> Result<Paths> {
        let mut slot = self.connection.lock().await;
        let mut c = self.connection(&mut slot).await?;
        let found = async {
            let (_, here) = c.namespaces().await?.home(Some(path_of(folder)));
            let here = match here {
                Some(delimiter) => Some(delimiter),
                None => c.delimiter().await?,
            };
            match change {
                Change::Name(name) => Paths::renamed(folder, name, here, self.gmail),
                Change::Parent(parent) | Change::Into { parent, .. } => {
                    let parent = parent.map(path_of);
                    let name = new_name(change);
                    let (above, there) = place(&mut c, parent, self.folder_root).await?;
                    if here != there {
                        let reason = "the delimiter there is another one";
                        return Err(new_folder::refused_place(Error::Rejected(reason.into())));
                    }
                    let in_name = |d: &&str| name.is_some_and(|name| name.contains(d));
                    if let Some(d) = here.as_deref().filter(in_name) {
                        return Err(new_folder::separator(d));
                    }
                    let gmail = self.gmail;
                    Ok(Paths::moved_to(folder, name, above, here, gmail, listed))
                }
            }
        }
        .await;
        Self::settle(&mut slot, c, found)
    }

    /// The row of the list around the new path. The top level of the person can be inside one
    /// ("INBOX.", `Folders` of Proton).
    fn around<'a>(
        &self,
        listed: &'a [RemoteFolder],
        parent: Option<&'a str>,
        at: &Paths,
    ) -> Option<&'a str> {
        let path = match at.delimiter.as_deref() {
            Some(d) => at.above.trim_end_matches(d),
            None => at.above.as_str(),
        };
        let found = listed
            .iter()
            .find(|f| same_mailbox(path_of(&f.remote_id), path));
        found.map(|f| f.remote_id.as_str()).or(parent)
    }

    /// The mailboxes of a team or of another person are not renamed one after another.
    async fn is_own(&self, folder: &RemoteFolder) -> Result<bool> {
        let mut slot = self.connection.lock().await;
        let mut c = self.connection(&mut slot).await?;
        let path = RemoteFolder {
            remote_id: path_of(&folder.remote_id).to_owned(),
            ..folder.clone()
        };
        let own = c.namespaces().await.map(|n| n.own(&path));
        Self::settle(&mut slot, c, own)
    }

    /// One RENAME. Without a clear answer, the list of the server decides.
    async fn ask(&self, old: &str, new: &str) -> Result<Asked> {
        let refusal = {
            let mut slot = self.connection.lock().await;
            let mut c = self.connection(&mut slot).await?;
            let result = c.rename(old, new).await;
            match Self::settle(&mut slot, c, result) {
                Ok(()) => return Ok(Asked::Done),
                Err(e @ Error::Auth(_)) => return Err(e),
                Err(e) => e,
            }
        };
        Ok(match self.list_folders().await {
            Ok(listed) if row(&listed, old).is_none() && row(&listed, new).is_some() => Asked::Done,
            Ok(_) => Asked::Refused(refusal),
            Err(_) => Asked::Unsure(refusal),
        })
    }

    /// Renames the mailboxes inside one after another. `None` when all of them have their new
    /// path; an error when none has it; else a later call does the rest.
    async fn each_inside(&self, listed: &[RemoteFolder], at: &Paths) -> Option<Result<()>> {
        let mut done: Vec<(String, String)> = Vec::new();
        for old in left(listed, at) {
            let new = at.moved(&old).expect("it is inside");
            let stop = match self.ask(&old, &new).await {
                Ok(Asked::Done) => {
                    done.push((old, new));
                    continue;
                }
                Ok(Asked::Unsure(e)) => {
                    log::warn!("IMAP: no answer to a rename: {e}");
                    return Some(Ok(()));
                }
                Ok(Asked::Refused(e)) | Err(e) => e,
            };
            if matches!(stop, Error::Rejected(_)) {
                while let Some((old, new)) = done.pop() {
                    if !matches!(self.ask(&new, &old).await, Ok(Asked::Done)) {
                        log::warn!("IMAP: a folder keeps its new path after a refusal");
                        return Some(Ok(()));
                    }
                }
            }
            return Some(if done.is_empty() { Err(stop) } else { Ok(()) });
        }
        None
    }

    /// What can be left after the server has the new path: mailboxes that it did not take along,
    /// and the subscriptions. `listed` is from after the rename.
    async fn complete(&self, at: &Paths, listed: Vec<RemoteFolder>) -> Result<RemoteFolder> {
        for old in left(&listed, at) {
            let new = at.moved(&old).expect("it is inside");
            match self.ask(&old, &new).await? {
                Asked::Done => {}
                Asked::Refused(Error::Rejected(e)) => {
                    log::warn!("IMAP: a folder inside keeps its old path: {e}");
                }
                Asked::Refused(e) | Asked::Unsure(e) => return Err(e),
            }
        }
        let hidden = |f: &RemoteFolder| f.hidden;
        let was_hidden = {
            let mut slot = self.connection.lock().await;
            let mut c = self.connection(&mut slot).await?;
            let mut known = self.subscriptions.lock().await;
            let result = match &mut *known {
                Some(known) => move_subscriptions(&mut c, known, &listed, at).await,
                None => Ok(()),
            };
            Self::settle(&mut slot, c, result)?;
            // The list came before the subscriptions moved.
            let mut mailboxes: Vec<RemoteFolder> = (listed.iter())
                .filter(|f| !is_no_mailbox(&f.remote_id))
                .cloned()
                .collect();
            if let Some(known) = &*known {
                known.apply(&mut mailboxes);
            }
            row(&mailboxes, &at.new).is_some_and(hidden)
        };
        let found = row(&listed, &at.new).cloned();
        let found = found.unwrap_or_else(|| RemoteFolder::new(&at.new, &*at.name, None));
        Ok(RemoteFolder {
            name: at.name.clone(),
            hidden: was_hidden,
            ..found
        })
    }

    /// A subscription of a mailbox that was on the new path before would show a hidden Folder.
    async fn drop_stale_subscriptions(&self, listed: &[RemoteFolder], at: &Paths) -> Result<()> {
        let mut slot = self.connection.lock().await;
        let mut c = self.connection(&mut slot).await?;
        let known = self.subscriptions.lock().await;
        let mut result = Ok(());
        if let Some(known) = &*known {
            for folder in listed {
                let path = path_of(&folder.remote_id);
                let Some(new) = at.moved(path) else { continue };
                let free = row(listed, &new).is_none();
                if free && !known.contains(path) && known.contains(&new) {
                    result = allowed(c.subscribe(&new, false).await);
                }
                if result.is_err() {
                    break;
                }
            }
        }
        Self::settle(&mut slot, c, result)
    }
}

/// The subscription of each Folder that left its old path. The server does not take them along
/// (RFC 3501 6.3.9), and where it does, this changes nothing.
async fn move_subscriptions(
    c: &mut Session,
    known: &mut Subscriptions,
    listed: &[RemoteFolder],
    at: &Paths,
) -> Result<()> {
    for folder in listed {
        let new = path_of(&folder.remote_id);
        let Some(old) = at.before(new).filter(|old| old != new) else {
            continue;
        };
        if row(listed, &old).is_some() || !known.contains(&old) {
            continue;
        }
        // The new one first: a cut in between leaves one too many.
        allowed(c.subscribe(new, true).await)?;
        allowed(c.subscribe(&old, false).await)?;
        known.rename(&old, new);
    }
    Ok(())
}

/// The Folder has its name, and a subscription that the server refuses only hides or shows it.
fn allowed(answer: Result<()>) -> Result<()> {
    match answer {
        Err(Error::Rejected(e)) => {
            log::warn!("IMAP: the subscription of a renamed folder: {e}");
            Ok(())
        }
        answer => answer,
    }
}

/// The ids of Messages after their Folders got new ids: each one that changes, with the new one.
/// `folders` has the old and the new id of each Folder, and all of them change at once.
pub fn new_ids<'a>(
    ids: impl IntoIterator<Item = &'a str>,
    folders: &[(String, String)],
) -> Vec<(String, String)> {
    let moved = by_path(folders);
    let new = |id: &str| Some((id.to_owned(), moved_id(id, &moved)?));
    ids.into_iter().filter_map(new).collect()
}

/// The cursor that goes on from the same marks after the Folders got new ids.
pub fn new_cursor(cursor: &SyncCursor, folders: &[(String, String)]) -> Result<SyncCursor> {
    let mut state = State::decode(cursor)
        .ok_or_else(|| Error::CursorExpired("this is not an IMAP account cursor".into()))?;
    state.repath(&by_path(folders));
    Ok(state.encode())
}

pub(crate) fn by_path(folders: &[(String, String)]) -> HashMap<&str, &str> {
    let paths = folders
        .iter()
        .map(|(old, new)| (path_of(old), path_of(new)));
    paths.collect()
}
