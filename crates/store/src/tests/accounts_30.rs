//! Schema 30 and account write normalization: RFC 2047 encoded-words stored in `sender_name`
//! and `identities[*].address.name` are decoded to Unicode text on save and repaired in place for
//! existing schema-29 databases. A cut step leaves schema 29 and every row unchanged.

use hyperbox_core::contract::model::Identity;
use rusqlite::Connection;
use serde_json::json;

use super::accounts_16::schema;
use super::*;

fn schema_29(path: &std::path::Path) {
    let backend =
        r#"{"backend":"gmail_rest","credential":{"oauth":{"grant":"mail"}},"discovered":null}"#;
    let semantics = r#"{"many_folders":true,"no_folder":true,"archive":"remove_inbox","max_connections":4,"poll":60}"#;
    // Account 1: raw RFC 2047 UTF-8 Base64 sender_name + split-UTF-8 Q-encoded alias + plain alias.
    let settings_1 = json!({
        "sync_days": 30,
        "sender_name": "=?UTF-8?B?0JjQstCw0L0g0J/QtdGC0YDQvtCy?=",
    });
    let identities_1 = json!([
        {
            "address": {
                "name": "=?utf-8?Q?=CE=91=CE?= =?utf-8?Q?=BB=CE=AF=CE=BD=CE=B1?=",
                "email": "alina@example.com"
            }
        },
        {
            "address": {
                "name": "Plain Support",
                "email": "support@example.com"
            }
        },
        {
            "address": {
                "name": "=?UTF-8?Q?___?=",
                "email": "blank@example.com"
            }
        }
    ]);
    // Account 2: plain Unicode sender_name (must stay untouched) + KOI8-R alias.
    let settings_2 = json!({
        "sender_name": "Hossam Aḥmad",
    });
    let identities_2 = json!([
        {
            "address": {
                "name": "=?KOI8-R?B?6dfBzg==?=",
                "email": "ivan@example.com"
            }
        }
    ]);
    // Account 3: whitespace-only encoded sender_name (removed) + malformed sender alias (kept safe).
    let settings_3 = json!({
        "sync_days": 60,
        "sender_name": "=?UTF-8?B??=",
    });
    let identities_3 = json!([
        {
            "address": {
                "name": "=?UTF-8?Q?unclosed",
                "email": "odd@example.com"
            }
        }
    ]);

    let sql = format!(
        "INSERT INTO accounts(id, address, name, tone, settings, profile, identities, mail, submit, calendar, semantics) VALUES
            (1, 'me1@example.com', 'Work', 1, '{}', 'google', '{}', '{backend}', '{backend}', 'null', '{semantics}'),
            (2, 'me2@example.com', 'Home', 2, '{}', 'google', '{}', '{backend}', '{backend}', 'null', '{semantics}'),
            (3, 'me3@example.com', 'Other', 3, '{}', 'google', '{}', '{backend}', '{backend}', 'null', '{semantics}');",
        settings_1.to_string().replace('\'', "''"),
        identities_1.to_string().replace('\'', "''"),
        settings_2.to_string().replace('\'', "''"),
        identities_2.to_string().replace('\'', "''"),
        settings_3.to_string().replace('\'', "''"),
        identities_3.to_string().replace('\'', "''"),
    );
    schema(path, 29, &sql);
}

#[test]
fn schema_30_repairs_raw_rfc2047_sender_and_alias_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite");
    schema_29(&path);

    let store = SqliteStore::open(&path).unwrap();
    let accounts = store.accounts().unwrap();
    assert_eq!(accounts.len(), 3);

    // Account 1: decoded sender_name, split UTF-8 alias decoded, plain alias kept, blank cleared.
    assert_eq!(accounts[0].settings["sender_name"], "Иван Петров");
    assert_eq!(accounts[0].settings["sync_days"], 30);
    assert_eq!(
        accounts[0].identities,
        vec![
            Identity {
                address: Address {
                    name: Some("Αλίνα".into()),
                    email: "alina@example.com".into(),
                },
            },
            Identity {
                address: Address {
                    name: Some("Plain Support".into()),
                    email: "support@example.com".into(),
                },
            },
            Identity {
                address: Address {
                    name: None,
                    email: "blank@example.com".into(),
                },
            },
        ]
    );

    // Account 2: plain Unicode kept, KOI8-R alias decoded.
    assert_eq!(accounts[1].settings["sender_name"], "Hossam Aḥmad");
    assert_eq!(
        accounts[1].identities[0].address.name.as_deref(),
        Some("Иван")
    );

    // Account 3: empty encoded sender_name removed, other settings kept, malformed alias safe.
    assert!(accounts[2].settings.get("sender_name").is_none());
    assert_eq!(accounts[2].settings["sync_days"], 60);
    assert_eq!(
        accounts[2].identities[0].address.name.as_deref(),
        Some("=?UTF-8?Q?unclosed")
    );
}

#[test]
fn add_and_update_account_decode_rfc2047_sender_and_alias_names() {
    let mut store = SqliteStore::in_memory().unwrap();
    let mut account = imap_account(1);
    account.settings = json!({
        "sync_days": 30,
        "sender_name": "=?UTF-8?B?0JjQstCw0L0=?=",
    });
    account.identities = vec![
        Identity {
            address: Address {
                name: Some("=?ISO-8859-1?Q?Ren=E9?=".into()),
                email: "rene@example.com".into(),
            },
        },
        Identity {
            address: Address {
                name: Some("=?Windows-1251?B?yOLg7Q==?=".into()),
                email: "ivan@example.com".into(),
            },
        },
    ];
    let id = store.add_account(&account).unwrap();
    let saved = store.accounts().unwrap().remove(0);
    assert_eq!(saved.id, id);
    assert_eq!(saved.settings["sender_name"], "Иван");
    assert_eq!(saved.settings["sync_days"], 30);
    assert_eq!(saved.identities[0].address.name.as_deref(), Some("René"));
    assert_eq!(saved.identities[1].address.name.as_deref(), Some("Иван"));

    // Updating with another encoded name decodes on save too.
    let mut updated = saved;
    updated.settings["sender_name"] =
        json!("=?utf-8?Q?=CE=91=CE?= =?utf-8?Q?=BB=CE=AF=CE=BD=CE=B1?=");
    updated.identities[0].address.name = Some("=?UTF-8?Q?___?=".into());
    store.update_accounts(&[updated]).unwrap();

    let reloaded = store.accounts().unwrap().remove(0);
    assert_eq!(reloaded.settings["sender_name"], "Αλίνα");
    assert_eq!(reloaded.identities[0].address.name, None);
}

#[test]
fn a_cut_step_keeps_schema_29_and_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite");
    schema_29(&path);

    let mut conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER stop BEFORE UPDATE ON accounts WHEN OLD.id = 2
         BEGIN SELECT RAISE(ABORT, 'cut'); END;",
    )
    .unwrap();
    assert!(crate::schema::migrate_to(&mut conn, 30).is_err());
    assert_eq!(crate::schema::version(&conn).unwrap(), 29);
    let raw: String = conn
        .query_row(
            "SELECT json_extract(settings, '$.sender_name') FROM accounts WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, "=?UTF-8?B?0JjQstCw0L0g0J/QtdGC0YDQvtCy?=");
}
