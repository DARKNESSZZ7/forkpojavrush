//! A scheduled Message is a draft on the server until its time, so another device can send it
//! first. Such a Message leaves only after a sync since its time, and only while its draft is
//! still in Drafts. Else it is held, and the person decides.
//!
//! A Message that a person sends now (Send, "Send now", Retry, "Send now and quit") waits for no
//! sync. It is held once when a sync since the upload already said that its draft is gone.

use std::collections::HashSet;

use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::AccountId;
use hyperbox_core::contract::source::DraftMirror;
use rusqlite::{Connection, params};

use crate::OutboxId;
use crate::db::State;
use crate::queue::Db as _;

/// Why the Message did not leave.
pub const SENT_ELSEWHERE: &str =
    "Another device sent, changed or deleted this draft. Check Sent before you retry.";

/// The Outbox Messages that a person gave a time and did not send since. Made at each open of the
/// queue file (`Queue::open`), so an older Hyperbox still opens the file. A Message for later that
/// an older Hyperbox saved has no row yet.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS scheduled (
    outbox INTEGER PRIMARY KEY REFERENCES outbox (id) ON DELETE CASCADE
);
INSERT OR IGNORE INTO scheduled (outbox)
    SELECT id FROM outbox
    WHERE state = 'queued' AND NOT undo_window AND send_at > unixepoch('subsec') * 1000;";

/// A person gave the Message a time (`true`), or sent it now.
pub(crate) fn schedule(db: &Connection, id: OutboxId, scheduled: bool) -> Result<()> {
    db.prepare_cached(if scheduled {
        "INSERT OR IGNORE INTO scheduled (outbox) VALUES (?)"
    } else {
        "DELETE FROM scheduled WHERE outbox = ?"
    })
    .db()?
    .execute([id.0])
    .db()
    .map(drop)
}

/// An Outbox row (`o`) whose draft (`d`) has a copy on the server: the one of Hyperbox (`m`), or
/// the draft of another program that it was opened from (`i`). `s` is there when it is scheduled.
const COPIES: &str = "outbox o JOIN local_drafts d ON d.outbox = o.id
     LEFT JOIN scheduled s ON s.outbox = o.id
     LEFT JOIN draft_mirrors m ON m.account = d.account AND m.key = d.key
         AND NOT m.deleted AND m.location IS NOT NULL
     LEFT JOIN draft_imports i ON i.account = d.account AND i.key = d.key
     WHERE NOT o.undo_window AND (m.key IS NOT NULL OR i.key IS NOT NULL)";

/// The last sync (`?synced`) is older than the time of a scheduled Message or than the copy, so
/// the store cannot say whether the copy is still there. An upload after `?now` is from before the
/// clock was set back: no sync is ever newer. Uploads are in whole seconds.
fn unsynced(synced: &str, now: &str) -> String {
    format!(
        "{synced} < max(iif(s.outbox IS NULL, 0, o.send_at),
             iif(m.uploaded_at * 1000 <= {now}, (m.uploaded_at + 1) * 1000, 0))"
    )
}

/// The SQL test of an Outbox row (`outbox`) that is scheduled, due, and waits for a sync.
pub(crate) fn waits_sql(synced: &str, now: &str) -> String {
    let unsynced = unsynced(synced, now);
    format!(
        "EXISTS (SELECT 1 FROM {COPIES} AND o.id = outbox.id AND s.outbox IS NOT NULL
             AND o.send_at <= {now} AND {unsynced})"
    )
}

/// Before the Account's Outbox claims a Message: holds each due one whose draft is not in Drafts
/// any more. Returns the new holds.
pub(crate) fn hold(s: &State, account: AccountId, now: i64, synced: i64) -> Result<Vec<OutboxId>> {
    let db = &s.queue.conn;
    let due: Vec<(i64, String, Option<String>, Option<String>)> = db
        .prepare_cached(&format!(
            "SELECT o.id, d.key, m.location, i.remote FROM {COPIES} AND o.account = ?1
             AND o.state = 'queued' AND o.send_at <= ?2 AND NOT {}",
            unsynced("?3", "?2")
        ))
        .db()?
        .query_map(params![account.0, now, synced], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    if due.is_empty() {
        return Ok(Vec::new());
    }
    let drafts = s.store.draft_headers(Some(account), u32::MAX)?;
    let ids: HashSet<&str> = drafts.iter().map(|d| d.remote_id.as_str()).collect();
    let names: HashSet<&str> = drafts
        .iter()
        .filter_map(|d| d.message_id.as_deref())
        .collect();
    let mut held = Vec::new();
    for (id, key, own, import) in due {
        // Hyperbox can have replaced its own copy since: the new one has the same Message-ID.
        let own_there = own.is_none_or(|own| {
            ids.contains(own.as_str()) || names.contains(DraftMirror::message_id_of(&key).as_str())
        });
        if own_there && import.is_none_or(|import| ids.contains(import.as_str())) {
            continue;
        }
        let tx = db.unchecked_transaction().db()?;
        tx.execute(
            "UPDATE outbox SET state = 'failed', error = ? WHERE id = ?",
            params![SENT_ELSEWHERE, id],
        )
        .db()?;
        // A retry is the person's decision: it must not be held again.
        tx.execute("DELETE FROM draft_imports WHERE key = ?", [&key])
            .db()?;
        tx.execute(
            "UPDATE draft_mirrors SET location = NULL, location_revision = NULL WHERE key = ?",
            [&key],
        )
        .db()?;
        tx.commit().db()?;
        held.push(OutboxId(id));
    }
    Ok(held)
}
