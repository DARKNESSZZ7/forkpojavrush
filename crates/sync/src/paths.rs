//! The new ids after the rename or the move of a Folder whose id is its path (IMAP): the Folder,
//! the Folders inside it and all their mail. Nothing downloads again.
//!
//! The store and the queue are two files, so the change has two steps, and a row says how far it
//! is: the one of the rename (`renames.rs`), or the sent one of the move (`folder_moves.rs`).
//!
//! 1. The row stands from before the request. After a stop the server can have the new paths, so
//!    nothing of this Account goes to the server before [`FolderPaths::moved`] said it.
//! 2. [`plan`] gives this file its new ids and saves the new ids of the store in the row of the
//!    rename, in one transaction. A move has no such row, so its plan makes one, and the row of a
//!    move that is done ends in the same transaction. A rename and a sent move never wait at the
//!    same time.
//! 3. [`Queue::recover_renames`] does the plan in the store, before any other use of it.
//!
//! When the store has a new id already (a list or a page of the new path came first, or the path
//! was of a Folder that is gone), the two rows exchange their ids. The server does not have the
//! old path any more, so the next list takes that Folder away, and the next sync its mail.

use std::collections::{HashMap, HashSet};

use hyperbox_core::archive::{Choice, choice, with_choice};
use hyperbox_core::contract::model::{AccountId, Folder, FolderId, MessageBody, MessageMeta};
use hyperbox_core::contract::source::{Action, SyncCursor};
use hyperbox_core::contract::store::Store;
use hyperbox_core::contract::{BoxFuture, Error, Result};
use hyperbox_core::folder_path::Paths;
use hyperbox_core::new_folder::Change;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::Event;
use crate::db::State;
use crate::folder_moves::{self, FolderMove};
use crate::jobs::Job;
use crate::label_deletes::Label;
use crate::new_folders::as_remote;
use crate::queue::{Db as _, Queue, json, parse};

pub(crate) const SCHEMA: &str = "ALTER TABLE folder_renames ADD COLUMN plan TEXT;";

/// An old id and the new one.
pub type Pair = (String, String);

/// The side of the source: only it reads its cursor and the ids of its mail.
pub trait FolderPaths: Send + Sync {
    /// Asks the server which of the `stored` Folders it has on their new path. `folder` and
    /// `change` are the ones of the request
    /// ([`MailSource`](hyperbox_core::contract::source::MailSource)).
    fn moved<'a>(
        &'a self,
        stored: &'a [String],
        folder: &'a str,
        change: Change<'a>,
    ) -> BoxFuture<'a, Result<Vec<Pair>>>;
    /// The `messages` that get a new id. All `folders` change at once.
    fn messages(&self, messages: &[String], folders: &[Pair]) -> Vec<Pair>;
    /// The cursor that goes on from the same marks. One that the source cannot read stays: the next
    /// sync says so.
    fn cursor(&self, cursor: SyncCursor, folders: &[Pair]) -> SyncCursor;
    /// The new ids are saved: what the source knows of its mail in memory gets them too.
    fn saved<'a>(&'a self, folders: &'a [Pair]) -> BoxFuture<'a, ()>;
}

/// What the store still has to do.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub folders: Vec<(FolderId, String, String)>,
    pub messages: Vec<Pair>,
    /// The cursor of the store. `None`: it has none, or it stays.
    pub cursor: Option<SyncCursor>,
    /// The new id of the Folder that the person chose for Archive.
    pub archive: Option<String>,
    /// The Folder with its new name.
    pub named: Option<(FolderId, String)>,
    /// The server has nothing left to do: the row goes.
    pub ends: bool,
}

/// How far the rename or the move is, for [`plan`].
#[derive(Default)]
pub(crate) struct Progress {
    pub moved: Vec<Pair>,
    pub named: Option<(FolderId, String)>,
    pub ends: bool,
    /// The move that the server did.
    pub arrived: Option<FolderMove>,
}

impl Plan {
    fn folder_ids(&self) -> Vec<Pair> {
        let pair = |(_, old, new): &(FolderId, String, String)| (old.clone(), new.clone());
        self.folders.iter().map(pair).collect()
    }

    /// The store has the new ids. It takes all of them or none, and a second time would take an
    /// exchange back.
    fn is_done(&self, folders: &[Folder]) -> bool {
        self.folders
            .iter()
            .all(|(id, _, new)| !folders.iter().any(|f| f.id == *id && f.remote_id != *new))
    }

    /// Safe to do again after a stop. `true`: the record of the Account changed.
    fn apply(&self, store: &mut dyn Store, account: AccountId) -> Result<bool> {
        if !self.is_done(&store.folders(account)?) {
            let folders = self.folder_ids();
            store.rename_ids(account, &folders, &self.messages, self.cursor.as_ref())?;
        }
        if let Some((id, name)) = &self.named {
            let mut folders = store.folders(account)?;
            if let Some(folder) = folders.iter_mut().find(|f| f.id == *id) {
                folder.name.clone_from(name);
                store.set_folders(account, &as_remote(&folders))?;
            }
        }
        let Some(archive) = &self.archive else {
            return Ok(false);
        };
        let folders = store.folders(account)?;
        let Some(folder) = folders.iter().find(|f| f.remote_id == *archive) else {
            return Ok(false);
        };
        let choice = Choice {
            id: archive.clone(),
            name: Paths::new(&folders).of(folder),
        };
        let mut record = crate::local::account(store, account)?;
        record.settings = with_choice(&record.settings, Some(&choice));
        store.update_account(&record)?;
        Ok(true)
    }
}

/// `moved`, and each Folder that has one of the new ids already with the old one in exchange.
fn exchange(stored: &[Folder], moved: Vec<Pair>) -> Vec<(FolderId, String, String)> {
    let leaves: HashSet<String> = moved.iter().map(|(old, _)| old.clone()).collect();
    let mut all = Vec::new();
    let mut add = |old: &str, new: &str| {
        if let Some(f) = stored.iter().find(|f| f.remote_id == old) {
            all.push((f.id, old.to_owned(), new.to_owned()));
        }
    };
    for (old, new) in &moved {
        add(old, new);
        if !leaves.contains(new) {
            add(new, old);
        }
    }
    all
}

/// Step 2. Gives the pairs of the Folders.
pub(crate) fn plan(
    s: &mut State,
    account: AccountId,
    paths: &dyn FolderPaths,
    progress: Progress,
) -> Result<Vec<Pair>> {
    // The journal of the local changes names old ids: it must be empty.
    s.queue.recover_edit(s.store.as_mut())?;
    let mut plan = Plan {
        folders: exchange(&s.store.folders(account)?, progress.moved),
        named: progress.named,
        ends: progress.ends,
        ..Plan::default()
    };
    let folders = plan.folder_ids();
    if folders.is_empty() {
        match &progress.arrived {
            Some(sent) => folder_moves::arrive(&s.queue, account, sent).map(drop)?,
            None => s.queue.save_rename_plan(account, &plan)?,
        }
        return Ok(folders);
    }
    let settings = crate::local::account(s.store.as_ref(), account)?.settings;
    let chosen = choice(&settings).map(|c| c.id);
    plan.archive = folders
        .iter()
        .find(|(old, _)| Some(old) == chosen.as_ref())
        .map(|(_, new)| new.clone());
    let new_cursor = |cursor: SyncCursor| paths.cursor(cursor, &folders);
    plan.messages = paths.messages(&s.store.remote_ids(account)?, &folders);
    plan.cursor = s.store.cursor(account)?.map(new_cursor);
    let full = s.queue.full_sync(account)?.flatten().map(new_cursor);
    let ids = paths.messages(&s.queue.message_ids(account)?, &folders);

    let tx = s.queue.conn.unchecked_transaction().db()?;
    if let Some(sent) = &progress.arrived {
        // Before the new ids: `sent` has the old ones.
        folder_moves::arrive(&s.queue, account, sent)?;
    }
    rename_ids(&tx, account, &ids, &folders)?;
    if let Some(cursor) = full {
        tx.execute(
            "UPDATE full_sync SET cursor = ? WHERE account = ?",
            params![cursor.0, account.0],
        )
        .db()?;
    }
    save_plan(&tx, account, &plan)?;
    tx.commit().db()?;
    s.queue.renames_pending = true;
    Ok(folders)
}

/// The columns with the id of a Message, and whether two rows can have the same one.
const MESSAGES: [(&str, &str, bool); 15] = [
    ("actions", "remote_id", false),
    ("finished", "remote_id", false),
    // Its trigger writes `draft_locations`, so it comes first.
    ("draft_mirrors", "location", false),
    ("draft_locations", "location", true),
    ("draft_imports", "remote", true),
    ("draft_retirements", "remote", true),
    ("deletes", "remote_id", true),
    ("action_bases", "remote_id", true),
    ("action_reconcile", "remote_id", true),
    ("folder_change_items", "remote_id", true),
    ("seen", "remote_id", true),
    ("departed", "remote_id", true),
    ("gmail_copies", "copy", true),
    ("move_plan", "old", true),
    ("label_delete_emails", "remote_id", true),
];

/// The columns with the id of a Folder.
const FOLDERS: [(&str, &str, bool); 7] = [
    ("deletes", "place", false),
    ("hidden_changes", "remote_id", false),
    ("folder_moves", "remote_id", true),
    ("folder_moves", "old_parent", false),
    ("folder_moves", "parent", false),
    ("folder_moves", "back", false),
    ("label_delete_emails", "label", true),
];

/// The plan of a rename goes into its row, and the one of a move makes the row.
fn save_plan(conn: &Connection, account: AccountId, plan: &Plan) -> Result<()> {
    conn.execute(
        "INSERT INTO folder_renames (account, remote_id, name, plan) VALUES (?, '', '', ?)
         ON CONFLICT (account) DO UPDATE SET plan = excluded.plan",
        params![account.0, json(plan)?],
    )
    .db()
    .map(drop)
}

impl Queue {
    /// Each id of a Message that this file names, also of one that the store does not have.
    fn message_ids(&self, account: AccountId) -> Result<Vec<String>> {
        let named = MESSAGES.map(|(table, column, _)| {
            format!("SELECT {column} FROM {table} WHERE account = ?1 AND {column} IS NOT NULL")
        });
        let sql = format!(
            "{} UNION SELECT substr(mail, 8) FROM invitation_mails
             WHERE account = ?1 AND mail LIKE 'remote:%'",
            named.join(" UNION ")
        );
        let mut read = self.conn.prepare_cached(&sql).db()?;
        let ids = read.query_map([account.0], |r| r.get(0)).db()?;
        ids.collect::<rusqlite::Result<_>>().db()
    }

    /// A plan that changes no id.
    fn save_rename_plan(&mut self, account: AccountId, plan: &Plan) -> Result<()> {
        save_plan(&self.conn, account, plan)?;
        self.renames_pending = true;
        Ok(())
    }

    /// Does the saved plans in the store. Gives what the app has to know.
    pub(crate) fn recover_renames(&mut self, store: &mut dyn Store) -> Result<Vec<Event>> {
        if !self.renames_pending {
            return Ok(Vec::new());
        }
        let mut events = Vec::new();
        for (account, plan) in self.rename_plans()? {
            let ends = match plan.apply(store, account) {
                Ok(record) => {
                    events.push(Event::ThreadsChanged { account });
                    events.extend(record.then_some(Event::AccountChanged { account }));
                    plan.ends
                }
                // The Account was removed.
                Err(Error::NotFound(_)) => true,
                Err(e) => return Err(e),
            };
            let sql = if ends {
                "DELETE FROM folder_renames WHERE account = ?"
            } else {
                "UPDATE folder_renames SET plan = NULL WHERE account = ?"
            };
            self.conn.execute(sql, [account.0]).db()?;
        }
        self.renames_pending = false;
        Ok(events)
    }

    fn rename_plans(&self) -> Result<Vec<(AccountId, Plan)>> {
        let rows: Vec<(i64, String)> = self
            .conn
            .prepare_cached("SELECT account, plan FROM folder_renames WHERE plan IS NOT NULL")
            .db()?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        let plan = |(account, plan): (i64, String)| Ok((AccountId(account), parse(&plan)?));
        rows.into_iter().map(plan).collect()
    }
}

/// Every id of the file in one transaction, with all changes at once: two rows can exchange ids.
fn rename_ids(
    tx: &Connection,
    account: AccountId,
    messages: &[Pair],
    folders: &[Pair],
) -> Result<()> {
    rename_in_json(tx, account, messages, folders)?;
    rename_invitations(tx, account, messages)?;
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS new_ids (old TEXT PRIMARY KEY, new TEXT NOT NULL)
         WITHOUT ROWID;",
    )
    .db()?;
    for (pairs, columns) in [(messages, &MESSAGES[..]), (folders, &FOLDERS[..])] {
        tx.execute("DELETE FROM new_ids", []).db()?;
        let mut add = tx
            .prepare_cached("INSERT OR REPLACE INTO new_ids VALUES (?, ?)")
            .db()?;
        for (old, new) in pairs {
            add.execute([old, new]).db()?;
        }
        for (table, column, unique) in columns {
            // A unique column takes the new ids with a mark first, when all old ones are still
            // there. No id starts with this character.
            let (mark, or) = if *unique {
                ("char(2) || ", "OR REPLACE")
            } else {
                ("", "")
            };
            tx.execute(
                &format!(
                    "UPDATE {or} {table} SET {column} =
                         (SELECT {mark}new_ids.new FROM new_ids
                          WHERE new_ids.old = {table}.{column})
                     WHERE account = ? AND {column} IN (SELECT old FROM new_ids)"
                ),
                [account.0],
            )
            .db()?;
            if *unique {
                tx.execute(
                    &format!(
                        "UPDATE {or} {table} SET {column} = substr({column}, 2)
                         WHERE account = ? AND substr({column}, 1, 1) = char(2)"
                    ),
                    [account.0],
                )
                .db()?;
            }
        }
    }
    tx.execute("DELETE FROM new_ids", []).db()?;
    Ok(())
}

/// An invitation without a Message-ID has the id of its Message, in a unique column.
fn rename_invitations(tx: &Connection, account: AccountId, messages: &[Pair]) -> Result<()> {
    let mut save = tx
        .prepare("UPDATE OR REPLACE invitation_mails SET mail = ? WHERE account = ? AND mail = ?")
        .db()?;
    for (old, new) in messages {
        let old = crate::invitations::key(None, old);
        save.execute(params![format!("\u{2}{new}"), account.0, old])
            .db()?;
    }
    for (_, new) in messages {
        let key = crate::invitations::key(None, new);
        save.execute(params![key, account.0, format!("\u{2}{new}")])
            .db()?;
    }
    Ok(())
}

/// The jobs, the finished changes, the emails that a permanent delete keeps, and the lists of
/// Folders of a move to another backend and of a delete for good.
fn rename_in_json(
    tx: &Connection,
    account: AccountId,
    messages: &[Pair],
    folders: &[Pair],
) -> Result<()> {
    let by_old = |pairs: &[Pair]| -> HashMap<String, String> { pairs.iter().cloned().collect() };
    let (messages, folders) = (by_old(messages), by_old(folders));
    let message = |id: &mut String| replace(id, &messages);
    let folder = |id: &mut String| replace(id, &folders);
    let action = |action: &mut Action| match action {
        Action::Move {
            remote_id,
            add,
            remove,
        } => {
            message(remote_id);
            add.iter_mut().chain(remove).for_each(folder);
        }
        Action::SetFlags { remote_id, .. }
        | Action::Trash { remote_id }
        | Action::Delete { remote_id } => message(remote_id),
    };
    edit(
        tx,
        account,
        "actions",
        "id",
        "job",
        |job: &mut Job| match job {
            Job::Apply(a) => action(a),
            Job::Append { folder: to, .. } => folder(to),
            Job::Moved { folder: to, .. } => {
                if let Some(to) = to {
                    folder(to);
                }
            }
        },
    )?;
    edit(tx, account, "finished", "id", "action", action)?;
    edit(
        tx,
        account,
        "deletes",
        "rowid",
        "message",
        |kept: &mut (MessageMeta, MessageBody)| message(&mut kept.0.remote_id),
    )?;
    let list = |list: &mut Vec<String>| list.iter_mut().for_each(folder);
    edit(tx, account, "move_plan", "old", "folders", list)?;
    edit(tx, account, "folder_removals", "id", "folders", list)?;
    let labels = |labels: &mut Vec<Label>| {
        for Label { folder: label, .. } in labels {
            folder(&mut label.remote_id);
            label.parent.iter_mut().for_each(folder);
        }
    };
    edit(tx, account, "label_deletes", "id", "labels", labels)
}

fn replace(id: &mut String, new: &HashMap<String, String>) {
    if let Some(new) = new.get(id) {
        id.clone_from(new);
    }
}

/// Changes the JSON in `column` of each row. A value that this version cannot read stays.
fn edit<T: serde::de::DeserializeOwned + Serialize>(
    tx: &Connection,
    account: AccountId,
    table: &str,
    key: &str,
    column: &str,
    change: impl Fn(&mut T),
) -> Result<()> {
    let sql =
        format!("SELECT {key}, {column} FROM {table} WHERE account = ? AND {column} NOT NULL");
    let rows: Vec<(rusqlite::types::Value, String)> = tx
        .prepare(&sql)
        .db()?
        .query_map([account.0], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let sql = format!("UPDATE {table} SET {column} = ? WHERE account = ? AND {key} = ?");
    let mut save = tx.prepare(&sql).db()?;
    for (key, text) in rows {
        let Ok(mut value) = parse::<T>(&text) else {
            log::warn!("account {}: a row of {table} cannot be read", account.0);
            continue;
        };
        change(&mut value);
        let new = json(&value)?;
        if new != text {
            save.execute(params![new, account.0, key]).db()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
