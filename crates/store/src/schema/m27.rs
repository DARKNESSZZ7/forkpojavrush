//! Migration 27 as it ships, frozen: never edit it. Twelve account colors (AccountMark README):
//! tones 5 … 8 were hollow rings in the colors of 1 … 4, and now name four new colors. An
//! account with a ring, or with a tone out of 1 … 12, takes the first color of the default order
//! that no account has (the least used one past twelve accounts), in the order the accounts were
//! added. Tones 1 … 4 keep their number and their color. One transaction with the version step:
//! a cut step leaves schema 26 and every tone as it was.
use hyperbox_core::contract::Result;
use rusqlite::Connection;

use crate::Db;

/// The order new accounts take colors in (the AccountMark README): Blue, Orange, Magenta, Green,
/// Brown, Violet, Pink, Yellow, Teal, Red, Amber, Graphite.
const ORDER: [u8; 12] = [1, 2, 4, 7, 11, 9, 10, 3, 8, 5, 6, 12];

pub(super) fn upgrade(db: &Connection) -> Result<()> {
    let accounts: Vec<(i64, u8)> = db
        .prepare("SELECT id, tone FROM accounts ORDER BY id")
        .db()?
        .query_map([], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)?.clamp(0, 255) as u8))
        })
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let keeps = |tone: u8| (1..=4).contains(&tone);
    let mut taken: Vec<u8> = accounts.iter().map(|a| a.1).filter(|t| keeps(*t)).collect();
    for (id, tone) in accounts {
        if keeps(tone) {
            continue;
        }
        let new = ORDER
            .into_iter()
            .min_by_key(|t| taken.iter().filter(|x| *x == t).count())
            .unwrap_or(1);
        taken.push(new);
        db.execute("UPDATE accounts SET tone = ? WHERE id = ?", (new, id))
            .db()?;
    }
    Ok(())
}
