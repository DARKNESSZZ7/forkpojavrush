//! Moves of a folder to another place. The store has the new place at once, and the move waits
//! here until the server has it.
//!
//! What each part does:
//! - A move writes a row ([`start`]), one for each folder: the next move of the same folder changes
//!   the row. A move back before the row went out removes it, so the server hears nothing.
//! - A row goes out as `sent`. When it is still here later (no connection, a restart), nobody knows
//!   what the server did. It goes out again: the source looks at the list before it asks.
//! - The list of a sync does not undo a move that waits, nor one that ended while the server wrote
//!   the list ([`keep_places`]).
//! - A server that fails does not stop the sync: the row waits and the rest goes on.
//!
//! The order of the moves is the order that the tree of the server allows: a folder can need the
//! place that another one leaves.
//!
//! A delete in an account with real folders is a move into Trash, and its undo a move back, so
//! both are rows here too ([`Kind`], [`trash`]). Where Trash takes no folder, the row is the one of
//! [`groups`]. What is special for labels is in [`labels`], and for folders whose id is their path
//! (IMAP) in [`by_path`].

mod by_path;
mod groups;
mod labels;
mod trash;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use hyperbox_core::contract::model::{AccountId, Folder, FolderId};
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::{is_inside, movable};
use rusqlite::{Row, params};
use tokio::time::Instant;

use crate::Event;
use crate::account::Worker;
use crate::db::State;
use crate::jobs::{MAX_ATTEMPTS, wait_after};
use crate::label_deletes::has_labels;
use crate::new_folders::as_remote;
use crate::queue::{Db as _, Queue, json};

pub(crate) use by_path::{has_paths, sent_by_path};
pub use groups::{DeleteWay, way};
pub(crate) use groups::{
    RELEASE_ALL, SCHEMA as SCHEMA_29, check_not_in_groups, empties, next_due as next_round_due,
    release, release_name,
};
pub(crate) use labels::is_half;
pub(crate) use trash::{delete, has_name, restore};

/// `old_parent`: the place on the server. A parent is a `remote_id`, and NULL is the top level.
pub(crate) const SCHEMA: &str = "CREATE TABLE folder_moves (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account INTEGER NOT NULL,
    remote_id TEXT NOT NULL,
    old_parent TEXT,
    parent TEXT,
    sent INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL DEFAULT 0,
    UNIQUE (account, remote_id)
);";

/// Version 26. `kind`: a [`Kind`]. `name`: what a folder that is deleted was called before. `back`:
/// where the person saw it then, which can be a place that the server never had. For a detour: the
/// place that went out.
pub(crate) const SCHEMA_26: &str = "
ALTER TABLE folder_moves ADD COLUMN kind INTEGER NOT NULL DEFAULT 0;
ALTER TABLE folder_moves ADD COLUMN name TEXT;
ALTER TABLE folder_moves ADD COLUMN back TEXT;
";

/// A list with the old place after this time is a new move of another device.
const SETTLED: Duration = Duration::from_secs(2 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Move,
    /// Into Trash, which can give the folder another name.
    Trash,
    /// Out of Trash, with the name from before.
    Restore,
    /// Of a folder whose move to another place went out and is perhaps not finished, where the
    /// server can have half of it ([`in_steps`]).
    Detour,
    /// A delete in [`groups`] that the person can still undo.
    Groups,
    /// The same, and its emails go.
    Emptying,
}

#[derive(Clone, Debug)]
pub(crate) struct FolderMove {
    id: i64,
    pub(crate) remote_id: String,
    old_parent: Option<String>,
    parent: Option<String>,
    sent: bool,
    attempts: u32,
    next_at: i64,
    kind: Kind,
    name: Option<String>,
    back: Option<String>,
}

impl FolderMove {
    fn of(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            remote_id: row.get(1)?,
            old_parent: row.get(2)?,
            parent: row.get(3)?,
            sent: row.get(4)?,
            attempts: row.get(5)?,
            next_at: row.get(6)?,
            kind: match row.get(7)? {
                0 => Kind::Move,
                1 => Kind::Trash,
                2 => Kind::Restore,
                3 => Kind::Detour,
                4 => Kind::Groups,
                _ => Kind::Emptying,
            },
            name: row.get(8)?,
            back: row.get(9)?,
        })
    }
}

struct Done {
    remote_id: String,
    /// The places that an old list can still have.
    old: Vec<Option<String>>,
    parent: Option<String>,
    /// The name that an old list can still have, and the one of now.
    names: Option<(String, String)>,
    at: Instant,
}

/// What the server answered to a row.
struct Answer {
    folder: RemoteFolder,
    /// The name from before, when the row changes it.
    was: Option<String>,
}

/// The moves that the server did and that the next lists can contradict.
#[derive(Default, Clone)]
pub(crate) struct DoneMoves(Arc<Mutex<Vec<Done>>>);

impl DoneMoves {
    fn lock(&self) -> MutexGuard<'_, Vec<Done>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, at: Instant, done: &FolderMove, names: Option<(String, String)>) {
        let mut all = self.lock();
        let before = all.iter().position(|d| d.remote_id == done.remote_id);
        let mut old = before.map_or_else(Vec::new, |at| all.remove(at).old);
        old.push(done.old_parent.clone());
        old.retain(|place| *place != done.parent);
        all.push(Done {
            remote_id: done.remote_id.clone(),
            old,
            parent: done.parent.clone(),
            names,
            at,
        });
    }

    /// A folder with a third place ends this: another device moved it since.
    fn apply(&self, now: Instant, list: &mut [RemoteFolder]) {
        self.lock().retain(|done| {
            if now.duration_since(done.at) >= SETTLED {
                return false;
            }
            let Some(at) = list.iter().position(|f| f.remote_id == done.remote_id) else {
                return true;
            };
            let old_name = (done.names.as_ref()).filter(|(old, _)| *old == list[at].name);
            let here = list[at].parent == done.parent;
            let late = done.old.contains(&list[at].parent) || (here && old_name.is_some());
            if late && fits(list, &done.remote_id, done.parent.as_deref()) {
                list[at].parent.clone_from(&done.parent);
                if let Some((_, name)) = old_name {
                    list[at].name.clone_from(name);
                }
            }
            late
        });
    }
}

/// `parent` is in the list and not inside the folder.
fn fits(list: &[RemoteFolder], folder: &str, parent: Option<&str>) -> bool {
    parent.is_none_or(|parent| {
        list.iter().any(|f| f.remote_id == parent) && !is_inside(list, parent, folder)
    })
}

impl Queue {
    fn folder_moves(&self, account: AccountId) -> Result<Vec<FolderMove>> {
        self.conn
            .prepare_cached(
                "SELECT id, remote_id, old_parent, parent, sent, attempts, next_at,
                     kind, name, back
                 FROM folder_moves WHERE account = ? ORDER BY id",
            )
            .db()?
            .query_map([account.0], FolderMove::of)
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
    }

    fn save_folder_move(&self, account: AccountId, row: &FolderMove) -> Result<()> {
        self.conn
            .execute(
                "UPDATE folder_moves SET old_parent = ?, parent = ?, sent = ?, attempts = ?, next_at = ?,
                     kind = ?, name = ?, back = ?
                 WHERE id = ? AND account = ?",
                params![
                    row.old_parent,
                    row.parent,
                    row.sent,
                    row.attempts,
                    row.next_at,
                    row.kind as i64,
                    row.name,
                    row.back,
                    row.id,
                    account.0
                ],
            )
            .db()
            .map(drop)
    }

    fn end_folder_move(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM folder_moves WHERE id = ?", [id])
            .db()
            .map(drop)
    }

    /// The server gave a folder a new id with its move. What waits for the folder goes to it, and
    /// the next list brings it into the store.
    fn folder_has_new_id(&mut self, account: AccountId, old: &str, new: &str) -> Result<()> {
        let tx = self.conn.transaction().db()?;
        tx.execute(
            "UPDATE actions SET job = replace(job, ?, ?) WHERE account = ?",
            params![json(&old)?, json(&new)?, account.0],
        )
        .db()?;
        for (table, column) in [
            ("deletes", "place"),
            ("hidden_changes", "remote_id"),
            ("folder_renames", "remote_id"),
            ("folder_moves", "remote_id"),
            ("folder_moves", "old_parent"),
            ("folder_moves", "parent"),
            ("folder_moves", "back"),
        ] {
            tx.execute(
                &format!("UPDATE {table} SET {column} = ? WHERE account = ? AND {column} = ?"),
                params![new, account.0, old],
            )
            .db()?;
        }
        tx.commit().db()
    }
}

/// Moves a folder in the store and lets it wait for the server. Gives its parent from before.
pub(crate) fn start(
    s: &mut State,
    account: AccountId,
    folder: FolderId,
    parent: Option<FolderId>,
) -> Result<Option<FolderId>> {
    let folders = s.store.folders(account)?;
    let find = |id: FolderId| {
        let found = folders.iter().find(|f| f.id == id);
        found.ok_or_else(|| Error::NotFound("The folder is not there any more.".into()))
    };
    let now = find(folder)?;
    let place = parent.map(find).transpose()?.map(|f| f.remote_id.clone());
    let mut list = as_remote(&folders);
    movable(&list, &now.remote_id, place.as_deref())?;
    if now.parent == parent {
        return Ok(parent);
    }
    let row = list.iter_mut().find(|f| f.remote_id == now.remote_id);
    let row = row.expect("`movable` found it");
    let old = std::mem::replace(&mut row.parent, place.clone());

    // The queue first: after a stop between the two, the next sync puts the move in the store.
    let waiting = s.queue.folder_moves(account)?;
    match waiting.into_iter().find(|m| m.remote_id == now.remote_id) {
        Some(row) if row.kind == Kind::Emptying => return Err(groups::goes()),
        Some(row) if !row.sent && row.old_parent == place => s.queue.end_folder_move(row.id)?,
        Some(row) => {
            let goes = matches!(row.kind, Kind::Move | Kind::Detour);
            let row = if goes && in_steps(s, account)? {
                row.to(place)
            } else {
                FolderMove {
                    parent: place,
                    ..row.away()
                }
            };
            s.queue.save_folder_move(account, &row)?;
        }
        None => s
            .queue
            .conn
            .execute(
                "INSERT INTO folder_moves (account, remote_id, old_parent, parent) VALUES (?, ?, ?, ?)",
                params![account.0, now.remote_id, old, place],
            )
            .db()
            .map(drop)?,
    }
    s.store.set_folders(account, &list)?;
    Ok(now.parent)
}

/// Puts the moves on top of a folder list of the server.
pub(crate) fn keep_places(
    s: &State,
    account: AccountId,
    done: &DoneMoves,
    now: Instant,
    list: &mut [RemoteFolder],
) -> Result<()> {
    labels::gather(s, account, list)?;
    // `list` then has the places of the store, which say nothing about the server.
    let is_kept = s.queue.folder_rename(account)?.is_some() || sent_by_path(s, account)?.is_some();
    done.apply(now, list);
    let mut waiting = Vec::new();
    for mut row in s.queue.folder_moves(account)? {
        let Some(folder) = list.iter().find(|f| f.remote_id == row.remote_id) else {
            continue;
        };
        let other_name = row.kind == Kind::Restore && row.name.as_ref() != Some(&folder.name);
        if folder.parent == row.parent && !other_name {
            if !row.sent && !is_kept {
                // Another device did the same.
                s.queue.end_folder_move(row.id)?;
            }
            continue;
        }
        // The source shows a move that is not finished at its end.
        let at_detour = row.kind == Kind::Detour && folder.parent == row.back;
        if folder.parent != row.old_parent && !at_detour {
            row.old_parent.clone_from(&folder.parent);
            s.queue.save_folder_move(account, &row)?;
        }
        waiting.push(row);
    }
    // One move can make the room for another: again until nothing fits.
    loop {
        let before = waiting.len();
        waiting.retain(|row| {
            let fits = fits(list, &row.remote_id, row.parent.as_deref());
            if fits && let Some(f) = list.iter_mut().find(|f| f.remote_id == row.remote_id) {
                f.parent.clone_from(&row.parent);
                if let (Kind::Restore, Some(name)) = (row.kind, &row.name) {
                    f.name.clone_from(name);
                }
            }
            !fits
        });
        if waiting.len() == before {
            return Ok(());
        }
    }
}

/// The moves that the tree of the server allows now, the oldest first. When there is none, the
/// oldest one: only the server can say what is wrong.
fn possible(folders: &[Folder], waiting: Vec<FolderMove>) -> Vec<FolderMove> {
    let mut server = as_remote(folders);
    for row in &waiting {
        if let Some(f) = server.iter_mut().find(|f| f.remote_id == row.remote_id) {
            f.parent.clone_from(&row.old_parent);
        }
    }
    // The server never hears of a place for these.
    let waiting: Vec<FolderMove> = (waiting.into_iter())
        .filter(|row| !row.kind.is_in_groups())
        .collect();
    // Trash takes each folder: one that has the name of another one gets a free name.
    let can = |row: &&FolderMove| {
        row.kind == Kind::Trash || movable(&server, &row.remote_id, row.parent.as_deref()).is_ok()
    };
    let now: Vec<FolderMove> = waiting.iter().filter(can).cloned().collect();
    if now.is_empty() {
        waiting.into_iter().take(1).collect()
    } else {
        now
    }
}

fn next(s: &State, account: AccountId) -> Result<Option<FolderMove>> {
    let waiting = s.queue.folder_moves(account)?;
    if waiting.is_empty() {
        return Ok(None);
    }
    let waiting = labels::ready(s, account, waiting)?;
    let possible = possible(&s.store.folders(account)?, waiting);
    Ok(possible.into_iter().min_by_key(|m| m.next_at))
}

/// When the next move may go out.
pub(crate) fn next_due(s: &State, account: AccountId) -> Result<Option<i64>> {
    Ok(next(s, account)?.map(|m| m.next_at))
}

/// What to ask the server for now.
struct Claim {
    /// `sent` is the one from before this request.
    row: FolderMove,
    /// [`in_steps`].
    steps: bool,
}

/// The next move that may go out at `now`, marked as sent. `None` for `now` asks all of them.
fn claim(s: &State, account: AccountId, now: Option<i64>) -> Result<Option<Claim>> {
    let due = |m: &FolderMove| now.is_none_or(|now| m.next_at <= now);
    let Some(row) = next(s, account)?.filter(due) else {
        return Ok(None);
    };
    let sent = FolderMove {
        sent: true,
        ..row.clone()
    };
    s.queue.save_folder_move(account, &sent)?;
    Ok(Some(Claim {
        row: row.request(),
        steps: in_steps(s, account)?,
    }))
}

/// Whether a move can stop in the middle: some of the labels or of the paths have the new place,
/// and some the old one.
fn in_steps(s: &State, account: AccountId) -> Result<bool> {
    Ok(has_labels(s, account)? || has_paths(s, account)?)
}

/// The server can have half of it.
pub(crate) fn not_finished() -> Error {
    Error::Server {
        message: "The move of a folder is not finished.".into(),
        retry_after: None,
    }
}

/// What the person wants now: the row can have a later place than `sent`, which went out.
fn current(queue: &Queue, account: AccountId, sent: &FolderMove) -> Result<Option<FolderMove>> {
    let rows = queue.folder_moves(account)?;
    Ok(rows.into_iter().find(|m| m.id == sent.id))
}

/// The server has the folder in the place that `sent` asked for. `true`: the person wants it there
/// still. A later place is a new move.
pub(crate) fn arrive(queue: &Queue, account: AccountId, sent: &FolderMove) -> Result<bool> {
    let Some(row) = current(queue, account, sent)? else {
        return Ok(false);
    };
    if row.parent == sent.parent {
        queue.end_folder_move(row.id)?;
        return Ok(true);
    }
    let old_parent = sent.parent.clone();
    queue.save_folder_move(account, &again(row, old_parent))?;
    Ok(false)
}

/// The server has the folder in the place that `sent` asked for, perhaps under a new id.
fn finish(
    s: &mut State,
    account: AccountId,
    sent: &FolderMove,
    answer: Answer,
    (done, at): (&DoneMoves, Instant),
) -> Result<()> {
    let Answer { folder, was } = answer;
    if arrive(&s.queue, account, sent)? && was.is_some() {
        show_name(s, account, &sent.remote_id, &folder.name)?;
    }
    if folder.remote_id == sent.remote_id {
        // In the same call as the row: the next list finds one of the two.
        done.add(at, sent, was.map(|was| (was, folder.name)));
        return Ok(());
    }
    s.queue
        .folder_has_new_id(account, &sent.remote_id, &folder.remote_id)
}

/// A list after it says the same, but the person sees the name now.
fn show_name(s: &mut State, account: AccountId, remote_id: &str, name: &str) -> Result<()> {
    let mut list = as_remote(&s.store.folders(account)?);
    match list.iter_mut().find(|f| f.remote_id == remote_id) {
        Some(f) if f.name != name => f.name = name.to_owned(),
        _ => return Ok(()),
    }
    s.store.set_folders(account, &list).map(drop)
}

/// The later place of `row` is a new move from `old_parent`.
fn again(row: FolderMove, old_parent: Option<String>) -> FolderMove {
    let row = match row.kind {
        Kind::Detour => FolderMove {
            kind: Kind::Move,
            back: None,
            ..row
        },
        _ => row,
    };
    FolderMove {
        old_parent,
        sent: false,
        attempts: 0,
        next_at: 0,
        ..row
    }
}

/// The server refused `sent` for good: the folder goes back. Gives it when the person has to hear
/// of it: not when a later move already took it from that place.
fn refuse(s: &mut State, account: AccountId, sent: &FolderMove) -> Result<Option<Folder>> {
    let Some(row) = current(&s.queue, account, sent)? else {
        return Ok(None);
    };
    if row.parent == row.old_parent {
        s.queue.end_folder_move(row.id)?;
        return Ok(None);
    }
    if row.parent != sent.parent {
        let old_parent = row.old_parent.clone();
        let mut row = again(row, old_parent);
        if row.back == sent.parent {
            row.back.clone_from(&row.old_parent);
        }
        if sent.kind == Kind::Trash {
            // It never went to Trash, so its name is the one from before.
            row.kind = Kind::Move;
        }
        s.queue.save_folder_move(account, &row)?;
        return Ok(None);
    }
    let folders = s.store.folders(account)?;
    let mut list = as_remote(&folders);
    // A move that waited when the person deleted the folder still has to go out.
    let to_back = row.kind.is_delete()
        && row.back != row.old_parent
        && fits(&list, &row.remote_id, row.back.as_deref());
    // Until the next list says where the server has it.
    let old = if to_back { &row.back } else { &row.old_parent };
    let old = old.clone();
    let old = old.filter(|old| fits(&list, &row.remote_id, Some(old)));
    if let Some(f) = list.iter_mut().find(|f| f.remote_id == row.remote_id) {
        f.parent = old;
    }
    if to_back {
        let (old_parent, parent) = (row.old_parent.clone(), row.back.clone());
        let row = FolderMove {
            parent,
            kind: Kind::Move,
            ..again(row.clone(), old_parent)
        };
        s.queue.save_folder_move(account, &row)?;
    } else {
        s.queue.end_folder_move(row.id)?;
    }
    s.store.set_folders(account, &list)?;
    Ok(folders.into_iter().find(|f| f.remote_id == row.remote_id))
}

/// What to do with a folder change after an error that stops only this change.
pub(crate) enum After {
    /// The server does not have the folder any more.
    Gone,
    Again {
        attempts: u32,
        next_at: i64,
    },
    Refused,
}

impl Worker {
    /// Sends the moves that may go. A server that fails makes them wait, and is no error of the
    /// account: the mail goes on.
    pub(crate) async fn send_folder_moves(&self) -> Result<()> {
        self.send_moves(Some(self.clock.now_ms())).await.map(drop)
    }

    /// Before a change that needs the folders in their places on the server too.
    pub(crate) async fn finish_folder_moves(&self) -> Result<()> {
        match self.send_moves(None).await? {
            Some(waits) => Err(waits),
            None => Ok(()),
        }
    }

    /// `now`: only the ones that are due. Gives the error of a move that has to wait.
    async fn send_moves(&self, now: Option<i64>) -> Result<Option<Error>> {
        let account = self.account;
        let _turn = self.move_turn.lock().await;
        loop {
            let claimed = self.db.call(move |s| claim(s, account, now)).await?;
            let Some(claim) = claimed else {
                return Ok(None);
            };
            if let Some(waits) = self.send_move(claim).await? {
                return Ok(Some(waits));
            }
        }
    }

    /// One request and what comes after it. Gives the error when the move has to wait.
    async fn send_move(&self, Claim { row: sent, steps }: Claim) -> Result<Option<Error>> {
        let account = self.account;
        let Some((error, began)) = self.carry_out(&sent, steps).await? else {
            return Ok(None);
        };
        let is_half = steps && (sent.sent || began);
        if steps && !is_half {
            let sent = sent.clone();
            self.db
                .call(move |s| labels::nothing_began(s, account, &sent))
                .await?;
        }
        // A half is never given up: the count stays below the last one.
        let attempts = if is_half {
            sent.attempts.min(MAX_ATTEMPTS - 2)
        } else {
            sent.attempts
        };
        match self.after(attempts, error)? {
            (After::Gone, _) => self.end_move(&sent).await?,
            (After::Refused, error) => self.refuse_folder_move(sent, error).await?,
            (After::Again { attempts, next_at }, error) => {
                log::warn!("account {}: the move of a folder waits: {error}", account.0);
                self.db
                    .call(move |s| {
                        let Some(row) = current(&s.queue, account, &sent)? else {
                            return Ok(());
                        };
                        let row = FolderMove {
                            attempts,
                            next_at,
                            ..row
                        };
                        s.queue.save_folder_move(account, &row)
                    })
                    .await?;
                return Ok(Some(error));
            }
        }
        Ok(None)
    }

    /// `None`: the row is done, or the folder is gone. Else the error, and whether the server did
    /// a part of the move.
    async fn carry_out(&self, sent: &FolderMove, steps: bool) -> Result<Option<(Error, bool)>> {
        if let Some(paths) = &self.paths {
            match sent.kind {
                Kind::Move => return self.move_path(paths, sent).await,
                Kind::Trash => return self.throw_path(paths, sent).await,
                Kind::Restore => return self.restore_path(paths, sent).await,
                Kind::Detour | Kind::Groups | Kind::Emptying => {}
            }
        }
        match self.ask(sent).await {
            Ok(Some(answer)) if steps && answer.folder.parent != sent.parent => {
                Ok(Some((not_finished(), true)))
            }
            Ok(Some(answer)) => {
                self.finish_folder_move(sent.clone(), answer).await?;
                Ok(None)
            }
            // The next list takes the folder out of the store.
            Ok(None) => self.end_move(sent).await.map(|()| None),
            Err(error) => Ok(Some((error, false))),
        }
    }

    async fn end_move(&self, sent: &FolderMove) -> Result<()> {
        let id = sent.id;
        self.db.call(move |s| s.queue.end_folder_move(id)).await
    }

    /// `None`: the server has no such folder any more.
    async fn ask(&self, sent: &FolderMove) -> Result<Option<Answer>> {
        let (id, parent) = (&sent.remote_id, sent.parent.as_deref());
        match sent.kind {
            Kind::Move | Kind::Detour => {
                let folder = self.source.move_folder(id, parent).await?;
                Ok(Some(Answer { folder, was: None }))
            }
            Kind::Trash => {
                let folder = self.source.trash_folder(id).await?;
                let was = sent.name.clone();
                Ok(folder.map(|folder| Answer { folder, was }))
            }
            Kind::Restore => self.ask_to_restore(sent).await.map(Some),
            Kind::Groups | Kind::Emptying => unreachable!("`possible` leaves these out"),
        }
    }

    /// The error comes back, or is the result when it stops all changes of the account. A server
    /// that fails makes the change wait, and is no error of the account.
    pub(crate) fn after(&self, attempts: u32, error: Error) -> Result<(After, Error)> {
        let after = match &error {
            Error::NotFound(_) => After::Gone,
            Error::Server { retry_after, .. } => {
                // While the server fails as a whole, no try counts.
                let counts = self.sync_works.load(Ordering::SeqCst);
                let attempts = attempts + u32::from(counts);
                if attempts >= MAX_ATTEMPTS {
                    After::Refused
                } else {
                    let asked = Duration::from_secs(retry_after.unwrap_or(0));
                    let wait = wait_after(attempts.max(1)).max(asked).as_millis();
                    let wait = i64::try_from(wait).unwrap_or(i64::MAX);
                    let next_at = self.clock.now_ms().saturating_add(wait);
                    After::Again { attempts, next_at }
                }
            }
            Error::Storage(_) => {
                self.jobs_wait_for_keyring.store(true, Ordering::SeqCst);
                return Err(error);
            }
            Error::Offline(_) | Error::Auth(_) | Error::Blocked { .. } => return Err(error),
            _ => After::Refused,
        };
        Ok((after, error))
    }

    async fn finish_folder_move(&self, sent: FolderMove, answer: Answer) -> Result<()> {
        let (account, done, at) = (self.account, self.done_moves.clone(), Instant::now());
        let renamed = answer.folder.remote_id != sent.remote_id;
        self.db
            .call(move |s| finish(s, account, &sent, answer, (&done, at)))
            .await?;
        if renamed {
            log::warn!("account {}: a moved folder has a new id", account.0);
            self.signals.wake.notify_one();
        }
        Ok(())
    }

    async fn refuse_folder_move(&self, sent: FolderMove, error: Error) -> Result<()> {
        let account = self.account;
        log::warn!(
            "account {}: the server refused to move a folder: {error}",
            account.0
        );
        let (kind, row) = (sent.kind, sent.clone());
        let deletes = self
            .db
            .call(move |s| labels::deletes_after(s, account, &row));
        for id in deletes.await? {
            self.refuse_label_delete(id, &error).await?;
        }
        let refusal = error.clone();
        let told = self
            .db
            .call(move |s| {
                if sent.kind == Kind::Trash {
                    groups::remember(s, account, &refusal)?;
                }
                let Some(folder) = refuse(s, account, &sent)? else {
                    return Ok(None);
                };
                let folders = s.store.folders(account)?;
                let to = folders
                    .iter()
                    .find(|f| Some(&f.remote_id) == sent.parent.as_ref());
                Ok(Some((folder, to.map(|f| f.id))))
            })
            .await?;
        self.emit(Event::ThreadsChanged { account });
        if let Some((folder, parent)) = told {
            let (folder, name) = (folder.id, folder.name);
            self.emit(match kind {
                Kind::Move | Kind::Detour => Event::FolderMoveRefused {
                    account,
                    folder,
                    name,
                    parent,
                },
                Kind::Trash | Kind::Groups | Kind::Emptying => Event::FolderDeleteRefused {
                    account,
                    folder,
                    name,
                },
                Kind::Restore => Event::FolderStaysInTrash {
                    account,
                    folder,
                    name,
                    parent,
                    taken: trash::is_taken(&error),
                },
            });
        }
        Ok(())
    }
}
