//! Migration 30 as it ships, frozen: never edit it. Repairs accounts whose stored sender name
//! (`settings["sender_name"]`) or alias display names (`identities[*].address.name`) hold raw
//! RFC 2047 encoded-words (`=?...?=`). Operates on raw JSON values so later model changes cannot
//! alter what this step writes. One transaction with the version step: a cut step leaves schema
//! 29 and every row unchanged.

use hyperbox_core::contract::Result;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::Db;

const SENDER_NAME: &str = "sender_name";

pub(super) fn upgrade(db: &Connection) -> Result<()> {
    let rows: Vec<(i64, String, String)> = db
        .prepare("SELECT id, settings, identities FROM accounts ORDER BY id")
        .db()?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;

    let mut update = db
        .prepare("UPDATE accounts SET settings = ?, identities = ? WHERE id = ?")
        .db()?;

    for (id, settings_raw, identities_raw) in rows {
        let mut settings_changed = false;
        let mut identities_changed = false;

        let next_settings = if settings_raw.contains("=?")
            && let Ok(mut value) = serde_json::from_str::<Value>(&settings_raw)
        {
            if let Some(obj) = value.as_object_mut()
                && let Some(raw) = obj
                    .get(SENDER_NAME)
                    .and_then(Value::as_str)
                    .filter(|s| s.contains("=?"))
            {
                match decode_name(raw) {
                    Some(decoded) if decoded != raw => {
                        obj.insert(SENDER_NAME.into(), Value::String(decoded));
                        settings_changed = true;
                    }
                    None => {
                        obj.remove(SENDER_NAME);
                        settings_changed = true;
                    }
                    Some(_) => {}
                }
            }
            if settings_changed {
                serde_json::to_string(&value).unwrap_or(settings_raw)
            } else {
                settings_raw
            }
        } else {
            settings_raw
        };

        let next_identities = if identities_raw.contains("=?")
            && let Ok(mut value) = serde_json::from_str::<Value>(&identities_raw)
        {
            if let Some(list) = value.as_array_mut() {
                for item in list {
                    if let Some(addr) = item.get_mut("address").and_then(Value::as_object_mut)
                        && let Some(raw) = addr
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| s.contains("=?"))
                    {
                        match decode_name(raw) {
                            Some(decoded) if decoded != raw => {
                                addr.insert("name".into(), Value::String(decoded));
                                identities_changed = true;
                            }
                            None => {
                                addr.insert("name".into(), Value::Null);
                                identities_changed = true;
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
            if identities_changed {
                serde_json::to_string(&value).unwrap_or(identities_raw)
            } else {
                identities_raw
            }
        } else {
            identities_raw
        };

        if settings_changed || identities_changed {
            update
                .execute(params![next_settings, next_identities, id])
                .db()?;
        }
    }
    Ok(())
}

fn decode_name(raw: &str) -> Option<String> {
    let decoded = hyperbox_mime::decode_encoded_words(raw);
    let cleaned = decoded
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}
