//! The queue and the mail store have separate transactions. Journal the local projection
//! first, then commit its remote job only after the projection is durable. On rejection,
//! reconstruct that projection from the last known server values and the surviving jobs.
//! A change of many Messages takes the same three steps, one transaction each (the second is
//! one for each Account).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use hyperbox_core::contract::model::{AccountId, Flags, FolderId, MailBackend, MessageMeta};
use hyperbox_core::contract::source::Action;
use hyperbox_core::contract::store::{Edit, Store};
use hyperbox_core::contract::{Error, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::delta::{self, Places};
use crate::finished;
use crate::jobs::{self, Job, Marker, Queued, Target};
use crate::local::Mailbox;
use crate::progress::Ended;
use crate::queue::{Db, Queue, json, parse};

pub const SCHEMA: &str = "
CREATE TABLE action_edits (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    account INTEGER NOT NULL, remote_id TEXT NOT NULL, edit TEXT NOT NULL
);
CREATE TABLE action_bases (
    account INTEGER NOT NULL, remote_id TEXT NOT NULL, flags TEXT, folders TEXT,
    PRIMARY KEY (account, remote_id)
) WITHOUT ROWID;
-- Pre-upgrade jobs have no trustworthy local before-image.
INSERT INTO action_bases(account,remote_id)
SELECT DISTINCT account,remote_id FROM actions WHERE remote_id IS NOT NULL;
CREATE TABLE action_reconcile (
    account INTEGER NOT NULL, remote_id TEXT NOT NULL, kind TEXT NOT NULL, scanned INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account,remote_id,kind)
) WITHOUT ROWID;
";

/// Before version 18 the journal held one row (`CHECK (id = 1)`). An open row stays.
pub const SCHEMA_18: &str = "
CREATE TABLE action_edits_18 (
    id INTEGER PRIMARY KEY,
    account INTEGER NOT NULL, remote_id TEXT NOT NULL, edit TEXT NOT NULL
);
INSERT INTO action_edits_18 SELECT id, account, remote_id, edit FROM action_edits;
DROP TABLE action_edits;
ALTER TABLE action_edits_18 RENAME TO action_edits;
";

#[derive(Serialize, Deserialize)]
pub enum Projection {
    Flags(Flags),
    Folders(Vec<FolderId>),
    Moved(AfterMove),
    /// The store does not have the Message.
    Absent,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum AfterMove {
    Rename {
        new: String,
        target: Option<(Flags, Vec<FolderId>)>,
    },
    Hold {
        header: Option<String>,
        folder: Option<String>,
    },
    /// The server has no such Message any more (a permanent delete).
    Gone,
}

pub enum Resolution {
    Accepted(Option<AfterMove>),
    /// The local change goes back. `gone`: the server refused it because it has no such Message any
    /// more.
    Rejected {
        gone: bool,
    },
}

impl Resolution {
    /// What the large change of the job counts.
    pub(crate) fn ended(&self) -> Ended {
        match self {
            Self::Accepted(_) | Self::Rejected { gone: true } => Ended::Done,
            Self::Rejected { gone: false } => Ended::Refused,
        }
    }
}

/// A server answer that gave the Message a new identity, in the store.
fn write_move(
    store: &mut dyn Store,
    account: AccountId,
    remote: &str,
    moved: &AfterMove,
) -> Result<()> {
    let AfterMove::Rename { new, target } = moved else {
        return Ok(());
    };
    match store.rename_message(account, remote, new) {
        Ok(()) | Err(Error::NotFound(_)) => {}
        Err(e) => return Err(e),
    }
    let Some((flags, folders)) = target else {
        return Ok(());
    };
    let edit = Edit {
        remote_id: new.clone(),
        flags: Some(*flags),
        folders: Some(folders.clone()),
    };
    match store.apply_edits(account, &[edit]) {
        Ok(()) | Err(Error::NotFound(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// The local write is repeated safely. Publishing the merged job and removing the intent
/// share one transaction, including when the merge cancels an earlier move.
#[derive(Serialize, Deserialize)]
pub struct Intent {
    projection: Projection,
    submit: Option<Submit>,
    #[serde(default)]
    after_send: bool,
}

#[derive(Serialize, Deserialize)]
struct Submit {
    header: Option<String>,
    action: Action,
    /// The large change that it belongs to ([`crate::progress`], which reads this name).
    #[serde(default)]
    change: Option<i64>,
    /// What the server has now. `None`: the store does not have the Message, and `folders` are the
    /// ones that Hyperbox knows of.
    flags: Option<Flags>,
    folders: Vec<FolderId>,
}

impl Submit {
    /// The known Folders of a Message that the store does not have, with the ones that an earlier
    /// change of it knew.
    fn known_folders(&self, conn: &Connection, account: AccountId, remote: &str) -> Result<String> {
        let base: Option<Option<String>> = conn
            .prepare_cached("SELECT folders FROM action_bases WHERE account = ? AND remote_id = ?")
            .db()?
            .query_row(params![account.0, remote], |r| r.get(0))
            .optional()
            .db()?;
        let mut folders: Vec<FolderId> = base
            .flatten()
            .map(|text| parse(&text))
            .transpose()?
            .unwrap_or_default();
        folders.retain(|f| !self.folders.contains(f));
        folders.extend(&self.folders);
        json(&folders)
    }

    fn add(self, conn: &Connection, account: AccountId, remote_id: String) -> Result<()> {
        if self.flags.is_none() {
            // Flags in the base: a page brought the Message since, with all its Folders.
            conn.prepare_cached(
                "INSERT INTO action_bases VALUES (?, ?, NULL, ?)
                 ON CONFLICT (account, remote_id) DO UPDATE SET folders = excluded.folders
                 WHERE flags IS NULL",
            )
            .db()?
            .execute(params![
                account.0,
                remote_id,
                self.known_folders(conn, account, &remote_id)?
            ])
            .db()?;
        }
        conn.prepare_cached("INSERT OR IGNORE INTO action_bases VALUES (?, ?, ?, ?)")
            .db()?
            .execute(params![
                account.0,
                remote_id,
                self.flags.map(|flags| json(&flags)).transpose()?,
                json(&self.folders)?
            ])
            .db()?;
        let target = Target {
            remote_id,
            header: self.header,
            change: self.change,
        };
        jobs::add_action(conn, account, &target, self.action)?;
        prune(conn, account, &target.remote_id)
    }
}

/// Repeats a write that was cut off. A Message or a Folder that is gone since then does not stop
/// the others.
fn rewrite(store: &mut dyn Store, account: AccountId, mut edits: Vec<Edit>) -> Result<()> {
    let ids: Vec<String> = edits.iter().map(|e| e.remote_id.clone()).collect();
    let stored: HashSet<String> = store
        .existing_remote_ids(account, &ids)?
        .into_iter()
        .collect();
    edits.retain(|e| stored.contains(&e.remote_id));
    match store.apply_edits(account, &edits) {
        Err(Error::NotFound(_)) => {}
        done => return done,
    }
    for edit in edits {
        match store.apply_edits(account, &[edit]) {
            Ok(()) | Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Intent {
    pub fn new(meta: &MessageMeta, action: Action, projection: Projection) -> Self {
        Self {
            projection,
            after_send: false,
            submit: Some(Submit {
                header: meta.message_id.clone(),
                action,
                change: None,
                flags: Some(meta.flags),
                folders: meta.folders.clone(),
            }),
        }
    }

    /// A change of the flags of a Message that has this `state` now.
    pub fn flags(
        action: Action,
        to: Flags,
        header: Option<String>,
        state: (Flags, Vec<FolderId>),
    ) -> Self {
        Self {
            projection: Projection::Flags(to),
            after_send: false,
            submit: Some(Submit {
                header,
                action,
                change: None,
                flags: Some(state.0),
                folders: state.1,
            }),
        }
    }

    /// The same change of a Message that the store does not have. `on_server`: its Folders there,
    /// as far as Hyperbox knows, without the changes that wait.
    pub fn absent(mut self, on_server: Vec<FolderId>) -> Self {
        self.projection = Projection::Absent;
        if let Some(submit) = &mut self.submit {
            submit.flags = None;
            submit.folders = on_server;
        }
        self
    }

    /// A change that only the server makes, of a Message that the store does not have.
    pub fn of_server(action: Action, folders: Vec<FolderId>) -> Self {
        Self {
            projection: Projection::Absent,
            after_send: false,
            submit: Some(Submit {
                header: None,
                action,
                change: None,
                flags: None,
                folders,
            }),
        }
    }

    /// It is a part of this large change.
    pub fn of_change(mut self, change: i64) -> Self {
        if let Some(submit) = &mut self.submit {
            submit.change = Some(change);
        }
        self
    }

    pub fn after_send(mut self) -> Self {
        self.after_send = true;
        self
    }

    /// Adds it to the journal.
    pub fn prepare(&self, conn: &Connection, account: AccountId, remote: &str) -> Result<()> {
        conn.prepare_cached("INSERT INTO action_edits (account, remote_id, edit) VALUES (?, ?, ?)")
            .db()?
            .execute(params![account.0, remote, json(self)?])
            .db()
            .map(drop)
    }

    /// Its change of the Message in the store. `None` when it gives the Message a new identity, and
    /// when the store does not have it.
    fn edit(&self, remote: &str) -> Option<Edit> {
        let (flags, folders) = match &self.projection {
            Projection::Flags(flags) => (Some(*flags), None),
            Projection::Folders(folders) => (None, Some(folders.clone())),
            Projection::Moved(_) | Projection::Absent => return None,
        };
        Some(Edit {
            remote_id: remote.to_owned(),
            flags,
            folders,
        })
    }
}

/// What the journal (`action_edits`) holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Journal {
    Empty,
    /// Changes that the store has. Their jobs are not in the queue yet.
    Written,
    /// Perhaps changes that the store does not have: after a start, or a stop in the middle.
    Unwritten,
}

struct Row {
    id: i64,
    account: AccountId,
    remote: String,
    intent: Intent,
}

/// The first rows of the journal, in their order.
fn rows(conn: &Connection, limit: usize) -> Result<Vec<Row>> {
    let mut stmt = conn
        .prepare_cached("SELECT id, account, remote_id, edit FROM action_edits ORDER BY id LIMIT ?")
        .db()?;
    let mut found = stmt
        .query([i64::try_from(limit).unwrap_or(i64::MAX)])
        .db()?;
    let mut rows = Vec::new();
    while let Some(r) = found.next().db()? {
        rows.push(Row {
            id: r.get(0).db()?,
            account: AccountId(r.get(1).db()?),
            remote: r.get(2).db()?,
            intent: parse(&r.get::<_, String>(3).db()?)?,
        });
    }
    Ok(rows)
}

impl Queue {
    /// Changes one Message, and queues its job.
    pub fn edit(
        &mut self,
        store: &mut dyn Store,
        meta: &MessageMeta,
        action: Action,
        projection: Projection,
    ) -> Result<()> {
        let intent = Intent::new(meta, action, projection);
        self.edit_one(store, meta.account, meta.remote_id.clone(), intent)
    }

    /// [`Self::edit`] with its intent.
    pub fn edit_one(
        &mut self,
        store: &mut dyn Store,
        account: AccountId,
        remote_id: String,
        intent: Intent,
    ) -> Result<()> {
        let edits = BTreeMap::from([(account, vec![(remote_id, intent)])]);
        let (_, refused) = self.write_edits(store, edits)?;
        self.publish_edits(usize::MAX)?;
        refused.map_or(Ok(()), Err)
    }

    /// Changes many Messages in the store, the ones of each Account in one write. Their jobs are
    /// in the journal until [`Self::publish_edits`]. When the store refuses an Account, its
    /// earlier jobs stay as they were, the Accounts before it keep their change, and the ones
    /// after it do not change. Returns the Accounts that changed, and the refusal.
    pub fn write_edits(
        &mut self,
        store: &mut dyn Store,
        edits: BTreeMap<AccountId, Vec<(String, Intent)>>,
    ) -> Result<(Vec<AccountId>, Option<Error>)> {
        self.recover_edit(store)?;
        if edits.is_empty() {
            return Ok((Vec::new(), None));
        }
        let tx = self.conn.transaction().db()?;
        for (account, edits) in &edits {
            for (remote, intent) in edits {
                intent.prepare(&tx, *account, remote)?;
            }
        }
        tx.commit().db()?;
        self.journal = Journal::Unwritten;

        let mut accounts = Vec::new();
        let mut refused = None;
        for (account, edits) in edits {
            if refused.is_none() {
                let edits = edits.iter().filter_map(|(remote, i)| i.edit(remote));
                match store.apply_edits(account, &edits.collect::<Vec<_>>()) {
                    Ok(()) => accounts.push(account),
                    Err(error) => refused = Some(error),
                }
            }
        }
        if refused.is_some() {
            self.conn
                .execute(
                    "DELETE FROM action_edits
                     WHERE account NOT IN (SELECT value FROM json_each(?))",
                    [json(&accounts)?],
                )
                .db()?;
        }
        self.journal = Journal::Written;
        Ok((accounts, refused))
    }

    /// Finishes the changes that were cut off. Returns the Accounts whose mail changed.
    pub fn recover_edit(&mut self, store: &mut dyn Store) -> Result<Vec<AccountId>> {
        let changed = match self.journal {
            Journal::Empty => return Ok(Vec::new()),
            Journal::Written => Vec::new(),
            Journal::Unwritten => self.repeat_writes(store)?,
        };
        self.journal = Journal::Written;
        self.publish_edits(usize::MAX)?;
        Ok(changed)
    }

    /// Whether the store has every local change: only jobs can wait in the journal.
    pub fn store_is_whole(&self) -> bool {
        self.journal != Journal::Unwritten && !self.deletes_pending && !self.renames_pending
    }

    /// Writes the whole journal into the store again, and finishes the moves of it.
    fn repeat_writes(&mut self, store: &mut dyn Store) -> Result<Vec<AccountId>> {
        let mut changed = BTreeSet::new();
        let mut edits: BTreeMap<AccountId, Vec<Edit>> = BTreeMap::new();
        let mut moves = Vec::new();
        for row in rows(&self.conn, usize::MAX)? {
            let Row {
                account,
                remote,
                intent,
                ..
            } = row;
            match (intent.edit(&remote), intent.projection) {
                (Some(edit), _) if intent.after_send => {
                    // SMTP has committed the reply. The answered job must reach the provider
                    // even when the local flag write fails. A restart retries only this job.
                    match rewrite(store, account, vec![edit]) {
                        Ok(()) => drop(changed.insert(account)),
                        Err(e) => log::warn!("account {}: answered flag: {e}", account.0),
                    }
                }
                (Some(edit), _) => edits.entry(account).or_default().push(edit),
                (None, Projection::Moved(moved)) => {
                    write_move(store, account, &remote, &moved)?;
                    moves.push((account, remote, moved));
                    changed.insert(account);
                }
                (None, _) => {}
            }
        }
        self.end_moves(moves)?;
        for (account, edits) in edits {
            rewrite(store, account, edits)?;
            changed.insert(account);
        }
        Ok(changed.into_iter().collect())
    }

    /// The later jobs of Messages that the server moved, in one transaction: the store has the
    /// moves.
    fn end_moves(&mut self, moves: Vec<(AccountId, String, AfterMove)>) -> Result<()> {
        if moves.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction().db()?;
        let mut deletes = false;
        for (account, remote, moved) in moves {
            match moved {
                AfterMove::Rename { new, .. } => {
                    deletes |= jobs::rename_jobs(&tx, account, &remote, &new)?;
                }
                AfterMove::Hold { header, folder } => {
                    jobs::hold_jobs(&tx, account, &remote, header.as_deref(), folder)?;
                    clear(&tx, account, &remote)?;
                    deletes = true;
                }
                AfterMove::Gone => {}
            }
        }
        tx.commit().db()?;
        self.deletes_pending |= deletes;
        Ok(())
    }

    /// A page shows each held Message of these markers under a new id, before the end of a sync
    /// decides. The store and the held jobs take the new ids, with the same steps as for a move
    /// whose new id the server gave. The jobs stay held.
    pub fn found_held(
        &mut self,
        store: &mut dyn Store,
        account: AccountId,
        found: Vec<(Marker, String)>,
    ) -> Result<()> {
        if found.is_empty() {
            return Ok(());
        }
        self.recover_edit(store)?;
        let tx = self.conn.transaction().db()?;
        for (marker, new) in found {
            jobs::mark_found(&tx, &marker)?;
            Intent {
                projection: Projection::Moved(AfterMove::Rename { new, target: None }),
                submit: None,
                after_send: false,
            }
            .prepare(&tx, account, &marker.remote_id)?;
        }
        tx.commit().db()?;
        self.journal = Journal::Unwritten;
        self.recover_edit(store).map(drop)
    }

    /// Adds the jobs of at most `limit` rows of the journal and clears these rows, in one
    /// transaction. The store has their changes. Returns whether more rows wait.
    pub fn publish_edits(&mut self, limit: usize) -> Result<bool> {
        if self.journal != Journal::Written {
            return Ok(false);
        }
        let tx = self.conn.transaction().db()?;
        let open = rows(&tx, limit)?;
        let more = open.len() == limit;
        for row in open {
            tx.prepare_cached("DELETE FROM action_edits WHERE id = ?")
                .db()?
                .execute([row.id])
                .db()?;
            if let Some(submit) = row.intent.submit {
                submit.add(&tx, row.account, row.remote)?;
            }
        }
        tx.commit().db()?;
        if !more {
            self.journal = Journal::Empty;
        }
        Ok(more)
    }

    pub fn rechecks(&self, account: AccountId) -> Result<Vec<String>> {
        self.conn
            .prepare_cached("SELECT DISTINCT remote_id FROM action_reconcile WHERE account = ?")
            .db()?
            .query_map([account.0], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
    }

    /// Those of these Messages that [`Self::rechecks`] has.
    pub fn rechecks_of(
        &self,
        account: AccountId,
        remotes: &[impl Serialize],
    ) -> Result<HashSet<String>> {
        self.conn
            .prepare_cached(
                "SELECT DISTINCT remote_id FROM action_reconcile
                 WHERE account = ? AND remote_id IN (SELECT value FROM json_each(?))",
            )
            .db()?
            .query_map(params![account.0, json(&remotes)?], |r| r.get(0))
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()
    }

    pub fn observed(&self, account: AccountId, remote: &str, kind: Option<&str>) -> Result<()> {
        self.conn
            .execute(
                "DELETE FROM action_reconcile WHERE account = ?1 AND remote_id = ?2
            AND (?3 IS NULL OR kind = ?3)",
                params![account.0, remote, kind],
            )
            .db()?;
        prune(&self.conn, account, remote)
    }

    /// Whether [`Self::start_reconciliation`] starts a full sync, unless a recheck answers first.
    pub fn needs_reconciliation(&self, account: AccountId) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM action_reconcile
            WHERE account = ? AND scanned = 0)",
                [account.0],
                |r| r.get(0),
            )
            .db()
    }

    /// A provider may have lost the old UID. Reconcile its normal window once and keep
    /// the exact ID until a trustworthy update also covers older cached mail.
    pub fn start_reconciliation(&mut self, account: AccountId) -> Result<()> {
        if self.needs_reconciliation(account)? {
            self.begin_full_sync(account)?;
            self.conn
                .execute(
                    "UPDATE action_reconcile SET scanned = 1 WHERE account = ?",
                    [account.0],
                )
                .db()?;
        }
        Ok(())
    }

    /// Keep the unmodified provider values underneath the optimistic overlay.
    pub fn observe_flags(&self, account: AccountId, remote: &str, flags: Flags) -> Result<()> {
        self.conn
            .execute(
                "UPDATE action_bases SET flags = ? WHERE account = ? AND remote_id = ?",
                params![json(&flags)?, account.0, remote],
            )
            .db()?;
        Ok(())
    }

    /// The whole state of a Message that a page brought, also when the store did not have it.
    pub fn observe(
        &self,
        account: AccountId,
        remote: &str,
        flags: Flags,
        folders: &[FolderId],
    ) -> Result<()> {
        self.conn
            .prepare_cached("INSERT OR REPLACE INTO action_bases VALUES (?, ?, ?, ?)")
            .db()?
            .execute(params![account.0, remote, json(&flags)?, json(&folders)?])
            .db()
            .map(drop)
    }

    pub fn observe_folders(
        &self,
        account: AccountId,
        remote: &str,
        folders: &[FolderId],
    ) -> Result<()> {
        self.conn
            .execute(
                "UPDATE action_bases SET folders = ? WHERE account = ? AND remote_id = ?",
                params![json(&folders)?, account.0, remote],
            )
            .db()?;
        Ok(())
    }

    /// The server's flags under the waiting changes of a Message, as [`Self::base_folders`].
    pub fn base_flags(&self, account: AccountId, remote: &str) -> Result<Option<Flags>> {
        let flags: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT flags FROM action_bases WHERE account = ? AND remote_id = ?",
                params![account.0, remote],
                |r| r.get(0),
            )
            .optional()
            .db()?;
        flags.flatten().map(|f| parse(&f)).transpose()
    }

    /// The server's Folders under the waiting changes of a Message. `None`: no change waits,
    /// or the base has no Folders.
    pub fn base_folders(&self, account: AccountId, remote: &str) -> Result<Option<Vec<FolderId>>> {
        let folders: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT folders FROM action_bases WHERE account = ? AND remote_id = ?",
                params![account.0, remote],
                |r| r.get(0),
            )
            .optional()
            .db()?;
        folders.flatten().map(|f| parse(&f)).transpose()
    }

    /// The end of one job. On success advance the base by this job. On failure remove this job and
    /// journal the recalculated local value before writing it to the store. Returns whether a sync
    /// has to ask the server for the Message ([`Self::rechecks`]).
    pub fn settle_action(
        &mut self,
        store: &mut dyn Store,
        account: AccountId,
        job: &Queued,
        resolution: Resolution,
    ) -> Result<bool> {
        let ended = vec![(job, resolution)];
        if let Job::Apply(Action::Delete { .. }) = &job.job {
            return Ok(self.settle_deletes(store, account, ended)?.0);
        }
        self.settle_actions(store, account, ended)
    }

    /// [`Self::settle_action`] for jobs of different Messages, in one transaction. Permanent
    /// deletes end in [`Self::settle_deletes`].
    pub fn settle_actions(
        &mut self,
        store: &mut dyn Store,
        account: AccountId,
        ended: Vec<(&Queued, Resolution)>,
    ) -> Result<bool> {
        let mut ask = false;
        let mut journaled = false;
        let tx = self.conn.transaction().db()?;
        let mut settling = Settling {
            conn: &tx,
            store,
            account,
            places: None,
            copies: None,
        };
        for (job, resolution) in ended {
            let (asks, writes) = settling.settle(job, resolution)?;
            ask |= asks;
            journaled |= writes;
        }
        tx.commit().db()?;
        if journaled {
            self.journal = Journal::Unwritten;
            self.recover_edit(store)?;
        }
        Ok(ask)
    }
}

/// The ends of some jobs in one transaction of the queue file. What the store says of the Account
/// is read once.
struct Settling<'a> {
    conn: &'a Connection,
    store: &'a dyn Store,
    account: AccountId,
    places: Option<Places>,
    copies: Option<bool>,
}

impl Settling<'_> {
    /// Returns whether a sync has to ask the server for the Message, and whether the journal has
    /// a change for the store.
    fn settle(&mut self, job: &Queued, resolution: Resolution) -> Result<(bool, bool)> {
        let (tx, account) = (self.conn, self.account);
        jobs::end(tx, job.id, resolution.ended())?;
        let Job::Apply(action) = &job.job else {
            return Ok((false, false));
        };
        let remote = match action {
            Action::SetFlags { remote_id, .. }
            | Action::Move { remote_id, .. }
            | Action::Trash { remote_id } => remote_id,
            Action::Delete { .. } => {
                return Err(Error::Storage("a permanent delete has its own end".into()));
            }
        };
        let accepted = matches!(resolution, Resolution::Accepted(_));
        let in_place = matches!(resolution, Resolution::Accepted(None));
        if in_place && !matches!(action, Action::SetFlags { .. }) {
            jobs::keep_in_full_sync(tx, account, remote)?;
        }
        let others = if accepted {
            vec![action.clone()]
        } else {
            jobs::message_actions(tx, account, &[remote])?
        };
        let base: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT flags, folders FROM action_bases WHERE account = ? AND remote_id = ?",
                params![account.0, remote],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .db()?;
        let (flags, folders) = base.unwrap_or_default();
        if accepted {
            let gone = matches!(resolution, Resolution::Accepted(Some(_)));
            self.note_finished(remote, action, gone, folders.as_deref())?;
        }
        let projection = match action {
            Action::SetFlags { .. } => flags
                .map(|v| Result::Ok(Projection::Flags(delta::flags_after(parse(&v)?, &others))))
                .transpose()?,
            _ => match &folders {
                None => None,
                Some(v) => {
                    let places = self.places()?;
                    let base = places.known(parse(v)?);
                    Some(Projection::Folders(delta::folders_after(
                        base, &others, places,
                    )))
                }
            },
        };
        // Folders without flags in the base: the store did not have the Message. While it does not,
        // nothing shows it, and no sync has to ask for it.
        let mut reconcile = !accepted
            && projection.is_none()
            && (folders.is_none() || self.store.message_state(account, remote)?.is_some());
        if accepted {
            match projection {
                Some(Projection::Flags(flags)) => {
                    tx.execute(
                        "UPDATE action_bases SET flags = ? WHERE account = ? AND remote_id = ?",
                        params![json(&flags)?, account.0, remote],
                    )
                    .db()?;
                }
                Some(Projection::Folders(after)) => {
                    let after = json(&after)?;
                    // A copy in a shared folder stays, but the store shows the Message only in
                    // the Trash. A sync that saw this copy before the answer does not name it
                    // again, so ask for it. The server knows the id: that needs no full sync.
                    if matches!(action, Action::Trash { .. })
                        && in_place
                        && folders.as_ref() != Some(&after)
                        && self.keeps_copies()?
                    {
                        reconcile = true;
                        tx.execute(
                            "INSERT OR IGNORE INTO action_reconcile(account,remote_id,kind,scanned)
                             VALUES (?, ?, 'folders', 1)",
                            params![account.0, remote],
                        )
                        .db()?;
                    }
                    tx.execute(
                        "UPDATE action_bases SET folders = ? WHERE account = ? AND remote_id = ?",
                        params![after, account.0, remote],
                    )
                    .db()?;
                }
                Some(Projection::Moved(_) | Projection::Absent) => {
                    unreachable!("only message state was projected")
                }
                None => {}
            }
        } else if let Some(projection) = projection {
            Intent {
                projection,
                submit: None,
                after_send: false,
            }
            .prepare(tx, account, remote)?;
        } else if reconcile {
            let kind = if matches!(action, Action::SetFlags { .. }) {
                "flags"
            } else {
                "folders"
            };
            tx.execute(
                "INSERT OR IGNORE INTO action_reconcile(account,remote_id,kind) VALUES (?, ?, ?)",
                params![account.0, remote, kind],
            )
            .db()?;
        }
        let remaps = matches!(resolution, Resolution::Accepted(Some(_)));
        if let Resolution::Accepted(Some(mut effect)) = resolution {
            if let AfterMove::Rename { new, target } = &mut effect
                && let Some((flags, folders)) = self.store.message_state(account, new)?
            {
                let new = new.as_str();
                // A folder read may have inserted the returned UID before COPYUID arrived.
                // Its provider state survives deduplication. Put edits for either UID on top.
                tx.execute(
                    "INSERT OR IGNORE INTO action_bases VALUES (?, ?, ?, ?)",
                    params![account.0, new, json(&flags)?, json(&folders)?],
                )
                .db()?;
                let (known_flags, known_folders): (Option<String>, Option<String>) = tx
                    .query_row(
                        "SELECT flags, folders FROM action_bases WHERE account=? AND remote_id=?",
                        params![account.0, new],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .db()?;
                let pending = jobs::message_actions(tx, account, &[remote, new])?;
                if !pending.is_empty() {
                    let base_flags = known_flags
                        .as_deref()
                        .map(parse)
                        .transpose()?
                        .unwrap_or(flags);
                    let base_folders = known_folders
                        .as_deref()
                        .map(parse)
                        .transpose()?
                        .unwrap_or(folders);
                    let places = self.places()?;
                    *target = Some((
                        delta::flags_after(base_flags, &pending),
                        delta::folders_after(base_folders, &pending, places),
                    ));
                }
            }
            Intent {
                projection: Projection::Moved(effect),
                submit: None,
                after_send: false,
            }
            .prepare(tx, account, remote)?;
        }
        prune(tx, account, remote)?;
        Ok((reconcile, !accepted || remaps))
    }

    /// Keeps the change for the answers that were asked for before now (`crate::finished`).
    /// `before`: the Folders of the Message without it.
    fn note_finished(
        &mut self,
        remote: &str,
        action: &Action,
        gone: bool,
        before: Option<&str>,
    ) -> Result<()> {
        let mut touched: Vec<FolderId> = match before {
            Some(folders) => parse(folders)?,
            None => {
                let state = self.store.message_state(self.account, remote)?;
                state.map(|(_, folders)| folders).unwrap_or_default()
            }
        };
        if !matches!(action, Action::SetFlags { .. }) {
            let after = delta::folders_after(
                touched.clone(),
                std::slice::from_ref(action),
                self.places()?,
            );
            touched.extend(after);
        }
        finished::note(self.conn, self.account, remote, action, gone, &touched)
    }

    fn places(&mut self) -> Result<&Places> {
        let places = match self.places.take() {
            Some(places) => places,
            None => Mailbox::of(self.store, self.account)?.places(),
        };
        Ok(self.places.insert(places))
    }

    fn keeps_copies(&mut self) -> Result<bool> {
        let copies = match self.copies {
            Some(copies) => copies,
            None => keeps_copies(self.store, self.account)?,
        };
        Ok(*self.copies.insert(copies))
    }
}

/// Whether a delete can leave copies of a Message in other Folders. Over IMAP without labels each
/// Folder has its own copy, and the ones that are not the person's own stay.
pub(crate) fn keeps_copies(store: &dyn Store, account: AccountId) -> Result<bool> {
    let record = crate::local::account(store, account)?;
    Ok(!record.semantics.no_folder && matches!(record.mail.backend, MailBackend::Imap(_)))
}

/// Takes the Message's rows out of the journal: the caller finished them in this transaction.
pub fn clear(conn: &Connection, account: AccountId, remote: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM action_edits WHERE account = ? AND remote_id = ?",
        params![account.0, remote],
    )
    .db()
    .map(drop)
}

pub fn prune(conn: &Connection, account: AccountId, remote: &str) -> Result<()> {
    conn.prepare_cached(
        "DELETE FROM action_bases WHERE account = ?1 AND remote_id = ?2
        AND NOT EXISTS (SELECT 1 FROM actions WHERE account = ?1 AND remote_id = ?2)
        AND NOT EXISTS (SELECT 1 FROM action_reconcile WHERE account = ?1 AND remote_id = ?2)",
    )
    .db()?
    .execute(params![account.0, remote])
    .db()?;
    Ok(())
}

/// Held/renamed jobs now describe the new remote ID. Existing server observations for
/// the new ID take precedence if sync already observed that copy separately.
pub fn rename_base(conn: &Connection, account: AccountId, old: &str, new: &str) -> Result<()> {
    if old == new {
        return Ok(());
    }
    crate::whole_folder::rename(conn, account, old, new)?;
    conn.execute(
        "INSERT OR IGNORE INTO action_reconcile SELECT account, ?3, kind, scanned FROM
        action_reconcile WHERE account=?1 AND remote_id=?2",
        params![account.0, old, new],
    )
    .db()?;
    conn.execute(
        "DELETE FROM action_reconcile WHERE account=? AND remote_id=?",
        params![account.0, old],
    )
    .db()?;
    conn.execute(
        "INSERT OR IGNORE INTO action_bases
        SELECT account, ?3, flags, folders FROM action_bases WHERE account=?1 AND remote_id=?2",
        params![account.0, old, new],
    )
    .db()?;
    conn.execute(
        "DELETE FROM action_bases WHERE account=? AND remote_id=?",
        params![account.0, old],
    )
    .db()?;
    Ok(())
}

#[cfg(test)]
mod tests;
