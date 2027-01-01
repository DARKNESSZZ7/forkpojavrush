//! The move to Gmail's ids, cut after each store step, and the work it waits for.

use std::collections::HashSet;
use std::sync::Arc;

use hyperbox_core::contract::BoxFuture;
use hyperbox_core::contract::model::{ArchiveMode, Flags, MessageBody};
use hyperbox_core::contract::source::SyncCursor;

use super::super::gmail::{self, GmailCopy, GmailIds, GmailName, GmailRow};
use super::*;

/// The copies by the number in their name: the emails 1, 2 and 3 have the copies "1", "2" and
/// "3", and "13" is one more copy of 1 without a Message-ID. Gmail does not name "4".
struct Ids;

fn email_of(copy: &str) -> Option<u64> {
    match copy {
        "13" => Some(1),
        "4" => None,
        n => n.parse().ok(),
    }
}

impl GmailIds for Ids {
    fn unnamed(
        &self,
        _: Option<&SyncCursor>,
        stored: &[String],
        named: &HashSet<String>,
    ) -> Result<Vec<String>> {
        let open = |id: &&String| !id.starts_with("gm:") && !named.contains(*id);
        Ok(stored.iter().filter(open).cloned().collect())
    }

    fn ask<'a>(&'a self, copies: &'a [String]) -> BoxFuture<'a, Result<Vec<GmailCopy>>> {
        let named = copies.iter().filter_map(|copy| {
            let message = email_of(copy)?;
            let thread = 100;
            Some(GmailCopy {
                copy: copy.clone(),
                message,
                thread,
            })
        });
        let named = named.collect();
        Box::pin(async move { Ok(named) })
    }

    fn rekey(
        &self,
        cursor: Option<&SyncCursor>,
        stored: &[String],
        copies: &[GmailCopy],
    ) -> Result<(Vec<GmailRow>, Option<SyncCursor>)> {
        let row = |old: &String| GmailRow {
            old: old.clone(),
            new: copies.iter().find(|c| c.copy == *old).map(|c| GmailName {
                remote_id: format!("gm:{}", c.message),
                provider_thread: c.thread.to_string(),
            }),
            left: Vec::new(),
        };
        let rows = stored.iter().map(row).collect();
        Ok((rows, cursor.map(|c| SyncCursor(format!("{}+gmail", c.0)))))
    }
}

/// A Gmail Account on mailbox ids: 1 and its copy 13 are in the Inbox and in Work, 2 is starred
/// in the Archive, 3 has no body yet, 4 is a row that Gmail does not name.
async fn before(dir: &Path) -> (State, AccountId) {
    let mut s = open(dir);
    let endpoint = |host: &str| Endpoint {
        host: host.into(),
        port: 993,
        security: Security::Tls,
        user: "omar@example.com".into(),
    };
    let account = Account {
        mail: ServiceConfig::new(
            MailBackend::Imap(endpoint("imap.example.com")),
            CredentialRef::Password,
        ),
        ..outlook()
    };
    let account = s.store.add_account(&account).unwrap();
    let folders = [
        remote("INBOX", "Inbox", Some(FolderRole::Inbox)),
        remote("All", "All Mail", Some(FolderRole::All)),
        remote("Work", "Work", None),
    ];
    let folders = s.store.set_folders(account, &folders).unwrap();
    for (id, n, folder) in [
        ("1", 1, 0),
        ("13", 1, 2),
        ("2", 2, 1),
        ("3", 3, 1),
        ("4", 4, 2),
    ] {
        let raw = String::from_utf8(raw(n)).unwrap();
        let raw = raw.replace("Message-ID: <msg-1@mail.example.com>\r\n", "");
        let (mut meta, mut body) = hyperbox_mime::parse(raw.as_bytes(), account, id, None).unwrap();
        meta.folders = vec![folders[folder].id];
        meta.flags = Flags {
            starred: n == 2,
            ..Flags::default()
        };
        if n == 3 {
            body = MessageBody {
                missing: true,
                ..MessageBody::default()
            };
        }
        s.store.upsert_message(&meta, &body).unwrap();
    }
    s.store
        .set_cursor(account, &SyncCursor("marks".into()))
        .unwrap();
    let ids = s.store.remote_ids(account).unwrap();
    for _ in 0..5 {
        let answer = Ids.ask(&ids).await.unwrap();
        gmail::save_answer(&mut s, account, &ids, &answer).unwrap();
    }
    (s, account)
}

/// What a person has: each email with its row, Thread, Folders, star and body, and the Account.
type Seen = (
    Vec<(String, i64, i64, Vec<String>, bool, Option<String>)>,
    Option<SyncCursor>,
    bool,
    ArchiveMode,
);

fn seen(s: &State, account: AccountId) -> Seen {
    let folders: HashMap<FolderId, String> = (s.store.folders(account).unwrap().into_iter())
        .map(|f| (f.id, f.remote_id))
        .collect();
    let ids = s.store.remote_ids(account).unwrap();
    let mut messages = Vec::new();
    for thread in s.store.threads_for_remote(account, &ids).unwrap() {
        for (meta, body) in s.store.thread(thread).unwrap() {
            let mut on: Vec<_> = meta.folders.iter().map(|f| folders[f].clone()).collect();
            on.sort();
            let starred = meta.flags.starred;
            messages.push((meta.remote_id, meta.id.0, thread.0, on, starred, body.text));
        }
    }
    messages.sort();
    let semantics = crate::local::account(s.store.as_ref(), account)
        .unwrap()
        .semantics;
    let cursor = s.store.cursor(account).unwrap();
    (messages, cursor, semantics.no_folder, semantics.archive)
}

#[tokio::test]
async fn a_move_to_gmail_ids_cut_after_any_store_step_ends_as_one_that_was_not_cut() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, account) = before(dir.path()).await;
    let old = seen(&s, account).0;
    gmail::plan(&mut s, account, &Ids).unwrap();
    finish(&mut s, account).unwrap();
    let reference = seen(&s, account);
    let (messages, cursor, labels, archive) = &reference;
    let ids: Vec<&str> = messages.iter().map(|m| m.0.as_str()).collect();
    assert_eq!(ids, ["4", "gm:1", "gm:2", "gm:3"]);
    assert_eq!(messages[1].3, ["INBOX", "Work"], "the Folders of both rows");
    let row = |id: &str| old.iter().find(|m| m.0 == id).unwrap().1;
    assert_eq!(messages[2].1, row("2"));
    assert!(messages[2].4, "the star stays");
    assert!(messages[1].5.is_some() && messages[2].5.is_some());
    assert_eq!(messages[0].1, row("4"), "a row without a Gmail id stays");
    assert_eq!(*cursor, Some(SyncCursor("marks+gmail".into())));
    assert!(*labels);
    assert_eq!(*archive, ArchiveMode::RemoveInbox);

    let mut cuts = 0;
    for cut in 1.. {
        let dir = tempfile::tempdir().unwrap();
        let (mut s, account) = before(dir.path()).await;
        gmail::plan(&mut s, account, &Ids).unwrap();
        CUT.set(Some(cut));
        let cut_off = finish(&mut s, account);
        CUT.set(None);
        if cut_off.is_ok() {
            break;
        }
        cuts = cut;
        assert!(stage_of(&s.queue, account).unwrap().is_some(), "cut {cut}");
        drop(s);
        let mut s = open(dir.path());
        resume(&mut s).unwrap();
        assert_eq!(seen(&s, account), reference, "cut {cut}");
        assert!(stage_of(&s.queue, account).unwrap().is_none(), "cut {cut}");
    }
    // 4 renames, the Messages, the cursor, the Account record.
    assert_eq!(cuts, 7);
}

/// A plan that was not saved leaves the Account as it was.
#[tokio::test]
async fn a_stop_before_the_plan_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (s, account) = before(dir.path()).await;
    let old = seen(&s, account);
    drop(s);
    let mut s = open(dir.path());
    resume(&mut s).unwrap();
    assert_eq!(seen(&s, account), old);
}

/// Each row of the queue with an old id in it holds the switch back.
#[tokio::test]
async fn the_switch_waits_for_each_kind_of_work() {
    let dir = tempfile::tempdir().unwrap();
    let (s, account) = before(dir.path()).await;
    drop(s);
    let engine = crate::Engine::open(
        Box::new(SqliteStore::open(dir.path().join("mail.sqlite")).unwrap()),
        dir.path().join("queue.sqlite"),
        crate::DEFAULT_UNDO_WINDOW,
    )
    .await
    .unwrap();
    let id = account.0;
    for (add, table) in [
        (
            format!(
                "INSERT INTO action_reconcile (account, remote_id, kind) VALUES ({id}, '1', 'flags')"
            ),
            "action_reconcile",
        ),
        (
            format!(
                "INSERT INTO deletes (account, remote_id, state, place) VALUES ({id}, '1', 'asked', 'Trash')"
            ),
            "deletes",
        ),
    ] {
        let run = |sql: String| {
            engine
                .inner
                .db
                .call(move |s| s.queue.conn.execute_batch(&sql).db())
        };
        run(add).await.unwrap();
        let switched = engine.switch_to_gmail(account, Arc::new(Ids)).await;
        assert!(matches!(switched, Ok(Switched::Waits(_))), "{table}");
        run(format!("DELETE FROM {table}")).await.unwrap();
    }
    let switched = engine.switch_to_gmail(account, Arc::new(Ids)).await;
    assert_eq!(switched, Ok(Switched::Done));
}
