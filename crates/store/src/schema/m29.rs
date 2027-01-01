//! Migration 29 as it ships, frozen: never edit it. Contract v24 (docs/adr/0006): a Folder has a
//! parent, and says if it holds mail, if the user hid it, its place and what the user may do in
//! it; the `labels` of the semantics is `many_folders` and `no_folder`.
//!
//! A Gmail label had its complete path as its name ("Work/Clients"). It gets the longest label
//! above it as its parent and the rest as its name, the same as the next sync gives, so a first
//! start without a network shows the folders as they were. One transaction with the version
//! step: a cut step leaves schema 28 with every name.
use std::collections::HashMap;

use hyperbox_core::contract::Result;
use rusqlite::Connection;

use crate::Db;

const COLUMNS_AND_RIGHTS: &str = r#"
    ALTER TABLE folders ADD COLUMN parent INTEGER REFERENCES folders(id) ON DELETE SET NULL;
    ALTER TABLE folders ADD COLUMN holds_mail INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE folders ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE folders ADD COLUMN position INTEGER;
    ALTER TABLE folders ADD COLUMN rights TEXT NOT NULL DEFAULT
        '{"add_mail":true,"remove_mail":true,"add_folder":true,"rename":true,"delete":true}';
    -- Without it, each Folder that goes reads all the others to find its children.
    CREATE INDEX folders_parent ON folders(parent);

    UPDATE accounts SET semantics = json_remove(json_set(semantics,
            '$.many_folders', json(iif(json_extract(semantics, '$.labels')
                OR json_type(mail, '$.backend.jmap') IS NOT NULL, 'true', 'false')),
            '$.no_folder', json(iif(json_extract(semantics, '$.labels'), 'true', 'false'))),
        '$.labels')
        WHERE semantics IS NOT NULL;

    -- Gmail makes the system labels and the categories: nobody can change them.
    UPDATE folders SET rights = json_set(rights, '$.add_folder', json('false'),
            '$.rename', json('false'), '$.delete', json('false'))
        WHERE (role IS NOT NULL OR remote_id GLOB 'CATEGORY_*') AND account IN
            (SELECT id FROM accounts WHERE json_extract(mail, '$.backend') = 'gmail_rest');
    -- Only Gmail puts mail in Sent and Drafts, also when the account uses IMAP.
    UPDATE folders SET rights = json_set(rights, '$.add_mail', json('false'))
        WHERE role IN ('sent', 'drafts') AND account IN
            (SELECT id FROM accounts WHERE json_extract(semantics, '$.no_folder'));
"#;

/// The labels of the user in each account that uses the Gmail API.
const LABELS: &str = "SELECT f.account, f.id, f.name FROM folders f
    JOIN accounts a ON a.id = f.account
    WHERE json_extract(a.mail, '$.backend') = 'gmail_rest'
        AND f.role IS NULL AND f.remote_id NOT GLOB 'CATEGORY_*'";

pub(super) fn upgrade(db: &Connection) -> Result<()> {
    db.execute_batch(COLUMNS_AND_RIGHTS).db()?;
    let labels: Vec<(i64, i64, String)> = db
        .prepare(LABELS)
        .db()?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let ids: HashMap<(i64, &str), i64> = labels
        .iter()
        .map(|(account, id, name)| ((*account, name.as_str()), *id))
        .collect();
    let mut nest = db
        .prepare("UPDATE folders SET parent = ?, name = ? WHERE id = ?")
        .db()?;
    for (account, id, name) in &labels {
        let above = name.rmatch_indices('/').find_map(|(at, _)| {
            let parent = ids.get(&(*account, &name[..at]))?;
            Some((*parent, &name[at + 1..])).filter(|(_, rest)| !rest.is_empty())
        });
        if let Some((parent, rest)) = above {
            nest.execute((parent, rest, id)).db()?;
        }
    }
    Ok(())
}
