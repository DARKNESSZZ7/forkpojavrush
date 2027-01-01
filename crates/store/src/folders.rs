//! The Folders of an Account, and the Folder that each one is in.

use std::collections::HashMap;

use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::{AccountId, Folder, FolderId};
use hyperbox_core::contract::source::RemoteFolder;
use hyperbox_core::folder_path::Paths;
use rusqlite::{Connection, Params, params};

use crate::Db;
use crate::codec::{self, Column, Json};

const FOLDER: &str = "SELECT id, account, remote_id, name, role, parent, holds_mail, hidden,
    position, rights FROM folders";

pub fn of_account(conn: &Connection, account: AccountId) -> Result<Vec<Folder>> {
    read(
        conn,
        &format!("{FOLDER} WHERE account = ? ORDER BY id"),
        [account.0],
    )
}

/// The Folders of all Accounts that a person means with `name` ([`Paths::named`]).
pub fn named(conn: &Connection, name: &str) -> Result<Vec<FolderId>> {
    let all = read(conn, FOLDER, [])?;
    let found = Paths::new(&all).named(name);
    Ok(found.iter().map(|f| f.id).collect())
}

fn read(conn: &Connection, sql: &str, params: impl Params) -> Result<Vec<Folder>> {
    let mut stmt = conn.prepare_cached(sql).db()?;
    stmt.query_map(params, |r| {
        Ok(Folder {
            id: FolderId(r.get(0)?),
            account: AccountId(r.get(1)?),
            remote_id: r.get(2)?,
            name: r.get(3)?,
            role: r.get::<_, Option<Column<_>>>(4)?.map(|c| c.0),
            parent: r.get::<_, Option<_>>(5)?.map(FolderId),
            holds_mail: r.get(6)?,
            hidden: r.get(7)?,
            order: r.get(8)?,
            rights: r.get::<_, Json<_>>(9)?.0,
        })
    })
    .db()?
    .collect::<rusqlite::Result<_>>()
    .db()
}

/// Makes `folders` the Folders of the Account: a row that is not in the list goes. A Folder can
/// stand before its parent in the list, so the parents follow when every Folder has its id.
pub fn save(
    conn: &Connection,
    account: AccountId,
    folders: &[RemoteFolder],
) -> Result<Vec<Folder>> {
    let mut saved = Vec::with_capacity(folders.len());
    let mut upsert = conn
        .prepare_cached(
            "INSERT INTO folders (account, remote_id, name, role, holds_mail, hidden, position,
                rights)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (account, remote_id)
             DO UPDATE SET name = excluded.name, role = excluded.role,
                holds_mail = excluded.holds_mail, hidden = excluded.hidden,
                position = excluded.position, rights = excluded.rights
             RETURNING id",
        )
        .db()?;
    for f in folders {
        let values = params![
            account.0,
            f.remote_id,
            f.name,
            f.role.map(codec::role),
            f.holds_mail,
            f.hidden,
            f.order,
            codec::json(&f.rights)?,
        ];
        let id = upsert.query_row(values, |r| r.get(0)).db()?;
        saved.push(Folder {
            id: FolderId(id),
            account,
            remote_id: f.remote_id.clone(),
            name: f.name.clone(),
            role: f.role,
            parent: None,
            holds_mail: f.holds_mail,
            hidden: f.hidden,
            order: f.order,
            rights: f.rights,
        });
    }
    let parents = parents(folders, &saved);
    let mut nest = conn
        .prepare_cached("UPDATE folders SET parent = ?1 WHERE id = ?2 AND parent IS NOT ?1")
        .db()?;
    for folder in &mut saved {
        folder.parent = parents.get(&folder.id).copied();
        nest.execute((folder.parent.map(|p| p.0), folder.id.0))
            .db()?;
    }
    let keep: Vec<FolderId> = saved.iter().map(|f| f.id).collect();
    conn.execute(
        "DELETE FROM folders WHERE account = ? AND id NOT IN (SELECT value FROM json_each(?))",
        params![account.0, codec::json(&keep)?],
    )
    .db()?;
    Ok(saved)
}

/// The parent of each Folder that has one. A parent that is not in the list is none, and no
/// Folder of a circle has one: the server may send any list.
fn parents(folders: &[RemoteFolder], saved: &[Folder]) -> HashMap<FolderId, FolderId> {
    let ids: HashMap<&str, FolderId> = saved.iter().map(|f| (&*f.remote_id, f.id)).collect();
    let mut parents: HashMap<FolderId, FolderId> = folders
        .iter()
        .zip(saved)
        .filter_map(|(f, row)| Some((row.id, *ids.get(f.parent.as_deref()?)?)))
        .collect();
    // From each Folder up, until a Folder that this walk or an earlier one passed.
    let mut passed: HashMap<FolderId, usize> = HashMap::new();
    for (walk, folder) in saved.iter().enumerate() {
        let mut at = folder.id;
        while !passed.contains_key(&at) {
            passed.insert(at, walk);
            match parents.get(&at) {
                Some(above) => at = *above,
                None => break,
            }
        }
        // The walk came back to itself (or it is at the top, where nothing is left to cut).
        if passed[&at] == walk {
            while let Some(above) = parents.remove(&at) {
                at = above;
            }
        }
    }
    parents
}
