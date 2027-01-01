//! New `remote_id`s for many rows at once.

use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::AccountId;
use rusqlite::{Connection, params};

use crate::Db;

/// Two rows can exchange their ids, so the column takes the new ids with a mark first, when all
/// old ones are still there. Call in a transaction.
pub fn rename(
    conn: &Connection,
    account: AccountId,
    folders: &[(String, String)],
    messages: &[(String, String)],
) -> Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS new_ids (old TEXT PRIMARY KEY, new TEXT NOT NULL)
         WITHOUT ROWID;",
    )
    .db()?;
    for (table, pairs) in [("folders", folders), ("messages", messages)] {
        conn.execute("DELETE FROM new_ids", []).db()?;
        let mut add = conn
            .prepare_cached("INSERT OR REPLACE INTO new_ids VALUES (?, ?)")
            .db()?;
        for (old, new) in pairs {
            add.execute([old, new]).db()?;
        }
        // The row that has a new id already takes the old one.
        let has = |id: &str| {
            format!("EXISTS (SELECT 1 FROM {table} t WHERE t.account = ?1 AND t.remote_id = {id})")
        };
        conn.execute(
            &format!(
                "INSERT OR IGNORE INTO new_ids SELECT p.new, p.old FROM new_ids p
                 WHERE {} AND {}",
                has("p.old"),
                has("p.new")
            ),
            [account.0],
        )
        .db()?;
        // No id of a source starts with this character.
        let marked = conn
            .execute(
                &format!(
                    "UPDATE {table} SET remote_id =
                         (SELECT char(2) || p.new FROM new_ids p WHERE p.old = {table}.remote_id)
                     WHERE account = ? AND remote_id IN (SELECT old FROM new_ids)"
                ),
                [account.0],
            )
            .db()?;
        if marked > 0 {
            conn.execute(
                &format!(
                    "UPDATE {table} SET remote_id = substr(remote_id, 2)
                     WHERE account = ? AND remote_id >= char(2) AND remote_id < char(3)"
                ),
                [account.0],
            )
            .db()?;
        }
    }
    conn.execute("DELETE FROM new_ids", []).db()?;
    conn.execute(
        "DELETE FROM server_searches WHERE account = ?",
        params![account.0],
    )
    .db()
    .map(drop)
}
