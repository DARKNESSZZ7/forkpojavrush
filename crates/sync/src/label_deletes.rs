//! The delete of a folder in an account where the folders are labels (Gmail). Nothing goes to
//! Trash: the server takes the labels away for good, and the emails stay in "All mail".
//!
//! So there is no undo after the request. The delete therefore waits until the person can no longer
//! press Undo, and the queue file keeps the labels and which emails had them: Undo and a refusal
//! bring both back. Until the server does it, and in the lists and pages that are older than its
//! answer, the labels stay out of the store.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use hyperbox_core::contract::model::{AccountId, FolderId};
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::contract::store::Edit;
use hyperbox_core::contract::{Error, Result};
use hyperbox_core::new_folder::{deletable, is_inside, same};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::account::Worker;
use crate::db::State;
use crate::delta::folders_after;
use crate::folder_moves::After;
use crate::local::Mailbox;
use crate::new_folders::as_remote;
use crate::queue::{Db as _, Queue, json, parse};
use crate::{DeletedFolder, Event};

/// How long a delete waits for [`release`] when the app never says that Undo is over.
const LONGEST_UNDO: Duration = Duration::from_secs(5 * 60);

/// Emails per store transaction when the labels come back.
const CHUNK: usize = 1000;

/// Version 26. `labels`: a list of [`Label`], the one that the person deleted first, then the ones
/// inside it. `sent`: a request went out, so the server can have done it.
pub(crate) const SCHEMA: &str = "
CREATE TABLE label_deletes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account INTEGER NOT NULL,
    labels TEXT NOT NULL,
    sent INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL
);
CREATE TABLE label_delete_emails (
    account INTEGER NOT NULL,
    label TEXT NOT NULL,
    remote_id TEXT NOT NULL,
    PRIMARY KEY (account, label, remote_id)
) WITHOUT ROWID;
CREATE INDEX label_delete_emails_of ON label_delete_emails (account, remote_id);
";

/// For [`Queue::open`]: after a restart nobody can press Undo.
pub(crate) const RELEASE_ALL: &str = "UPDATE label_deletes SET next_at = 0;";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Label {
    pub folder: RemoteFolder,
    /// The id that the store had for it. Below zero: another device made it after the delete.
    pub id: FolderId,
}

#[derive(Clone, Debug)]
struct LabelDelete {
    id: i64,
    labels: Vec<Label>,
    sent: bool,
    attempts: u32,
    next_at: i64,
}

impl LabelDelete {
    fn of(row: &rusqlite::Row<'_>) -> rusqlite::Result<(Self, String)> {
        let delete = Self {
            id: row.get(0)?,
            labels: Vec::new(),
            sent: row.get(2)?,
            attempts: row.get(3)?,
            next_at: row.get(4)?,
        };
        Ok((delete, row.get(1)?))
    }

    fn root(&self) -> &RemoteFolder {
        &self.labels[0].folder
    }

    fn names(&self) -> Vec<String> {
        let names = self.labels.iter().map(|l| l.folder.remote_id.clone());
        names.collect()
    }
}

/// What this run knows about the deletes that ended. Pages and lists of the server that are older
/// than the end still name the labels, with the ids that the store had for them.
#[derive(Default)]
pub(crate) struct Ended {
    /// The server does not have them. A label that is made again has another id.
    gone: Vec<(AccountId, Vec<Label>)>,
    /// They came back with these new ids.
    back: HashMap<FolderId, FolderId>,
}

impl Queue {
    fn label_deletes(&self, account: AccountId) -> Result<Vec<LabelDelete>> {
        self.conn
            .prepare_cached(
                "SELECT id, labels, sent, attempts, next_at FROM label_deletes
                 WHERE account = ? ORDER BY id",
            )
            .db()?
            .query_map([account.0], LabelDelete::of)
            .db()?
            .map(|row| {
                let (delete, labels) = row.db()?;
                let labels = parse(&labels)?;
                Ok(LabelDelete { labels, ..delete })
            })
            .collect()
    }

    fn save_label_delete(&self, row: &LabelDelete) -> Result<()> {
        self.conn
            .execute(
                "UPDATE label_deletes SET labels = ?, sent = ?, attempts = ?, next_at = ?
                 WHERE id = ?",
                params![
                    json(&row.labels)?,
                    row.sent,
                    row.attempts,
                    row.next_at,
                    row.id
                ],
            )
            .db()
            .map(drop)
    }

    /// Whether a change that the person made before must reach the server first: one that names a
    /// label of `row` by its id or by its place.
    fn label_delete_is_blocked(&self, account: AccountId, row: &LabelDelete) -> Result<bool> {
        if self.folder_rename(account)?.is_some()
            || self.move_is_before_delete(account, &row.names())?
        {
            return Ok(true);
        }
        let mut names = self
            .conn
            .prepare_cached("SELECT 1 FROM actions WHERE account = ? AND instr(job, ?)")
            .db()?;
        for label in &row.labels {
            let name = json(&label.folder.remote_id)?;
            if names.exists(params![account.0, name]).db()? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Which of the labels each email had.
    fn emails_of(&self, account: AccountId, label: &str) -> Result<Vec<String>> {
        self.conn
            .prepare_cached(
                "SELECT remote_id FROM label_delete_emails WHERE account = ? AND label = ?",
            )
            .db()?
            .query_map(params![account.0, label], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
    }
}

fn end(tx: &rusqlite::Connection, account: AccountId, row: &LabelDelete) -> Result<()> {
    for label in &row.labels {
        tx.execute(
            "DELETE FROM label_delete_emails WHERE account = ? AND label = ?",
            params![account.0, label.folder.remote_id],
        )
        .db()?;
    }
    tx.execute("DELETE FROM label_deletes WHERE id = ?", [row.id])
        .db()
        .map(drop)
}

/// When a delete goes out that nobody releases.
pub(crate) fn after_undo(now: i64) -> i64 {
    let wait = i64::try_from(LONGEST_UNDO.as_millis()).unwrap_or(i64::MAX);
    now.saturating_add(wait)
}

/// Takes a folder and the ones inside it out of the store. The request waits for [`release`].
pub(crate) fn delete(
    s: &mut State,
    account: AccountId,
    folder: FolderId,
    now: i64,
) -> Result<DeletedFolder> {
    let folders = s.store.folders(account)?;
    let root = folders.iter().find(|f| f.id == folder);
    let root = root.ok_or_else(|| Error::NotFound("The folder is not there any more.".into()))?;
    let mut list = as_remote(&folders);
    deletable(&list, &root.remote_id)?;

    let label = |f: &RemoteFolder| {
        let stored = folders
            .iter()
            .find(|stored| stored.remote_id == f.remote_id);
        stored.map(|stored| Label {
            folder: f.clone(),
            id: stored.id,
        })
    };
    let inside = list
        .iter()
        .filter(|f| is_inside(&list, &f.remote_id, &root.remote_id));
    let mut labels: Vec<Label> = inside.filter_map(label).collect();
    labels.sort_by_key(|label| label.id != folder);
    let deleted: HashSet<&str> = labels.iter().map(|l| &*l.folder.remote_id).collect();

    // The queue first: after a stop between the two, the next list leaves the labels out.
    let tx = s.queue.conn.transaction().db()?;
    tx.execute(
        "INSERT INTO label_deletes (account, labels, next_at) VALUES (?, ?, ?)",
        params![account.0, json(&labels)?, after_undo(now)],
    )
    .db()?;
    let id = tx.last_insert_rowid();
    for name in &deleted {
        let mut insert = tx
            .prepare_cached("INSERT OR IGNORE INTO label_delete_emails VALUES (?, ?, ?)")
            .db()?;
        for email in s.store.folder_head(account, name, u32::MAX)? {
            insert.execute(params![account.0, name, email]).db()?;
        }
    }
    tx.commit().db()?;

    list.retain(|f| !deleted.contains(&*f.remote_id));
    s.store.set_folders(account, &list)?;
    Ok(DeletedFolder {
        folder,
        name: root.name.clone(),
        parent: root.parent,
        labels: Some(id),
        groups: None,
    })
}

/// Undo is over: the request can go.
pub(crate) fn release(s: &State, account: AccountId, id: i64) -> Result<()> {
    s.queue
        .conn
        .execute(
            "UPDATE label_deletes SET next_at = 0 WHERE account = ? AND id = ? AND NOT sent",
            params![account.0, id],
        )
        .db()
        .map(drop)
}

/// Undo. Gives the new id of each folder that came back, by its old one.
pub(crate) fn restore(
    s: &mut State,
    account: AccountId,
    id: i64,
) -> Result<Vec<(FolderId, FolderId)>> {
    let rows = s.queue.label_deletes(account)?;
    let row = rows.iter().find(|row| row.id == id && !row.sent);
    let row =
        row.ok_or_else(|| Error::Rejected("The server deleted the folder already.".into()))?;
    let mut others = rows.iter().filter(|other| other.id != id);
    if let Some(parent) = &row.root().parent
        && others.any(|other| other.labels.iter().any(|l| l.folder.remote_id == *parent))
    {
        return Err(Error::Rejected(
            "The folder around it is deleted too. Undo that first.".into(),
        ));
    }
    bring_back(s, account, row, &row.labels)
}

/// Puts `labels` of `row` and their emails into the store again and ends the row. A stop in between
/// leaves the row, and the delete goes on.
fn bring_back(
    s: &mut State,
    account: AccountId,
    row: &LabelDelete,
    labels: &[Label],
) -> Result<Vec<(FolderId, FolderId)>> {
    let mut list = as_remote(&s.store.folders(account)?);
    for label in labels {
        if list.iter().all(|f| f.remote_id != label.folder.remote_id) {
            list.push(label.folder.clone());
        }
    }
    let there: HashSet<String> = list.iter().map(|f| f.remote_id.clone()).collect();
    for folder in &mut list {
        folder.parent = folder.parent.take().filter(|p| there.contains(p));
    }
    let saved = s.store.set_folders(account, &list)?;
    let mut ids = HashMap::new();
    let mut emails: HashMap<String, Vec<FolderId>> = HashMap::new();
    for label in labels {
        let name = &label.folder.remote_id;
        let Some(new) = saved.iter().find(|f| f.remote_id == *name) else {
            continue;
        };
        ids.insert(label.id, new.id);
        for email in s.queue.emails_of(account, name)? {
            emails.entry(email).or_default().push(new.id);
        }
    }

    let places = Mailbox::of(s.store.as_ref(), account)?.places();
    let names: Vec<&str> = emails.keys().map(String::as_str).collect();
    for names in names.chunks(CHUNK) {
        let pending = s.queue.pending_actions(account, names)?;
        let mut edits = Vec::new();
        for name in names {
            // The person deleted it in between.
            let Some((_, mut folders)) = s.store.message_state(account, name)? else {
                continue;
            };
            add(&mut folders, &emails[*name]);
            let actions = pending.get(*name).map_or(&[][..], Vec::as_slice);
            edits.push(Edit {
                remote_id: (*name).to_owned(),
                flags: None,
                folders: Some(folders_after(folders, actions, &places)),
            });
        }
        s.store.apply_edits(account, &edits)?;
    }

    let bases = bases(&s.queue, account)?;
    let tx = s.queue.conn.transaction().db()?;
    for (email, folders) in bases {
        let mut now: Vec<FolderId> = (folders.iter())
            .map(|id| ids.get(id).copied().unwrap_or(*id))
            .collect();
        add(&mut now, emails.get(&email).map_or(&[], Vec::as_slice));
        if now != folders {
            tx.prepare_cached(
                "UPDATE action_bases SET folders = ? WHERE account = ? AND remote_id = ?",
            )
            .db()?
            .execute(params![json(&now)?, account.0, email])
            .db()?;
        }
    }
    end(&tx, account, row)?;
    tx.commit().db()?;
    s.queue.labels.back.extend(&ids);
    Ok(ids.into_iter().filter(|(old, _)| old.0 > 0).collect())
}

fn add(folders: &mut Vec<FolderId>, more: &[FolderId]) {
    for id in more {
        if !folders.contains(id) {
            folders.push(*id);
        }
    }
}

/// The folders on the server of the emails with a change that waits.
fn bases(queue: &Queue, account: AccountId) -> Result<Vec<(String, Vec<FolderId>)>> {
    queue
        .conn
        .prepare_cached(
            "SELECT remote_id, folders FROM action_bases
             WHERE account = ? AND folders IS NOT NULL",
        )
        .db()?
        .query_map([account.0], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))
        .db()?
        .map(|row| {
            let (email, folders) = row.db()?;
            Ok((email, parse(&folders)?))
        })
        .collect()
}

/// Takes the deleted labels out of a list of the server. Gives the ids that the store had for them,
/// so that a page that names one is not a page with an unknown folder: see [`note`].
pub(crate) fn keep_deleted(
    s: &mut State,
    account: AccountId,
    list: &mut Vec<RemoteFolder>,
) -> Result<HashMap<String, FolderId>> {
    let mut ids = HashMap::new();
    for mut row in s.queue.label_deletes(account)? {
        let known = row.labels.len();
        take_out(&mut row.labels, list);
        if row.labels.len() > known {
            s.queue.save_label_delete(&row)?;
        }
        ids.extend(named(&row.labels));
    }
    let gone = &mut s.queue.labels.gone;
    for (_, labels) in gone.iter_mut().filter(|(of, _)| *of == account) {
        take_out(labels, list);
        ids.extend(named(labels));
    }
    Ok(ids)
}

fn named(labels: &[Label]) -> impl Iterator<Item = (String, FolderId)> {
    (labels.iter()).map(|label| (label.folder.remote_id.clone(), label.id))
}

/// Moves the folders of `list` that are one of `labels` out of it, and the ones inside them too:
/// another device can have made one.
fn take_out(labels: &mut Vec<Label>, list: &mut Vec<RemoteFolder>) {
    let has = |labels: &[Label], id: &str| labels.iter().any(|l| l.folder.remote_id == id);
    loop {
        let inside = |f: &&RemoteFolder| {
            !has(labels, &f.remote_id) && f.parent.as_deref().is_some_and(|p| has(labels, p))
        };
        let Some(new) = list.iter().find(inside).cloned() else {
            break;
        };
        // Below the id of each other label that the store does not know.
        let id = labels[0].id.0.abs() * -1_000_000 - labels.len() as i64;
        labels.push(Label {
            folder: new,
            id: FolderId(id),
        });
    }
    list.retain(|f| !has(labels, &f.remote_id));
}

/// Corrects the folders in a page of the server: labels that wait for their delete go into the
/// queue file for an undo, deleted ones go away, and the ones that came back get their new id.
pub(crate) fn note<'a>(
    s: &mut State,
    account: AccountId,
    emails: impl Iterator<Item = (&'a str, &'a mut Vec<FolderId>)>,
) -> Result<()> {
    let rows = s.queue.label_deletes(account)?;
    let Ended { gone, back } = &s.queue.labels;
    if rows.is_empty() && gone.is_empty() && back.is_empty() {
        return Ok(());
    }
    let waiting: HashMap<FolderId, &str> = (rows.iter().flat_map(|row| &row.labels))
        .map(|label| (label.id, &*label.folder.remote_id))
        .collect();
    let gone: HashSet<FolderId> = (gone.iter().flat_map(|(_, labels)| labels))
        .map(|label| label.id)
        .collect();
    let tx = s.queue.conn.unchecked_transaction().db()?;
    for (email, folders) in emails {
        for id in folders.iter_mut() {
            while let Some(new) = back.get(id) {
                *id = *new;
            }
        }
        if !waiting.is_empty() {
            tx.prepare_cached(
                "DELETE FROM label_delete_emails WHERE account = ? AND remote_id = ?",
            )
            .db()?
            .execute(params![account.0, email])
            .db()?;
            for label in folders.iter().filter_map(|id| waiting.get(id)) {
                tx.prepare_cached("INSERT OR IGNORE INTO label_delete_emails VALUES (?, ?, ?)")
                    .db()?
                    .execute(params![account.0, label, email])
                    .db()?;
            }
        }
        folders.retain(|id| !waiting.contains_key(id) && !gone.contains(id));
    }
    tx.commit().db()
}

/// The oldest delete goes first: it can be of a label inside a later one.
pub(crate) fn next_due(s: &State, account: AccountId) -> Result<Option<i64>> {
    let rows = s.queue.label_deletes(account)?;
    match rows.first() {
        Some(row) if !s.queue.label_delete_is_blocked(account, row)? => Ok(Some(row.next_at)),
        _ => Ok(None),
    }
}

/// The delete that waits for a label called `name` in `parent`: the server has the name still.
pub(crate) fn with_name(
    s: &State,
    account: AccountId,
    parent: Option<&str>,
    name: &str,
) -> Result<Option<i64>> {
    let rows = s.queue.label_deletes(account)?;
    let is_it =
        |row: &&LabelDelete| row.root().parent.as_deref() == parent && same(&row.root().name, name);
    Ok(rows.iter().find(is_it).map(|row| row.id))
}

/// Each delete that waits, with the names of its labels.
pub(crate) fn labels_of_deletes(s: &State, account: AccountId) -> Result<Vec<(i64, Vec<String>)>> {
    let rows = s.queue.label_deletes(account)?;
    Ok(rows.iter().map(|row| (row.id, row.names())).collect())
}

fn claim(s: &State, account: AccountId, now: i64) -> Result<Option<LabelDelete>> {
    let Some(mut row) = s.queue.label_deletes(account)?.into_iter().next() else {
        return Ok(None);
    };
    if row.next_at > now || s.queue.label_delete_is_blocked(account, &row)? {
        return Ok(None);
    }
    row.sent = true;
    s.queue.save_label_delete(&row)?;
    Ok(Some(row))
}

/// The row as it is now: a list can have added a label.
fn current(s: &State, account: AccountId, id: i64) -> Result<Option<LabelDelete>> {
    let rows = s.queue.label_deletes(account)?;
    Ok(rows.into_iter().find(|row| row.id == id))
}

fn finish(s: &mut State, account: AccountId, id: i64) -> Result<()> {
    let Some(row) = current(s, account, id)? else {
        return Ok(());
    };
    let tx = s.queue.conn.transaction().db()?;
    end(&tx, account, &row)?;
    tx.commit().db()?;
    s.queue.labels.gone.push((account, row.labels));
    Ok(())
}

impl Worker {
    /// Deletes the labels whose undo is over. A server that fails makes them wait, and is no error
    /// of the account: the mail goes on.
    pub(crate) async fn send_label_deletes(&self) -> Result<()> {
        let account = self.account;
        let _turn = self.move_turn.lock().await;
        loop {
            let now = self.clock.now_ms();
            let claimed = self.db.call(move |s| claim(s, account, now)).await?;
            let Some(sent) = claimed else {
                return Ok(());
            };
            let id = sent.id;
            let answer = match self.source.trash_folder(&sent.root().remote_id).await {
                Ok(_) => None,
                Err(error) => Some(self.after(sent.attempts, error)?),
            };
            match answer {
                None | Some((After::Gone, _)) => {
                    self.db.call(move |s| finish(s, account, id)).await?;
                }
                Some((After::Refused, error)) => self.refuse_label_delete(id, &error).await?,
                Some((After::Again { attempts, next_at }, error)) => {
                    log::warn!(
                        "account {}: the delete of a label waits: {error}",
                        account.0
                    );
                    return self
                        .db
                        .call(move |s| {
                            let Some(mut row) = current(s, account, id)? else {
                                return Ok(());
                            };
                            (row.attempts, row.next_at) = (attempts, next_at);
                            s.queue.save_label_delete(&row)
                        })
                        .await;
                }
            }
        }
    }

    /// The labels that the server still has come back: it can have deleted the ones inside.
    pub(crate) async fn refuse_label_delete(&self, id: i64, error: &Error) -> Result<()> {
        let account = self.account;
        let list = self.source.folders().await?;
        log::warn!(
            "account {}: the server refused to delete a label: {error}",
            account.0
        );
        let back = self
            .db
            .call(move |s| {
                let Some(row) = current(s, account, id)? else {
                    return Ok(None);
                };
                let has = |label: &&Label| {
                    let id = &label.folder.remote_id;
                    list.iter().any(|f| f.remote_id == *id)
                };
                let (there, gone): (Vec<_>, Vec<_>) =
                    row.labels.iter().cloned().partition(|label| has(&label));
                let old = row.labels[0].id;
                let ids = match there.is_empty() {
                    true => {
                        finish(s, account, id)?;
                        return Ok(None);
                    }
                    false => bring_back(s, account, &row, &there)?,
                };
                if !gone.is_empty() {
                    s.queue.labels.gone.push((account, gone));
                }
                let root = ids.into_iter().find(|(from, _)| *from == old);
                Ok(root.map(|(_, new)| (new, row.root().name.clone())))
            })
            .await?;
        self.emit(Event::ThreadsChanged { account });
        if let Some((folder, name)) = back {
            self.emit(Event::FolderDeleteRefused {
                account,
                folder,
                name,
            });
        }
        Ok(())
    }

    /// Before a folder gets `name` in `parent`: a deleted one can have the name on the server
    /// still.
    pub(crate) async fn free_the_name(&self, parent: Option<String>, name: &str) -> Result<()> {
        let (account, name) = (self.account, name.to_owned());
        let (place, wanted) = (parent.clone(), name.clone());
        let (moves, labels) = self
            .db
            .call(move |s| {
                let place = place.as_deref();
                let label = with_name(s, account, place, &wanted)?;
                if let Some(id) = label {
                    // The ones before it go first.
                    for row in s.queue.label_deletes(account)? {
                        if row.id <= id {
                            release(s, account, row.id)?;
                        }
                    }
                }
                let moves = crate::folder_moves::has_name(s, account, place, &wanted)?;
                // A delete waits for the moves too.
                Ok((moves || label.is_some(), label.is_some()))
            })
            .await?;
        if moves {
            self.finish_folder_moves().await?;
        }
        let (place, wanted) = (parent.clone(), name.clone());
        let in_groups = self.db.call(move |s| {
            crate::folder_moves::release_name(s, account, place.as_deref(), &wanted)
        });
        if in_groups.await? {
            self.signals.kick();
            return Err(name_waits());
        }
        if !labels {
            return Ok(());
        }
        self.send_label_deletes().await?;
        let waits = self
            .db
            .call(move |s| with_name(s, account, parent.as_deref(), &name))
            .await?;
        match waits {
            None => Ok(()),
            Some(_) => Err(name_waits()),
        }
    }
}

fn name_waits() -> Error {
    Error::Server {
        message: "The delete of a folder with this name is not finished.".into(),
        retry_after: None,
    }
}

/// Whether the folders of the account are labels.
pub(crate) fn has_labels(s: &State, account: AccountId) -> Result<bool> {
    let account = crate::local::account(s.store.as_ref(), account)?;
    Ok(account.semantics.no_folder)
}
