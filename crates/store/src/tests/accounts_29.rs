//! Schema 29 (contract v24): a store of schema 28 gets the two values of the semantics that
//! `labels` was, and its Gmail labels get their parents, their own names and their rights. The
//! first start without a network shows what the next sync gives. A cut step leaves schema 28.
use hyperbox_core::contract::model::Folder;
use hyperbox_core::contract::source::FolderRights;
use hyperbox_core::folder_path::{Paths, nest};
use rusqlite::Connection;

use super::accounts_16::schema;
use super::*;

const GMAIL: i64 = 1;
const GOOGLE_IMAP: i64 = 2;
const FASTMAIL: i64 = 3;
const OUTLOOK: i64 = 4;
const IMAP: i64 = 5;

/// One account of each kind with the JSON that schema 28 has, each with the same labels or
/// folders below its Inbox.
fn schema_28(path: &std::path::Path) {
    let backend =
        |json: &str| format!(r#"{{"backend":{json},"credential":"password","discovered":null}}"#);
    let endpoint = r#"{"host":"imap.example.com","port":993,"security":"tls","user":"me"}"#;
    let labels = r#"{"labels":true,"archive":"remove_inbox","max_connections":4,"poll":60}"#;
    let folders = r#"{"labels":false,"archive":"move_to_archive","max_connections":4,"poll":60}"#;
    let accounts = [
        (GMAIL, "google", backend(r#""gmail_rest""#), labels),
        (
            GOOGLE_IMAP,
            "google",
            backend(&format!(r#"{{"imap":{endpoint}}}"#)),
            labels,
        ),
        (
            FASTMAIL,
            "fastmail",
            backend(r#"{"jmap":{"session":"https://jmap.example.com/session"}}"#),
            folders,
        ),
        (
            OUTLOOK,
            "microsoft",
            backend(r#""graph""#),
            r#"{"labels":false,"archive":"move_to_archive","max_connections":3,"poll":120}"#,
        ),
        (
            IMAP,
            "generic",
            backend(&format!(r#"{{"imap":{endpoint}}}"#)),
            folders,
        ),
    ];
    let mut sql = String::new();
    for (id, profile, mail, semantics) in accounts {
        sql += &format!(
            "INSERT INTO accounts(id, address, name, tone, settings, profile, identities, mail,
                submit, calendar, semantics)
             VALUES ({id}, 'me{id}@example.com', 'A{id}', 1, '{{}}', '{profile}', '[]', '{mail}',
                '{}', 'null', '{semantics}');",
            backend(r#""gmail_rest""#)
        );
    }
    for id in [GMAIL, GOOGLE_IMAP, FASTMAIL, OUTLOOK, IMAP] {
        sql += &format!(
            "INSERT INTO folders(account, remote_id, name, role) VALUES
                ({id}, 'INBOX', 'Inbox', 'inbox'),
                ({id}, 'SENT', 'Sent', 'sent'),
                ({id}, 'DRAFT', 'Drafts', 'drafts'),
                ({id}, 'CATEGORY_SOCIAL', 'Social', NULL),
                ({id}, 'Label_1', 'Work/Clients', NULL),
                ({id}, 'Label_2', 'Work', NULL),
                ({id}, 'Label_3', 'Work/Clients/2026/North', NULL),
                ({id}, 'Label_4', 'Home/2026', NULL),
                ({id}, 'Label_5', 'Work/', NULL);"
        );
    }
    schema(path, 28, &sql);
}

fn open() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite");
    schema_28(&path);
    let store = SqliteStore::open(&path).unwrap();
    (dir, store)
}

fn paths(folders: &[Folder]) -> Vec<String> {
    let paths = Paths::new(folders);
    folders.iter().map(|f| paths.of(f)).collect()
}

#[test]
fn each_account_gets_both_values_of_labels() {
    let (_dir, store) = open();
    let semantics: Vec<_> = store
        .accounts()
        .unwrap()
        .into_iter()
        .map(|a| a.semantics)
        .collect();
    let jmap = MailSemantics {
        many_folders: true,
        ..MailSemantics::folders()
    };
    let outlook = MailSemantics {
        max_connections: 3,
        poll: std::time::Duration::from_secs(120),
        ..MailSemantics::folders()
    };
    assert_eq!(
        semantics,
        [
            MailSemantics::gmail(),
            MailSemantics::gmail(),
            jmap,
            outlook,
            MailSemantics::folders(),
        ]
    );
    let old: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM accounts WHERE json_type(semantics, '$.labels') IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old, 0);
}

#[test]
fn a_gmail_label_gets_the_parent_that_the_next_sync_gives() {
    let (_dir, mut store) = open();
    let account = AccountId(GMAIL);
    let system = FolderRights {
        add_folder: false,
        rename: false,
        delete: false,
        ..FolderRights::all()
    };
    let of_gmail = FolderRights {
        add_mail: false,
        ..system
    };
    let label = |id: &str, name: &str, role, rights| RemoteFolder {
        rights,
        ..folder(id, name, role)
    };
    let mut list = [
        label("INBOX", "Inbox", Some(FolderRole::Inbox), system),
        label("SENT", "Sent", Some(FolderRole::Sent), of_gmail),
        label("DRAFT", "Drafts", Some(FolderRole::Drafts), of_gmail),
        label("CATEGORY_SOCIAL", "Social", None, system),
        folder("Label_1", "Work/Clients", None),
        folder("Label_2", "Work", None),
        folder("Label_3", "Work/Clients/2026/North", None),
        folder("Label_4", "Home/2026", None),
        folder("Label_5", "Work/", None),
    ];
    nest(&mut list[4..]);

    let offline = store.folders(account).unwrap();

    let names: Vec<&str> = offline[4..].iter().map(|f| &*f.name).collect();
    assert_eq!(
        names,
        ["Clients", "Work", "2026/North", "Home/2026", "Work/"]
    );
    assert_eq!(store.set_folders(account, &list).unwrap(), offline);
    assert_eq!(
        paths(&offline)[4..],
        [
            "Work/Clients",
            "Work",
            "Work/Clients/2026/North",
            "Home/2026",
            "Work/"
        ]
    );
}

#[test]
fn the_folders_of_other_accounts_stay_as_they_were() {
    let (_dir, store) = open();
    for id in [GOOGLE_IMAP, FASTMAIL, OUTLOOK, IMAP] {
        let folders = store.folders(AccountId(id)).unwrap();
        for folder in &folders {
            // Gmail puts the mail in these two, over IMAP too.
            let from_gmail = id == GOOGLE_IMAP
                && matches!(folder.role, Some(FolderRole::Sent | FolderRole::Drafts));
            assert_eq!(
                folder,
                &Folder {
                    parent: None,
                    holds_mail: true,
                    hidden: false,
                    order: None,
                    rights: FolderRights {
                        add_mail: !from_gmail,
                        ..FolderRights::all()
                    },
                    ..folder.clone()
                }
            );
        }
        let names: Vec<&str> = folders[4..].iter().map(|f| &*f.name).collect();
        let before = [
            "Work/Clients",
            "Work",
            "Work/Clients/2026/North",
            "Home/2026",
            "Work/",
        ];
        assert_eq!(names, before, "account {id}");
    }
}

#[test]
fn a_cut_step_keeps_schema_28_and_every_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mail.sqlite");
    schema_28(&path);
    let mut conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER stop BEFORE UPDATE OF name ON folders WHEN NEW.name = '2026/North'
         BEGIN SELECT RAISE(ABORT, 'cut'); END;",
    )
    .unwrap();
    assert!(crate::schema::migrate_to(&mut conn, 29).is_err());
    assert_eq!(crate::schema::version(&conn).unwrap(), 28);
    let kept: i64 = conn
        .query_row(
            "SELECT count(*) FROM folders f JOIN accounts a ON a.id = f.account
             WHERE f.name = 'Work/Clients' AND json_type(a.semantics, '$.labels') IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 5);
    assert!(conn.prepare("SELECT parent FROM folders").is_err());
}
