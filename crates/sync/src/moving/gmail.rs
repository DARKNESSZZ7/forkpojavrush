//! The one move of a Gmail Account with a password from mailbox ids to Gmail's ids, on IMAP as
//! before. A mailbox id names a copy in one label, so an email with three labels was three copies;
//! Gmail's id names the email. It uses the switch of [`super`]:
//!
//! 1. List ([`Engine::list_gmail_ids`]) while the Account syncs with its old ids: the Gmail id of
//!    each copy that the cursor or the store names. Each answer is saved, so a cut goes on from
//!    there. No header and no body is read.
//! 2. Switch ([`Engine::switch_to_gmail`]), local only: each stored Message gets its Gmail id and
//!    its Gmail conversation, and keeps its row, body and attachments. The cursor goes on from the
//!    same marks, so no full sync follows; a full sync in progress goes on too. Two rows of one
//!    email become one. A row that Gmail did not name stays under its old id ("left").

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use hyperbox_core::archive;
use hyperbox_core::contract::model::{
    AccountId, ArchiveMode, FolderId, MailSemantics, MessageBody, MessageMeta,
};
use hyperbox_core::contract::source::SyncCursor;
use hyperbox_core::contract::store::{CachedFile, CachedKind, Store};
use hyperbox_core::contract::{BoxFuture, Error, Result};
use rusqlite::{Connection, OptionalExtension, params};

use super::{Local, Stage, Switched, found, locals, rekey_drafts, stage_of, stepped, work};
use crate::Engine;
use crate::db::State;
use crate::queue::{Db, Queue, json, parse};

/// Version 19 of the queue file.
pub(crate) const SCHEMA: &str = "
-- The Gmail id of each copy of the mail of an Account that moves to Gmail's ids, by its mailbox
-- id. `message` is NULL after `tries` answers without it.
CREATE TABLE gmail_copies (
    account INTEGER NOT NULL,
    copy TEXT NOT NULL,
    message TEXT,
    thread TEXT,
    tries INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account, copy)
) WITHOUT ROWID;
-- 1: the switch is to Gmail's ids, and `cursor` is the cursor after it.
ALTER TABLE moves ADD COLUMN gmail INTEGER NOT NULL DEFAULT 0;
-- The Gmail conversation of the Message.
ALTER TABLE move_plan ADD COLUMN thread TEXT;
";

/// Copies asked for at once.
const ASKED: usize = 1000;
/// How long the loop stands still for the last ids.
const LAST: Duration = Duration::from_secs(30);
/// Messages saved in one store transaction.
const SAVED: usize = 500;
/// So many answers without a copy, and its Message is left. A copy that the person moved goes
/// from the cursor with the next sync; a mailbox that does not open can have a bad moment.
const TRIES: i64 = 5;

/// A copy that Gmail named. `copy` is its mailbox id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GmailCopy {
    pub copy: String,
    pub message: u64,
    pub thread: u64,
}

/// The new name of a stored Message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GmailName {
    pub remote_id: String,
    pub provider_thread: String,
}

/// What happens to one stored Message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GmailRow {
    pub old: String,
    /// `None`: Gmail did not name it.
    pub new: Option<GmailName>,
    /// The Folders (remote ids) where only another email with its Message-ID is.
    pub left: Vec<String>,
}

/// The source's side of the move. Only the source reads its cursor.
pub trait GmailIds: Send + Sync {
    /// The copies of the cursor and of the `stored` Messages that are not in `named`.
    fn unnamed(
        &self,
        cursor: Option<&SyncCursor>,
        stored: &[String],
        named: &HashSet<String>,
    ) -> Result<Vec<String>>;
    /// Asks the server for the ids of `copies`. The answer has only the ones that it named.
    fn ask<'a>(&'a self, copies: &'a [String]) -> BoxFuture<'a, Result<Vec<GmailCopy>>>;
    /// The new name of each `stored` Message and the cursor for them.
    fn rekey(
        &self,
        cursor: Option<&SyncCursor>,
        stored: &[String],
        copies: &[GmailCopy],
    ) -> Result<(Vec<GmailRow>, Option<SyncCursor>)>;
}

impl Engine {
    /// Asks Gmail for the ids that the switch needs, and saves each answer. Returns at once when
    /// it has all of them. A transient error: the caller tries again later, and only what is
    /// missing is asked for.
    pub async fn list_gmail_ids(&self, account: AccountId, gmail: &dyn GmailIds) -> Result<()> {
        let db = &self.inner.db;
        let (cursor, stored, named) = db
            .call(move |s| {
                let (cursor, _) = cursor(s, account)?;
                let stored = s.store.remote_ids(account)?;
                Ok((cursor, stored, settled(&s.queue, account)?))
            })
            .await?;
        let unnamed = gmail.unnamed(cursor.as_ref(), &stored, &named)?;
        let mut open = false;
        for asked in unnamed.chunks(ASKED) {
            let answer = gmail.ask(asked).await?;
            let asked = asked.to_vec();
            open |= db
                .call(move |s| save_answer(s, account, &asked, &answer))
                .await?;
        }
        if open {
            return Err(Error::Server {
                message: "Gmail did not name every email yet".into(),
                retry_after: None,
            });
        }
        Ok(())
    }

    /// Gives the Account's stored mail Gmail's ids (module docs). On `Waits` and on an error
    /// before the plan is saved, the Account keeps its old ids and its loop runs as before.
    ///
    /// A page that arrived since the listing brought copies without an id. The last ones are
    /// asked for while the loop stands still, else a first sync would always be one page ahead.
    pub async fn switch_to_gmail(
        &self,
        account: AccountId,
        gmail: Arc<dyn GmailIds>,
    ) -> Result<Switched> {
        let (of_before, of_ready) = (Arc::clone(&gmail), Arc::clone(&gmail));
        let before = move |s: &State| waits(s, account, of_before.as_ref(), ASKED);
        let ready = move |s: &State| waits(s, account, of_ready.as_ref(), 0);
        let last = async {
            tokio::time::timeout(LAST, self.list_gmail_ids(account, gmail.as_ref()))
                .await
                .unwrap_or(Err(Error::Offline("the ids of Gmail took too long".into())))
        };
        let of_plan = Arc::clone(&gmail);
        let plan = move |s: &mut State| plan(s, account, of_plan.as_ref());
        self.switch(account, before, last, ready, plan).await
    }
}

/// The cursor that the next sync page goes on from, and whether a full sync is in progress.
fn cursor(s: &State, account: AccountId) -> Result<(Option<SyncCursor>, bool)> {
    Ok(match s.queue.full_sync(account)? {
        Some(cursor) => (cursor, true),
        None => (s.store.cursor(account)?, false),
    })
}

/// The copies that nobody has to ask for again.
fn settled(queue: &Queue, account: AccountId) -> Result<HashSet<String>> {
    queue
        .conn
        .prepare(
            "SELECT copy FROM gmail_copies
             WHERE account = ? AND (message IS NOT NULL OR tries >= ?)",
        )
        .db()?
        .query_map([account.0, TRIES], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()
}

/// Returns whether a copy without an answer is to be asked for again.
pub(super) fn save_answer(
    s: &mut State,
    account: AccountId,
    asked: &[String],
    answer: &[GmailCopy],
) -> Result<bool> {
    // The Account was removed while the server answered: nothing of it stays.
    crate::local::account(s.store.as_ref(), account)?;
    let named: HashSet<&str> = answer.iter().map(|c| c.copy.as_str()).collect();
    let tx = s.queue.conn.transaction().db()?;
    let mut open = false;
    {
        let mut save = tx
            .prepare_cached(
                "INSERT OR REPLACE INTO gmail_copies (account, copy, message, thread)
                 VALUES (?, ?, ?, ?)",
            )
            .db()?;
        for c in answer {
            let (message, thread) = (c.message.to_string(), c.thread.to_string());
            save.execute(params![account.0, c.copy, message, thread])
                .db()?;
        }
        let mut miss = tx
            .prepare_cached(
                "INSERT INTO gmail_copies (account, copy, tries) VALUES (?, ?, 1)
                 ON CONFLICT DO UPDATE SET tries = tries + 1 RETURNING tries",
            )
            .db()?;
        for copy in asked.iter().filter(|c| !named.contains(c.as_str())) {
            let tries: i64 = miss
                .query_row(params![account.0, copy], |r| r.get(0))
                .db()?;
            open |= tries < TRIES;
        }
    }
    tx.commit().db()?;
    Ok(open)
}

/// `None` when the Account can switch now; else what it waits for. `open`: so many copies can
/// still be without an id.
fn waits(
    s: &State,
    account: AccountId,
    gmail: &dyn GmailIds,
    open: usize,
) -> Result<Option<&'static str>> {
    if matches!(stage_of(&s.queue, account)?, Some(Stage::Switching)) {
        return Ok(None);
    }
    if let Some(work) = work(s, account)? {
        return Ok(Some(work));
    }
    let deletes: bool = s
        .queue
        .conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM deletes WHERE account = ?)",
            [account.0],
            |r| r.get(0),
        )
        .db()?;
    if deletes {
        return Ok(Some("permanent deletes"));
    }
    let (cursor, _) = cursor(s, account)?;
    let stored = s.store.remote_ids(account)?;
    let unnamed = gmail.unnamed(cursor.as_ref(), &stored, &settled(&s.queue, account)?)?;
    Ok((unnamed.len() > open).then_some("the ids of new mail"))
}

/// Saves the plan, the new cursor and the new ids of this file, in one transaction.
pub(super) fn plan(s: &mut State, account: AccountId, gmail: &dyn GmailIds) -> Result<()> {
    if matches!(stage_of(&s.queue, account)?, Some(Stage::Switching)) {
        return Ok(());
    }
    let copies = copies(&s.queue, account)?;
    let (cursor, full) = cursor(s, account)?;
    let folders = s.store.folders(account)?;
    let locals: HashMap<String, Local> = locals(s, account, &folders)?
        .into_iter()
        .map(|l| (l.remote_id.clone(), l))
        .collect();
    let stored = s.store.remote_ids(account)?;
    let (rows, cursor) = gmail.rekey(cursor.as_ref(), &stored, &copies)?;

    // Two rows of one email are in the Folders of both.
    let mut on: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    let mut planned = Vec::with_capacity(rows.len());
    for row in &rows {
        let Some(local) = locals.get(&row.old) else {
            continue;
        };
        let name = row.new.as_ref().map_or(&row.old, |new| &new.remote_id);
        let own = local.folders.iter().filter(|f| !row.left.contains(f));
        on.entry(name).or_default().extend(own.map(String::as_str));
        planned.push((row, name, local));
    }
    let tx = s.queue.conn.transaction().db()?;
    for (row, name, local) in planned {
        let new = row.new.as_ref();
        tx.prepare_cached(
            "INSERT OR REPLACE INTO move_plan (account, old, new, message_id, folders, thread)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .db()?
        .execute(params![
            account.0,
            row.old,
            new.map(|n| &n.remote_id),
            local.message_id,
            json(&on[name.as_str()])?,
            new.map(|n| &n.provider_thread),
        ])
        .db()?;
        if let Some(new) = new {
            tx.prepare_cached(
                "UPDATE OR REPLACE seen SET remote_id = ?3 WHERE account = ?1 AND remote_id = ?2",
            )
            .db()?
            .execute(params![account.0, row.old, new.remote_id])
            .db()?;
        }
    }
    let mut names: HashMap<&str, &str> = HashMap::new();
    for row in &rows {
        if let Some(new) = &row.new {
            names.insert(&row.old, &new.remote_id);
        }
    }
    rekey_named(&tx, account, &copies, &names)?;
    let cursor = cursor.map(|c| c.0);
    if full {
        tx.execute(
            "UPDATE full_sync SET cursor = ? WHERE account = ?",
            params![cursor, account.0],
        )
        .db()?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO moves (account, state, cursor, gmail)
         VALUES (?, 'switching', ?, 1)",
        params![account.0, cursor.filter(|_| !full)],
    )
    .db()?;
    tx.execute("DELETE FROM gmail_copies WHERE account = ?", [account.0])
        .db()?;
    tx.commit().db()
}

fn copies(queue: &Queue, account: AccountId) -> Result<Vec<GmailCopy>> {
    let rows: Vec<(String, String, String)> = queue
        .conn
        .prepare(
            "SELECT copy, message, thread FROM gmail_copies
             WHERE account = ? AND message IS NOT NULL",
        )
        .db()?
        .query_map([account.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let number = |text: &str| {
        text.parse()
            .map_err(|_| Error::Storage("a Gmail id is not a number".into()))
    };
    rows.into_iter()
        .map(|(copy, message, thread)| {
            Ok(GmailCopy {
                copy,
                message: number(&message)?,
                thread: number(&thread)?,
            })
        })
        .collect()
}

/// The server copies of drafts and the invitations without a Message-ID have remote ids too. A
/// draft copy can be one that no stored Message has as its id.
fn rekey_named(
    tx: &Connection,
    account: AccountId,
    copies: &[GmailCopy],
    names: &HashMap<&str, &str>,
) -> Result<()> {
    let ids: HashMap<&str, u64> = copies
        .iter()
        .map(|c| (c.copy.as_str(), c.message))
        .collect();
    let by_number: HashMap<u64, &str> = names
        .iter()
        .filter_map(|(old, new)| Some((*ids.get(old)?, *new)))
        .collect();
    let new_of = |old: &str| -> Option<String> {
        let new = names.get(old).copied();
        new.or_else(|| by_number.get(ids.get(old)?).copied())
            .map(str::to_owned)
    };
    let named: Vec<String> = tx
        .prepare(
            "SELECT remote FROM draft_imports WHERE account = ?1
             UNION SELECT remote FROM draft_retirements WHERE account = ?1
             UNION SELECT location FROM draft_locations WHERE account = ?1
             UNION SELECT location FROM draft_mirrors WHERE account = ?1 AND location IS NOT NULL",
        )
        .db()?
        .query_map([account.0], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    for old in named {
        if let Some(new) = new_of(&old) {
            rekey_drafts(tx, account, &old, &new)?;
        }
    }
    let mails: Vec<String> = tx
        .prepare("SELECT mail FROM invitation_mails WHERE account = ? AND mail LIKE 'remote:%'")
        .db()?
        .query_map([account.0], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    for mail in mails {
        if let Some(new) = mail.strip_prefix("remote:").and_then(new_of) {
            tx.execute(
                "UPDATE OR REPLACE invitation_mails SET mail = ? WHERE account = ? AND mail = ?",
                params![crate::invitations::key(None, &new), account.0, mail],
            )
            .db()?;
        }
    }
    Ok(())
}

/// A planned Message that Gmail named.
struct Renamed {
    old: String,
    new: String,
    folders: Vec<FolderId>,
    thread: Option<String>,
}

/// The store steps of a saved plan. Each one is safe to do again after a stop.
pub(super) fn finish(s: &mut State, account: AccountId) -> Result<()> {
    let mut done = 0;
    let mut rows = renamed(s, account)?;
    // Of two rows of one email, the first one stays: the one that has its body.
    let missing: HashSet<String> = s
        .store
        .missing_bodies(account, u32::MAX)?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    rows.sort_by_key(|row| missing.contains(&row.old));
    let mut taken: HashSet<&str> = HashSet::new();
    for row in &rows {
        if !taken.insert(&row.new) {
            keep_files(s.store.as_mut(), account, &row.old, &row.new)?;
        }
        found(s.store.rename_message(account, &row.old, &row.new))?;
        stepped(&mut done)?;
    }
    let planned: HashMap<&str, &Renamed> = rows.iter().map(|r| (r.new.as_str(), r)).collect();
    let ids: Vec<String> = planned.keys().map(|id| (*id).to_owned()).collect();
    let mut batch: Vec<(MessageMeta, MessageBody)> = Vec::new();
    for thread in s.store.threads_for_remote(account, &ids)? {
        let messages = match s.store.thread(thread) {
            // An email of it joined the conversation of a Thread before it.
            Err(Error::NotFound(_)) => continue,
            messages => messages?,
        };
        for (mut meta, _) in messages {
            let Some(row) = planned.get(meta.remote_id.as_str()) else {
                continue;
            };
            meta.provider_thread.clone_from(&row.thread);
            meta.folders.clone_from(&row.folders);
            // A body that is missing here never replaces the stored one.
            let body = MessageBody {
                missing: true,
                ..MessageBody::default()
            };
            batch.push((meta, body));
        }
        if batch.len() >= SAVED {
            s.store.upsert_messages(&batch)?;
            batch.clear();
            stepped(&mut done)?;
        }
    }
    s.store.upsert_messages(&batch)?;
    stepped(&mut done)?;
    let cursor: Option<String> = s
        .queue
        .conn
        .query_row(
            "SELECT cursor FROM moves WHERE account = ?",
            [account.0],
            |r| r.get(0),
        )
        .optional()
        .db()?
        .flatten();
    if let Some(cursor) = cursor {
        s.store.set_cursor(account, &SyncCursor(cursor))?;
        stepped(&mut done)?;
    }
    let mut record = crate::local::account(s.store.as_ref(), account)?;
    record.semantics = MailSemantics {
        many_folders: true,
        no_folder: true,
        // Archive goes on to the folder that the person chose.
        archive: match archive::choice(&record.settings) {
            Some(_) => record.semantics.archive,
            None => ArchiveMode::RemoveInbox,
        },
        ..record.semantics
    };
    s.store.update_account(&record)?;
    stepped(&mut done)
}

fn renamed(s: &State, account: AccountId) -> Result<Vec<Renamed>> {
    let ids: HashMap<String, FolderId> = s
        .store
        .folders(account)?
        .into_iter()
        .map(|f| (f.remote_id, f.id))
        .collect();
    s.queue
        .conn
        .prepare(
            "SELECT old, new, folders, thread FROM move_plan
             WHERE account = ? AND new IS NOT NULL ORDER BY old",
        )
        .db()?
        .query_map([account.0], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get(3)?))
        })
        .db()?
        .map(|row| {
            let (old, new, folders, thread) = row.db()?;
            let folders: Vec<String> = parse(&folders)?;
            let folders = folders.iter().filter_map(|f| ids.get(f).copied());
            Ok(Renamed {
                old,
                new,
                folders: folders.collect(),
                thread,
            })
        })
        .collect()
}

/// The downloaded files of the row `old`, which goes, are of the row `new` from now on.
fn keep_files(store: &mut dyn Store, account: AccountId, old: &str, new: &str) -> Result<()> {
    let from = crate::local::by_remote_id(store, account, old)?;
    let to = crate::local::by_remote_id(store, account, new)?;
    let (Some(from), Some(to)) = (from, to) else {
        return Ok(());
    };
    let now = crate::clock::Clock::new().now_ms() / 1000;
    for part in from.attachments.iter().map(|a| &a.part) {
        for kind in [CachedKind::File, CachedKind::Thumbnail] {
            if store.cached_file(to.id, part, kind, now)?.is_none()
                && let Some(file) = store.cached_file(from.id, part, kind, now)?
            {
                store.add_cached_file(
                    &CachedFile {
                        message: to.id,
                        ..file
                    },
                    now,
                )?;
            }
        }
    }
    Ok(())
}
