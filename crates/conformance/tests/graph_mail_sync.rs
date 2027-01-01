//! `GraphMail` on the fake Graph mail service: the folder list, the first sync, a
//! second sync from the delta links (adds, changes, moves and deletes), an expired cursor, paging,
//! throttling, a refused sign-in, an interrupted first sync, folders deleted mid-round, and
//! both link forms Graph sends.
use std::collections::{BTreeMap, BTreeSet};

use hyperbox_conformance::gmail::FakeToken;
use hyperbox_conformance::graph_mail::{
    CLIENTS, DRAFTS, Expiry, FakeGraphMail, INBOX, JUNK, PROJECTS, SENT, TOKEN, TRASH,
};
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::FolderRole;
use hyperbox_core::contract::source::{
    Action, Change, Changes, MailSource, RemoteSummary, SyncCursor,
};
use hyperbox_graph::{GraphMail, MailboxLimit};
use serde_json::json;

fn source(fake: &FakeGraphMail) -> GraphMail {
    GraphMail::routed(FakeToken::new(TOKEN), &fake.uri(), &MailboxLimit::new()).unwrap()
}

/// Every call until `more` is false, as one answer: the last one, with all the changes in order.
async fn run(mail: &GraphMail, since: Option<&SyncCursor>, limit: usize) -> Changes {
    let mut changes = Vec::new();
    let mut cursor = since.cloned();
    for _ in 0..1_000 {
        let page = mail.sync(cursor.as_ref(), limit).await.unwrap();
        changes.extend(page.changes);
        if !page.more {
            return Changes {
                changes,
                cursor: page.cursor,
                more: false,
                unopened: page.unopened,
            };
        }
        cursor = Some(page.cursor);
    }
    panic!("the sync never ended");
}

/// The changes and the last cursor of a [`run`] in which every folder opened.
async fn drain(
    mail: &GraphMail,
    since: Option<&SyncCursor>,
    limit: usize,
) -> (Vec<Change>, SyncCursor) {
    let answer = run(mail, since, limit).await;
    assert_eq!(answer.unopened, Vec::<String>::new());
    (answer.changes, answer.cursor)
}

fn summaries(changes: &[Change]) -> Vec<&RemoteSummary> {
    changes
        .iter()
        .filter_map(|c| match c {
            Change::Summary(s) => Some(s),
            _ => None,
        })
        .collect()
}

fn ids(changes: &[Change]) -> Vec<String> {
    summaries(changes)
        .iter()
        .map(|s| s.remote_id.clone())
        .collect()
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

/// `count` messages in `folder`, `{prefix}{n}`, the higher `n` the newer.
fn seed(fake: &FakeGraphMail, folder: &str, prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|n| {
            let id = format!("{prefix}{n:02}");
            let received = format!("2026-11-{:02}T{:02}:00:00Z", 1 + n / 24, n % 24);
            fake.deliver(folder, &id, &format!("Subject {id}"), &received);
            id
        })
        .collect()
}

#[tokio::test]
async fn folders_have_roles_and_children_without_search_folders_or_the_outbox() {
    let fake = FakeGraphMail::start().await;
    let mail = source(&fake);

    let folders = mail.folders().await.unwrap();

    let listed: Vec<(&str, &str, Option<FolderRole>)> = folders
        .iter()
        .map(|f| (f.remote_id.as_str(), f.name.as_str(), f.role))
        .collect();
    assert_eq!(
        listed,
        [
            (INBOX, "Inbox", Some(FolderRole::Inbox)),
            (SENT, "Sent Items", Some(FolderRole::Sent)),
            (DRAFTS, "Drafts", Some(FolderRole::Drafts)),
            (TRASH, "Deleted Items", Some(FolderRole::Trash)),
            (JUNK, "Junk Email", Some(FolderRole::Spam)),
            (PROJECTS, "Projects", None),
            (CLIENTS, "Clients", None),
        ]
    );
    // The well-known names are read once, and a list that did not change is one question.
    fake.take_seen();
    mail.folders().await.unwrap();
    let paths: Vec<String> = fake.take_seen().into_iter().map(|s| s.path).collect();
    assert_eq!(paths, ["/v1.0/me/mailFolders/delta"]);
}

#[tokio::test]
async fn first_sync_gives_every_folder_headers_only_newest_first_with_immutable_ids() {
    let fake = FakeGraphMail::start().await;
    let inbox = seed(&fake, INBOX, "in", 5);
    seed(&fake, SENT, "se", 2);
    seed(&fake, CLIENTS, "cl", 1);
    let mail = source(&fake);

    let (changes, _) = drain(&mail, None, 2).await;

    let got = ids(&changes);
    assert_eq!(
        got.iter().cloned().collect::<BTreeSet<_>>(),
        set(&[
            "in00", "in01", "in02", "in03", "in04", "se00", "se01", "cl00"
        ])
    );
    assert_eq!(got.len(), 8, "no message twice: {got:?}");
    let inbox_order: Vec<&String> = got.iter().filter(|id| id.starts_with("in")).collect();
    let mut newest_first = inbox.clone();
    newest_first.reverse();
    assert_eq!(inbox_order, newest_first.iter().collect::<Vec<_>>());
    // The folders take turns: the first page of every folder comes before the Inbox's last.
    let last_inbox = got.iter().rposition(|id| id.starts_with("in")).unwrap();
    assert!(
        got.iter().position(|id| id == "cl00").unwrap() < last_inbox,
        "{got:?}"
    );

    let first = summaries(&changes)
        .into_iter()
        .find(|s| s.remote_id == "in04")
        .unwrap();
    assert_eq!(first.folders, [INBOX]);
    assert_eq!(first.provider_thread.as_deref(), Some("conv-in04"));
    assert!(!first.arrived && !first.flags.seen);
    let headers = String::from_utf8(first.headers.clone()).unwrap();
    assert!(
        headers.contains("Message-ID: <in04@example.com>\r\n"),
        "{headers}"
    );
    assert!(headers.contains("Subject: Subject in04\r\n"), "{headers}");

    let deltas: Vec<_> = fake
        .take_seen()
        .into_iter()
        .filter(|s| s.path.ends_with("/messages/delta"))
        .collect();
    assert!(!deltas.is_empty());
    for seen in &deltas {
        assert!(
            seen.prefer.contains(r#"IdType="ImmutableId""#),
            "{}",
            seen.prefer
        );
        assert!(
            seen.prefer.contains("odata.maxpagesize=2"),
            "{}",
            seen.prefer
        );
    }
    for first in deltas.iter().filter(|s| !s.query.contains("skiptoken")) {
        let query: BTreeMap<String, String> = url_query(&first.query);
        assert_eq!(query["$orderby"], "receivedDateTime desc");
        let fields: Vec<&str> = query["$select"].split(',').collect();
        assert!(fields.contains(&"internetMessageId"), "{fields:?}");
        assert!(
            !fields.iter().any(|f| *f == "body" || *f == "uniqueBody"),
            "headers only: {fields:?}"
        );
    }
}

fn url_query(query: &str) -> BTreeMap<String, String> {
    reqwest::Url::parse(&format!("http://x/?{query}"))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

#[tokio::test]
async fn second_sync_from_the_delta_links_gives_adds_changes_moves_and_deletes() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 4);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;

    fake.deliver(INBOX, "new", "Fresh", "2026-11-20T09:00:00Z");
    fake.mark_read("in00");
    fake.move_to("in01", CLIENTS);
    fake.delete("in02");
    let (changes, cursor) = drain(&mail, Some(&cursor), 10).await;

    let by_id: BTreeMap<&str, &RemoteSummary> = summaries(&changes)
        .into_iter()
        .map(|s| (s.remote_id.as_str(), s))
        .collect();
    assert!(by_id["new"].arrived, "new mail in the Inbox has arrived");
    assert!(by_id["in00"].flags.seen && !by_id["in00"].arrived);
    assert_eq!(
        by_id["in01"].folders,
        [CLIENTS],
        "the move shows in its new folder"
    );
    assert!(!by_id["in01"].arrived);
    assert!(
        !by_id.contains_key("in03"),
        "an unchanged message does not come again"
    );
    let others: Vec<&Change> = changes
        .iter()
        .filter(|c| !matches!(c, Change::Summary(_)))
        .collect();
    assert_eq!(
        others,
        [
            &Change::Folders {
                remote_id: "in01".into(),
                folders: vec![CLIENTS.into()],
            },
            &Change::Deleted {
                remote_id: "in02".into(),
            },
        ],
        "a move is never a delete"
    );

    // Nothing changed: one delta page per folder and no message.
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert!(changes.is_empty(), "{changes:?}");
}

/// Another app deletes mail from the Inbox, from the Trash where Hyperbox moved it a moment ago,
/// and then all of the Trash.
#[tokio::test]
async fn mail_that_another_app_deletes_goes() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 4);
    let old = seed(&fake, TRASH, "old", 20);
    let mail = source(&fake);
    let (changes, cursor) = drain(&mail, None, 10).await;
    assert_eq!(ids(&changes).len(), 24);
    let deleted = |changes: &[Change]| -> BTreeSet<String> {
        let gone = changes.iter().filter_map(|c| match c {
            Change::Deleted { remote_id } => Some(remote_id.clone()),
            _ => None,
        });
        gone.collect()
    };

    fake.delete("in00");
    for remote_id in ["in01", "in02"] {
        let remote_id = remote_id.into();
        mail.apply(&Action::Trash { remote_id }).await.unwrap();
    }
    fake.delete("in01");
    let (changes, cursor) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(deleted(&changes), set(&["in00", "in01"]));

    fake.delete("in02");
    old.iter().for_each(|id| fake.delete(id));
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    let mut emptied: BTreeSet<String> = old.into_iter().collect();
    emptied.insert("in02".into());
    assert_eq!(deleted(&changes), emptied);
}

#[tokio::test]
async fn a_move_between_folders_is_never_a_delete_whatever_folder_comes_first() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, CLIENTS, "cl", 1);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;

    // Clients is synced after the Inbox: the Inbox gives the message first, then Clients its
    // `@removed`.
    fake.move_to("cl00", INBOX);
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;

    assert!(
        !changes.iter().any(|c| matches!(c, Change::Deleted { .. })),
        "{changes:?}"
    );
    assert!(changes.contains(&Change::Folders {
        remote_id: "cl00".into(),
        folders: vec![INBOX.into()],
    }));
}

#[tokio::test]
async fn an_expired_cursor_is_cursor_expired_and_a_full_sync_gives_all_mail_again() {
    for expiry in [Expiry::Gone, Expiry::SyncStateNotFound] {
        let fake = FakeGraphMail::start().await;
        fake.state().expiry = expiry;
        seed(&fake, INBOX, "in", 3);
        let mail = source(&fake);
        let (_, cursor) = drain(&mail, None, 10).await;

        fake.expire_links();
        let err = mail.sync(Some(&cursor), 10).await.unwrap_err();
        assert!(
            matches!(err, Error::CursorExpired(_)),
            "{expiry:?}: {err:?}"
        );

        let (changes, _) = drain(&mail, None, 10).await;
        assert_eq!(
            ids(&changes).into_iter().collect::<BTreeSet<_>>(),
            set(&["in00", "in01", "in02"])
        );
    }
    // A cursor this source did not make is expired too: never a request with it.
    let fake = FakeGraphMail::start().await;
    let err = source(&fake)
        .sync(Some(&SyncCursor("12345".into())), 10)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::CursorExpired(_)), "{err:?}");
    assert!(fake.take_seen().is_empty());
}

#[tokio::test]
async fn pages_follow_the_server_page_size_and_more_until_the_last_folder_ends() {
    let fake = FakeGraphMail::start().await;
    fake.state().max_page = Some(2);
    seed(&fake, INBOX, "in", 5);
    let mail = source(&fake);

    let mut cursor = None;
    let mut pages: Vec<Changes> = Vec::new();
    loop {
        assert!(pages.len() < 100, "the sync never ended");
        let page = mail.sync(cursor.as_ref(), 100).await.unwrap();
        cursor = Some(page.cursor.clone());
        let more = page.more;
        pages.push(page);
        if !more {
            break;
        }
    }
    let inbox_pages: Vec<usize> = pages
        .iter()
        .map(|p| {
            ids(&p.changes)
                .iter()
                .filter(|id| id.starts_with("in"))
                .count()
        })
        .filter(|&n| n > 0)
        .collect();
    assert_eq!(inbox_pages, [2, 2, 1]);
    // Seven folders: one page for each of the six empty ones, three for the Inbox.
    assert_eq!(pages.len(), 3 + 6);
    let all: Vec<String> = pages.iter().flat_map(|p| ids(&p.changes)).collect();
    assert_eq!(all.len(), 5);
}

#[tokio::test]
async fn a_throttled_page_is_a_server_error_with_its_wait_and_the_same_page_comes_after() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 4);
    let mail = source(&fake);
    let first = mail.sync(None, 2).await.unwrap();
    assert_eq!(ids(&first.changes), ["in03", "in02"]);

    fake.fault(429, Some("1"), Some("ApplicationThrottled"));
    let err = mail.sync(Some(&first.cursor), 2).await.unwrap_err();
    assert!(
        matches!(
            err,
            Error::Server {
                retry_after: Some(1),
                ..
            }
        ),
        "{err:?}"
    );
    fake.fault(503, Some("0"), None);
    let err = mail.sync(Some(&first.cursor), 2).await.unwrap_err();
    assert!(matches!(err, Error::Server { .. }), "{err:?}");

    // The cursor did not move: the next try gives the next folder's page, and the Inbox's
    // second page comes in its turn.
    let (rest, _) = drain(&mail, Some(&first.cursor), 2).await;
    assert_eq!(ids(&rest), ["in01", "in00"]);
}

#[tokio::test]
async fn a_refused_sign_in_refreshes_once_then_stops_as_auth() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 1);
    let token = FakeToken::rotating(&["old-token", TOKEN]);
    let mail = GraphMail::routed(token.clone(), &fake.uri(), &MailboxLimit::new()).unwrap();
    let (changes, _) = drain(&mail, None, 10).await;
    assert_eq!(ids(&changes), ["in00"]);
    assert_eq!(token.invalidated(), ["old-token"]);

    let fake = FakeGraphMail::start().await;
    let token = FakeToken::rotating(&["old-token", "older-token"]);
    let mail = GraphMail::routed(token.clone(), &fake.uri(), &MailboxLimit::new()).unwrap();
    let err = mail.sync(None, 10).await.unwrap_err();
    assert!(matches!(err, Error::Auth(_)), "{err:?}");
    assert_eq!(
        fake.take_seen().len(),
        2,
        "one try and one after the refresh, no more"
    );
}

/// The worst interrupted case of a first sync: cut off mid-way (a failed page, a lost answer, a
/// removal check that fails), then a restart from the saved cursor in a new process. Every
/// message comes, and no saved page gives a message twice.
#[tokio::test]
async fn an_interrupted_first_sync_resumes_with_no_lost_and_no_doubled_messages() {
    let fake = FakeGraphMail::start().await;
    let inbox = seed(&fake, INBOX, "in", 25);
    let clients = seed(&fake, CLIENTS, "cl", 7);
    let limit = 5;

    // What the engine saved: the changes and the cursor of each call that returned.
    let mut saved: Vec<String> = Vec::new();
    let mut cursor: Option<SyncCursor> = None;
    let mail = source(&fake);
    for _ in 0..3 {
        let page = mail.sync(cursor.as_ref(), limit).await.unwrap();
        saved.extend(ids(&page.changes));
        cursor = Some(page.cursor);
    }
    // Cut off: Graph is busy.
    fake.fault(503, Some("0"), None);
    assert!(mail.sync(cursor.as_ref(), limit).await.is_err());
    // An answer lost on the way: the engine never saved it.
    mail.sync(cursor.as_ref(), limit).await.unwrap();
    drop(mail);

    // A new process, from the saved cursor.
    let restarted = source(&fake);
    let (rest, _) = drain(&restarted, cursor.as_ref(), limit).await;
    saved.extend(ids(&rest));

    let expected: BTreeSet<String> = inbox.into_iter().chain(clients).collect();
    assert_eq!(saved.iter().cloned().collect::<BTreeSet<_>>(), expected);
    assert_eq!(
        saved.len(),
        expected.len(),
        "a message came twice: {saved:?}"
    );
}

/// A page link that expired mid-way through a first sync: `CursorExpired`, and the full sync
/// from the start gives every message.
#[tokio::test]
async fn a_first_sync_whose_page_link_expired_starts_again_and_gives_every_message() {
    let fake = FakeGraphMail::start().await;
    let inbox = seed(&fake, INBOX, "in", 6);
    let mail = source(&fake);
    let page = mail.sync(None, 2).await.unwrap();
    assert!(page.more);

    fake.expire_links();
    // The other folders take their turns until the Inbox's page link comes again.
    let mut cursor = page.cursor;
    let err = loop {
        match mail.sync(Some(&cursor), 2).await {
            Ok(page) => {
                assert!(page.more);
                cursor = page.cursor;
            }
            Err(err) => break err,
        }
    };
    assert!(matches!(err, Error::CursorExpired(_)), "{err:?}");
    let (changes, _) = drain(&mail, None, 2).await;
    assert_eq!(
        ids(&changes).into_iter().collect::<BTreeSet<_>>(),
        inbox.into_iter().collect::<BTreeSet<_>>()
    );
}

/// A removal whose check fails ends the call before its cursor: the same page comes again, and
/// the move is not lost.
#[tokio::test]
async fn a_removal_check_that_fails_gives_the_page_again() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 2);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    fake.move_to("in00", TRASH);

    fake.state().failed_message_reads = 1;
    let err = mail.sync(Some(&cursor), 10).await.unwrap_err();
    assert!(matches!(err, Error::Server { .. }), "{err:?}");

    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert!(changes.contains(&Change::Folders {
        remote_id: "in00".into(),
        folders: vec![TRASH.into()],
    }));
    assert!(!changes.iter().any(|c| matches!(c, Change::Deleted { .. })));
}

/// A removal check that gets a 404 with another code than `ErrorItemNotFound` (here a
/// mailbox off REST) is an error, not a delete: the same page comes again and the move shows.
#[tokio::test]
async fn a_removal_check_with_another_404_is_an_error_and_never_a_delete() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 2);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    fake.move_to("in00", TRASH);

    {
        let mut state = fake.state();
        state.failed_message_reads = 1;
        state.message_read_failure = Some((404, "MailboxNotEnabledForRESTAPI"));
    }
    let err = mail.sync(Some(&cursor), 10).await.unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err:?}");

    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert!(changes.contains(&Change::Folders {
        remote_id: "in00".into(),
        folders: vec![TRASH.into()],
    }));
    assert!(!changes.iter().any(|c| matches!(c, Change::Deleted { .. })));

    // `ErrorItemNotFound` is the delete.
    fake.delete("in01");
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert!(changes.contains(&Change::Deleted {
        remote_id: "in01".into(),
    }));
}

/// Graph refuses every read of one message from now on.
fn refuse_message_reads(fake: &FakeGraphMail, status: u16, code: &'static str) {
    let mut state = fake.state();
    state.failed_message_reads = usize::MAX;
    state.message_read_failure = Some((status, code));
}

/// Where the changes leave the message `id`: the folders of its last change.
fn folders_after(changes: &[Change], id: &str) -> Option<Vec<String>> {
    changes.iter().rev().find_map(|c| match c {
        Change::Summary(s) if s.remote_id == id => Some(s.folders.clone()),
        Change::Folders { remote_id, folders } if remote_id == id => Some(folders.clone()),
        _ => None,
    })
}

fn moved(id: &str, from: &str, to: &str) -> Action {
    Action::Move {
        remote_id: id.into(),
        add: vec![to.into()],
        remove: vec![from.into()],
    }
}

/// The sync after a large move of this computer does not look at each message that left.
#[tokio::test]
async fn a_message_that_this_computer_moved_needs_no_look() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 4);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    mail.apply(&moved("in00", INBOX, PROJECTS)).await.unwrap();
    mail.apply(&moved("in01", INBOX, CLIENTS)).await.unwrap();
    let trash = Action::Trash {
        remote_id: "in02".into(),
    };
    mail.apply(&trash).await.unwrap();
    fake.take_seen();

    let (changes, cursor) = drain(&mail, Some(&cursor), 10).await;
    for (id, to) in [("in00", PROJECTS), ("in01", CLIENTS), ("in02", TRASH)] {
        assert_eq!(folders_after(&changes, id), Some(vec![to.to_owned()]));
    }
    let looks = |fake: &FakeGraphMail| {
        let seen = fake.take_seen();
        let looks = seen.iter().filter(|s| s.path.contains("/me/messages/"));
        looks.count()
    };
    assert_eq!(looks(&fake), 0);

    // The next time it leaves the same folder, another device did it.
    let mut cursor = cursor;
    for place in [INBOX, CLIENTS] {
        fake.move_to("in00", place);
        let (changes, next) = drain(&mail, Some(&cursor), 10).await;
        assert_eq!(
            folders_after(&changes, "in00"),
            Some(vec![place.to_owned()])
        );
        assert_eq!(looks(&fake), 1, "{place}");
        cursor = next;
    }
}

/// What another device does after the move of this computer wins, whatever page was read before or
/// between the two.
#[tokio::test]
async fn a_newer_move_of_another_device_wins() {
    let mut runs = tokio::task::JoinSet::new();
    for (from, to) in [(INBOX, PROJECTS), (PROJECTS, INBOX)] {
        for third in [from, CLIENTS] {
            for (own, other) in (0..4).flat_map(|own| (0..4).map(move |other| (own, other))) {
                runs.spawn(newer_move(from, to, third, own, other));
            }
        }
    }
    runs.join_all().await;
}

/// `own` pages come before the move of this computer, `other` ones before the next move.
async fn newer_move(
    from: &'static str,
    to: &'static str,
    third: &'static str,
    own: usize,
    other: usize,
) {
    let fake = FakeGraphMail::start().await;
    fake.deliver(from, "m1", "Moved", "2026-11-20T09:00:00Z");
    let mail = source(&fake);
    let (_, mut cursor) = drain(&mail, None, 10).await;
    // Each folder has a page to give.
    for folder in [INBOX, PROJECTS, CLIENTS] {
        fake.deliver(folder, folder, "New", "2026-11-20T10:00:00Z");
    }
    let mut changes = Vec::new();
    for turn in 0..=own + other {
        if turn == own {
            mail.apply(&moved("m1", from, to)).await.unwrap();
        }
        if turn < own + other {
            let page = mail.sync(Some(&cursor), 10).await.unwrap();
            changes.extend(page.changes);
            cursor = page.cursor;
        }
    }
    fake.move_to("m1", third);
    for _ in 0..2 {
        let (rest, next) = drain(&mail, Some(&cursor), 10).await;
        changes.extend(rest);
        cursor = next;
    }
    assert_eq!(
        folders_after(&changes, "m1"),
        Some(vec![third.to_owned()]),
        "{from} to {to} after {own} pages, then {third} after {other}: {changes:?}"
    );
}

/// Another device took the message on at once, and the folder in between never says so.
#[tokio::test]
async fn the_folder_that_gave_a_message_last_is_asked_not_the_own_move() {
    let fake = FakeGraphMail::start().await;
    fake.deliver(INBOX, "m1", "Moved", "2026-11-20T09:00:00Z");
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    fake.state().silent = Some(PROJECTS);
    fake.deliver(INBOX, "m2", "New", "2026-11-20T10:00:00Z");
    let inbox = mail.sync(Some(&cursor), 10).await.unwrap();
    assert_eq!(ids(&inbox.changes), ["m2"]);
    mail.apply(&moved("m1", INBOX, PROJECTS)).await.unwrap();
    fake.move_to("m1", CLIENTS);
    let mut cursor = inbox.cursor;
    for _ in 0..2 {
        let (changes, next) = drain(&mail, Some(&cursor), 10).await;
        assert_eq!(
            folders_after(&changes, "m1"),
            Some(vec![CLIENTS.to_owned()])
        );
        cursor = next;
    }
}

/// Graph can refuse a message that left a folder (403 `ErrorAccessDenied`) for good. The message
/// leaves that folder and is not deleted, and the round goes on: an error would give the same
/// page for ever.
#[tokio::test]
async fn a_removed_message_graph_refuses_leaves_its_folder_and_the_sync_goes_on() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, JUNK, "ju", 3);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    fake.delete("ju00");
    fake.delete("ju01");
    fake.deliver(CLIENTS, "cl00", "After Junk", "2026-11-20T09:00:00Z");
    refuse_message_reads(&fake, 403, "ErrorAccessDenied");

    let (changes, cursor) = drain(&mail, Some(&cursor), 10).await;
    let left = |id: &str| Change::Folders {
        remote_id: id.into(),
        folders: Vec::new(),
    };
    assert_eq!(changes[..2], [left("ju00"), left("ju01")]);
    assert_eq!(ids(&changes), ["cl00"], "the folder after Junk syncs");

    // The page is done: the next round has the new mail only, and asks for no message.
    fake.deliver(INBOX, "in00", "New", "2026-11-20T10:00:00Z");
    fake.take_seen();
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(ids(&changes), ["in00"]);
    assert_eq!(changes.len(), 1, "{changes:?}");
    let seen = fake.take_seen();
    assert!(!seen.iter().any(|s| s.path.contains("/me/messages/")));
}

/// A refused message that moved is in its new folder at the end, whatever folder comes first.
/// Every page is read by a new `GraphMail`, as after an app stop.
#[tokio::test]
async fn a_moved_message_graph_refuses_is_in_its_new_folder_whatever_folder_comes_first() {
    for (from, to) in [(CLIENTS, INBOX), (INBOX, CLIENTS)] {
        let fake = FakeGraphMail::start().await;
        fake.deliver(from, "m1", "Moved", "2026-11-20T09:00:00Z");
        let (_, mut cursor) = drain(&source(&fake), None, 10).await;
        fake.move_to("m1", to);
        refuse_message_reads(&fake, 403, "ErrorAccessDenied");

        let mut changes = Vec::new();
        loop {
            let page = source(&fake).sync(Some(&cursor), 10).await.unwrap();
            changes.extend(page.changes);
            cursor = page.cursor;
            if !page.more {
                break;
            }
        }
        assert_eq!(
            changes.len(),
            2,
            "both folders report the move: {changes:?}"
        );
        assert_eq!(
            folders_after(&changes, "m1"),
            Some(vec![to.to_owned()]),
            "{from} to {to}: {changes:?}"
        );
    }
}

/// A move made after the old folder's turn: the new folder gives the message in this round, the
/// old one its `@removed` in the next. When the message leaves the new folder too, it is in none.
#[tokio::test]
async fn a_refused_message_stays_in_the_folder_that_gave_it_until_it_leaves_that_one() {
    let fake = FakeGraphMail::start().await;
    fake.deliver(INBOX, "m1", "Moved", "2026-11-20T09:00:00Z");
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    refuse_message_reads(&fake, 403, "ErrorAccessDenied");

    let inbox = mail.sync(Some(&cursor), 10).await.unwrap();
    fake.move_to("m1", CLIENTS);
    let (changes, cursor) = drain(&mail, Some(&inbox.cursor), 10).await;
    assert_eq!(
        folders_after(&changes, "m1"),
        Some(vec![CLIENTS.to_owned()])
    );
    let (changes, cursor) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(
        changes,
        [Change::Folders {
            remote_id: "m1".into(),
            folders: vec![CLIENTS.into()],
        }],
        "the Inbox reports the move"
    );

    fake.delete("m1");
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(folders_after(&changes, "m1"), Some(Vec::new()));
    assert!(!changes.iter().any(|c| matches!(c, Change::Deleted { .. })));
}

/// Only a 403 `ErrorAccessDenied` is about the one message. Any other refusal can be about the
/// mailbox or pass: it is an error, and the same page comes again.
#[tokio::test]
async fn a_removal_check_with_another_refusal_is_an_error() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 1);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    fake.move_to("in00", TRASH);

    for (status, code) in [
        (403, "Authorization_RequestDenied"),
        (403, "Forbidden"),
        (400, "ErrorAccessDenied"),
        (503, "ErrorAccessDenied"),
    ] {
        refuse_message_reads(&fake, status, code);
        let answer = mail.sync(Some(&cursor), 10).await;
        assert!(answer.is_err(), "{status} {code}: {answer:?}");
    }

    fake.state().failed_message_reads = 0;
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(
        folders_after(&changes, "in00"),
        Some(vec![TRASH.to_owned()])
    );
}

/// Two folders deleted for good while one of them has a saved page link (Deleted Items
/// emptied mid-way through a first sync): they leave the cursor, and the sync ends, also after
/// a restart from the saved cursor. The next round does not ask for them.
#[tokio::test]
async fn folders_deleted_mid_round_leave_the_cursor_and_the_sync_ends() {
    let fake = FakeGraphMail::start().await;
    let inbox = seed(&fake, INBOX, "in", 5);
    seed(&fake, PROJECTS, "pr", 5);
    seed(&fake, CLIENTS, "cl", 3);
    let mail = source(&fake);

    // Calls until Projects gave its first page and has a page link.
    let mut cursor = None;
    let mut saved: Vec<String> = Vec::new();
    while !saved.iter().any(|id| id.starts_with("pr")) {
        let page = mail.sync(cursor.as_ref(), 2).await.unwrap();
        assert!(page.more);
        saved.extend(ids(&page.changes));
        cursor = Some(page.cursor);
    }
    fake.delete_folder(PROJECTS);
    fake.delete_folder(CLIENTS);

    let restarted = source(&fake);
    for mail in [&mail, &restarted] {
        let (rest, last) = drain(mail, cursor.as_ref(), 2).await;
        let got: BTreeSet<String> = saved.iter().cloned().chain(ids(&rest)).collect();
        assert!(inbox.iter().all(|id| got.contains(id)), "{got:?}");
        assert!(!ids(&rest).iter().any(|id| id.starts_with("pr")));

        // The next round has the new list, as in the engine: no request to a gone folder.
        mail.folders().await.unwrap();
        fake.take_seen();
        let (changes, _) = drain(mail, Some(&last), 2).await;
        assert!(changes.is_empty(), "{changes:?}");
        let seen = fake.take_seen();
        assert!(
            !seen
                .iter()
                .any(|s| s.path.contains(PROJECTS) || s.path.contains(CLIENTS)),
            "{seen:?}"
        );
    }
}

/// A 404 on the page of a folder that Graph still has (re-review 1, R1): the folder keeps its
/// delta link for the next round, so a delete in it is still given. Dropping the folder would
/// read it from the start and never give the delete.
#[tokio::test]
async fn a_404_on_the_page_of_a_live_folder_keeps_its_link() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 3);
    seed(&fake, SENT, "se", 2);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    fake.delete("se00");

    // The new round: the Inbox first, then Sent, whose page gets a 404 of another kind.
    let inbox = mail.sync(Some(&cursor), 10).await.unwrap();
    fake.fault(404, None, Some("ResourceNotFound"));
    let round = run(&mail, Some(&inbox.cursor), 10).await;
    assert_eq!(round.unopened, [SENT]);
    assert!(round.changes.is_empty(), "{:?}", round.changes);

    let (changes, _) = drain(&mail, Some(&round.cursor), 10).await;
    assert!(
        changes.contains(&Change::Deleted {
            remote_id: "se00".into(),
        }),
        "{changes:?}"
    );
}

/// What Graph can answer about the mail of one folder.
const FOLDER_FAULTS: [(u16, &str); 6] = [
    (403, "ErrorAccessDenied"),
    (400, "ErrorInvalidRequest"),
    (404, "ResourceNotFound"),
    (500, "ErrorInternalServerError"),
    (503, "ErrorMailboxStoreUnavailable"),
    (504, "UnknownError"),
];

/// Graph does not give the mail of `folder` from now on.
fn refuse_folder(fake: &FakeGraphMail, folder: &str, status: u16, code: &'static str) {
    fake.state()
        .refused_folders
        .insert(folder.into(), (status, code));
}

/// Graph does not give the mail of one folder in three rounds: the other folders, also the one
/// after it, get their new mail, and each round names the closed folder. When it opens, its new
/// mail comes from the saved link.
#[tokio::test]
async fn a_folder_graph_does_not_give_does_not_stop_the_others() {
    for (status, code) in FOLDER_FAULTS {
        let fake = FakeGraphMail::start().await;
        for (folder, prefix) in [(INBOX, "in"), (PROJECTS, "pr"), (CLIENTS, "cl")] {
            seed(&fake, folder, prefix, 2);
        }
        let mail = source(&fake);
        let (_, mut cursor) = drain(&mail, None, 10).await;

        refuse_folder(&fake, PROJECTS, status, code);
        fake.deliver(PROJECTS, "pr-new", "Plan", "2026-11-20T10:00:00Z");
        for day in 21..=23 {
            let (inbox, clients) = (format!("in-{day}"), format!("cl-{day}"));
            let received = format!("2026-11-{day}T10:00:00Z");
            fake.deliver(INBOX, &inbox, "News", &received);
            fake.deliver(CLIENTS, &clients, "Offer", &received);
            let round = run(&mail, Some(&cursor), 10).await;
            assert_eq!(ids(&round.changes), [inbox, clients], "{status} {code}");
            assert_eq!(round.unopened, [PROJECTS], "{status} {code}");
            cursor = round.cursor;
        }

        fake.state().refused_folders.clear();
        let (changes, _) = drain(&mail, Some(&cursor), 10).await;
        assert_eq!(ids(&changes), ["pr-new"], "{status} {code}");
    }
}

/// The same answers about the Inbox are an error of the account, in a first sync and in a later
/// one, and its new mail comes from the saved cursor.
#[tokio::test]
async fn an_inbox_graph_does_not_give_is_an_error_of_the_account() {
    for (status, code) in FOLDER_FAULTS {
        let fake = FakeGraphMail::start().await;
        let mail = source(&fake);
        let (_, cursor) = drain(&mail, None, 10).await;

        refuse_folder(&fake, INBOX, status, code);
        fake.deliver(INBOX, "in-new", "News", "2026-11-20T10:00:00Z");
        for since in [None, Some(&cursor)] {
            let answer = mail.sync(since, 10).await;
            assert!(answer.is_err(), "{status} {code}: {answer:?}");
        }

        fake.state().refused_folders.clear();
        let (changes, _) = drain(&mail, Some(&cursor), 10).await;
        assert_eq!(ids(&changes), ["in-new"], "{status} {code}");
    }
}

/// An answer about the account in the turn of any folder ends the sync: a refused sign-in, an
/// app that the tenant did not approve, an expired link, a busy Graph, no connection.
#[tokio::test]
async fn an_answer_about_the_account_in_the_turn_of_a_folder_ends_the_sync() {
    let fake = FakeGraphMail::start().await;
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    // The next turn is the one of Sent.
    let cursor = mail.sync(Some(&cursor), 10).await.unwrap().cursor;

    refuse_folder(&fake, SENT, 401, "InvalidAuthenticationToken");
    let err = mail.sync(Some(&cursor), 10).await.unwrap_err();
    assert!(matches!(err, Error::Auth(_)), "{err:?}");
    refuse_folder(&fake, SENT, 403, "Authorization_RequestDenied");
    let err = mail.sync(Some(&cursor), 10).await.unwrap_err();
    assert!(matches!(err, Error::Blocked { .. }), "{err:?}");
    refuse_folder(&fake, SENT, 410, "syncStateNotFound");
    let err = mail.sync(Some(&cursor), 10).await.unwrap_err();
    assert!(matches!(err, Error::CursorExpired(_)), "{err:?}");
    fake.state().refused_folders.clear();
    fake.fault(429, Some("0"), Some("ApplicationThrottled"));
    let err = mail.sync(Some(&cursor), 10).await.unwrap_err();
    assert!(
        matches!(
            err,
            Error::Server {
                retry_after: Some(0),
                ..
            }
        ),
        "{err:?}"
    );
    let no_server = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let offline = GraphMail::routed(
        FakeToken::new(TOKEN),
        &format!("http://{no_server}"),
        &MailboxLimit::new(),
    )
    .unwrap();
    let err = offline.sync(Some(&cursor), 10).await.unwrap_err();
    assert!(matches!(err, Error::Offline(_)), "{err:?}");
}

/// A folder is closed from the start: the first sync ends without it. Its mail comes when it
/// opens, also after a restart from the saved cursor, each message once.
#[tokio::test]
async fn a_first_sync_ends_without_a_closed_folder_and_its_mail_comes_later() {
    let fake = FakeGraphMail::start().await;
    let inbox = seed(&fake, INBOX, "in", 5);
    seed(&fake, PROJECTS, "pr", 5);
    let mail = source(&fake);

    refuse_folder(&fake, PROJECTS, 403, "ErrorAccessDenied");
    let first = run(&mail, None, 2).await;
    assert_eq!(
        ids(&first.changes).into_iter().collect::<BTreeSet<_>>(),
        inbox.into_iter().collect::<BTreeSet<_>>()
    );
    assert_eq!(first.unopened, [PROJECTS]);

    fake.state().refused_folders.clear();
    for mail in [&mail, &source(&fake)] {
        let (changes, _) = drain(mail, Some(&first.cursor), 2).await;
        assert_eq!(ids(&changes), ["pr04", "pr03", "pr02", "pr01", "pr00"]);
    }
}

/// The worst interrupted case of one folder: it closes after its first page, and Hyperbox starts
/// again. The other pages come when it opens, each message once.
#[tokio::test]
async fn a_folder_that_closes_between_two_pages_gives_the_rest_later() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, PROJECTS, "pr", 5);
    let mail = source(&fake);
    let mut saved: Vec<String> = Vec::new();
    let mut cursor = None;
    while saved.is_empty() {
        let page = mail.sync(cursor.as_ref(), 2).await.unwrap();
        saved.extend(ids(&page.changes));
        cursor = Some(page.cursor);
    }

    refuse_folder(&fake, PROJECTS, 503, "ErrorMailboxStoreUnavailable");
    let closed = run(&mail, cursor.as_ref(), 2).await;
    assert_eq!(closed.unopened, [PROJECTS]);
    saved.extend(ids(&closed.changes));

    fake.state().refused_folders.clear();
    let (rest, _) = drain(&source(&fake), Some(&closed.cursor), 2).await;
    saved.extend(ids(&rest));
    assert_eq!(saved, ["pr04", "pr03", "pr02", "pr01", "pr00"]);
}

/// A message that Graph cannot show now holds back the page of its own folder, and nothing of
/// that page is given. The next round gives it whole.
#[tokio::test]
async fn a_message_that_cannot_be_read_holds_back_only_its_folder() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, PROJECTS, "pr", 2);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    fake.deliver(PROJECTS, "pr-new", "Plan", "2026-11-20T10:00:00Z");
    fake.move_to("pr00", TRASH);
    fake.deliver(CLIENTS, "cl-new", "Offer", "2026-11-20T11:00:00Z");

    refuse_message_reads(&fake, 500, "ErrorInternalServerError");
    let round = run(&mail, Some(&cursor), 10).await;
    assert_eq!(ids(&round.changes), ["pr00", "cl-new"]);
    assert_eq!(round.unopened, [PROJECTS]);

    fake.state().failed_message_reads = 0;
    let (changes, _) = drain(&mail, Some(&round.cursor), 10).await;
    assert_eq!(ids(&changes), ["pr-new"]);
    assert_eq!(
        folders_after(&changes, "pr00"),
        Some(vec![TRASH.to_owned()])
    );
}

/// A folder that refuses its first page with the header list and without it says nothing about
/// the header list: the other folders ask for it.
#[tokio::test]
async fn a_folder_that_refuses_both_first_requests_leaves_the_header_list_to_the_others() {
    let fake = FakeGraphMail::start().await;
    refuse_folder(&fake, SENT, 400, "ErrorInvalidRequest");
    let first = run(&source(&fake), None, 10).await;
    assert_eq!(first.unopened, [SENT]);

    let without: Vec<String> = fake
        .take_seen()
        .into_iter()
        .filter(|s| s.path.ends_with("/messages/delta"))
        .filter(|s| !s.query.contains("internetMessageHeaders"))
        .map(|s| s.path)
        .collect();
    assert_eq!(
        without,
        [format!("/v1.0/me/mailFolders/{SENT}/messages/delta")]
    );
}

/// A closed folder that Graph lists no more leaves the cursor, and no round names it.
#[tokio::test]
async fn a_closed_folder_that_is_deleted_is_not_named() {
    let fake = FakeGraphMail::start().await;
    let mail = source(&fake);
    refuse_folder(&fake, CLIENTS, 403, "ErrorAccessDenied");
    let first = run(&mail, None, 10).await;
    assert_eq!(first.unopened, [CLIENTS]);

    fake.delete_folder(CLIENTS);
    drain(&mail, Some(&first.cursor), 10).await;
}

/// Graph's samples give the key form (`mailfolders('{id}')`), the other tests' fake too; the
/// slash form works as well.
#[tokio::test]
async fn the_slash_form_of_a_page_link_is_followed_too() {
    let fake = FakeGraphMail::start().await;
    fake.state().slash_links = true;
    fake.state().max_page = Some(2);
    seed(&fake, INBOX, "in", 3);
    let mail = source(&fake);
    let (changes, cursor) = drain(&mail, None, 10).await;
    assert_eq!(ids(&changes), ["in02", "in01", "in00"]);

    fake.mark_read("in00");
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(ids(&changes), ["in00"]);
    assert!(fake.take_seen().iter().any(|s| s.path
        == format!("/v1.0/me/mailFolders/{INBOX}/messages/delta")
        && s.query.contains("deltatoken")),);
}

/// One id twice in one page: only the last entry counts, whatever its order.
#[tokio::test]
async fn one_id_twice_in_a_page_counts_once_by_its_last_entry() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 1);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;
    let live = fake.state().messages["in00"].json.clone();
    let removed = json!({ "id": "in00", "@removed": { "reason": "deleted" } });

    // A live entry, then a removal: the check says it is still in the Inbox.
    fake.state().extra_entries = vec![
        (INBOX.into(), live.clone()),
        (INBOX.into(), removed.clone()),
    ];
    let (changes, cursor) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(
        changes,
        [Change::Folders {
            remote_id: "in00".into(),
            folders: vec![INBOX.into()],
        }]
    );

    // A removal, then a live entry: the message, and no removal check.
    fake.state().extra_entries = vec![(INBOX.into(), removed), (INBOX.into(), live)];
    fake.take_seen();
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(ids(&changes), ["in00"]);
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert!(
        !fake
            .take_seen()
            .iter()
            .any(|s| s.path.contains("/me/messages/"))
    );
}

/// Microsoft: a changed item comes with its id and "at least the updated properties". A read mark
/// can come alone, and the message keeps its sender, subject, time and folder.
#[tokio::test]
async fn an_entry_with_only_the_read_mark_gives_the_whole_message() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 1);
    let mail = source(&fake);
    let (first, cursor) = drain(&mail, None, 10).await;
    let mut read = summaries(&first)[0].clone();
    read.flags.seen = true;

    fake.state().messages.get_mut("in00").unwrap().json["isRead"] = true.into();
    fake.state().extra_entries = vec![(INBOX.into(), json!({ "id": "in00", "isRead": true }))];
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(changes, [Change::Summary(read)]);
}

/// The message is gone before the sync reads the rest of it: a delete, not an empty message.
#[tokio::test]
async fn an_entry_with_only_the_read_mark_of_a_gone_message_is_a_delete() {
    let fake = FakeGraphMail::start().await;
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;

    fake.state().extra_entries = vec![(INBOX.into(), json!({ "id": "gone", "isRead": true }))];
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(
        changes,
        [Change::Deleted {
            remote_id: "gone".into()
        }]
    );
}

/// The rest of the message cannot be read now: the page comes again, and no change is lost.
#[tokio::test]
async fn an_entry_whose_message_cannot_be_read_gives_the_page_again() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 1);
    let mail = source(&fake);
    let (_, cursor) = drain(&mail, None, 10).await;

    fake.state().extra_entries = vec![(INBOX.into(), json!({ "id": "in00", "isRead": true }))];
    fake.state().failed_message_reads = 1;
    let error = mail.sync(Some(&cursor), 10).await.unwrap_err();
    assert!(error.is_transient(), "{error:?}");
}

/// `days` days ago, as Graph writes a received time.
fn days_ago(days: i64) -> String {
    jiff::Timestamp::from_second(jiff::Timestamp::now().as_second() - days * 86_400)
        .unwrap()
        .to_string()
}

/// With a window, the first sync of each folder stops at the window edge, a later
/// round from the delta links stays inside it, and `older` gives the mail before the edge,
/// newest first, page by page, only in the listed folders. A cursor made for another window
/// is `CursorExpired`.
#[tokio::test]
async fn a_window_bounds_the_first_sync_and_older_mail_comes_page_by_page() {
    let fake = FakeGraphMail::start().await;
    fake.deliver(INBOX, "new-in", "New in", &days_ago(1));
    fake.deliver(SENT, "new-se", "New sent", &days_ago(2));
    fake.deliver(INBOX, "old-in", "Old in", &days_ago(30));
    fake.deliver(SENT, "old-se", "Old sent", &days_ago(40));
    fake.deliver("hidden-outgoing", "draft", "Outgoing", &days_ago(50));
    let mail = source(&fake).with_window(14);
    assert_eq!(mail.sync_window(), Some(14));

    let (changes, cursor) = drain(&mail, None, 10).await;
    assert_eq!(
        ids(&changes).into_iter().collect::<BTreeSet<_>>(),
        set(&["new-in", "new-se"])
    );
    let first = fake
        .take_seen()
        .into_iter()
        .find(|s| s.path.ends_with("/messages/delta"))
        .unwrap();
    let edge = url_query(&first.query)["$filter"].clone();
    assert!(edge.starts_with("receivedDateTime ge "), "{edge}");

    fake.deliver(INBOX, "newer-in", "Newer", &days_ago(0));
    let (changes, _) = drain(&mail, Some(&cursor), 10).await;
    assert_eq!(ids(&changes), ["newer-in"]);

    let mut older = Vec::new();
    let mut from: Option<SyncCursor> = None;
    for _ in 0..10 {
        let page = mail.older(from.as_ref(), 1).await.unwrap();
        older.extend(ids(&page.changes));
        from = Some(page.cursor);
        if !page.more {
            break;
        }
    }
    assert_eq!(older, ["old-in", "old-se"]);

    let all = source(&fake);
    let (_, unbounded) = drain(&all, None, 10).await;
    assert!(matches!(
        mail.sync(Some(&unbounded), 10).await,
        Err(Error::CursorExpired(_))
    ));
    assert!(matches!(
        all.sync(Some(&cursor), 10).await,
        Err(Error::CursorExpired(_))
    ));
}

/// `folder_page` reads a folder newest first, page by page, to a terminal empty/last
/// page, and resolves the pre-discovery `"INBOX"` fallback.
#[tokio::test]
async fn folder_page_reads_newest_first_and_continues_to_the_end() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 5);
    seed(&fake, SENT, "se", 2);
    let mail = source(&fake);

    let mut got = Vec::new();
    let mut from: Option<SyncCursor> = None;
    let mut pages = 0;
    for _ in 0..10 {
        let page = mail.folder_page(INBOX, from.as_ref(), 2).await.unwrap();
        pages += 1;
        assert!(page.changes.iter().all(|c| matches!(c, Change::Summary(_))));
        got.extend(ids(&page.changes));
        from = Some(page.cursor);
        if !page.more {
            break;
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(got, ["in04", "in03", "in02", "in01", "in00"]);

    // An empty folder ends on the first page.
    let empty = mail.folder_page(PROJECTS, None, 10).await.unwrap();
    assert!(empty.changes.is_empty());
    assert!(!empty.more);

    // Pre-discovery `"INBOX"` fallback resolves Graph's well-known inbox and pages cleanly.
    let first = mail.folder_page("INBOX", None, 2).await.unwrap();
    assert_eq!(ids(&first.changes), ["in04", "in03"]);
    assert!(first.more);
    let second = mail
        .folder_page("INBOX", Some(&first.cursor), 2)
        .await
        .unwrap();
    assert_eq!(ids(&second.changes), ["in02", "in01"]);
    assert!(second.more);
}

/// Wrong-folder, terminal, malformed, foreign and off-folder cursors are
/// `CursorExpired`; key-form `@odata.nextLink` (`mailfolders('{id}')/messages`) is accepted.
#[tokio::test]
async fn folder_page_rejects_bad_cursors_and_accepts_key_form_links() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 3);
    seed(&fake, SENT, "se", 2);
    let mail = source(&fake);

    let first = mail.folder_page(INBOX, None, 2).await.unwrap();
    assert!(first.more);
    // Cursor from INBOX passed to SENT -> CursorExpired.
    assert!(matches!(
        mail.folder_page(SENT, Some(&first.cursor), 2).await,
        Err(Error::CursorExpired(_))
    ));

    // Terminal cursor passed back -> CursorExpired.
    let last = mail
        .folder_page(INBOX, Some(&first.cursor), 2)
        .await
        .unwrap();
    assert!(!last.more);
    assert_eq!(ids(&last.changes), ["in00"]);
    assert!(matches!(
        mail.folder_page(INBOX, Some(&last.cursor), 2).await,
        Err(Error::CursorExpired(_))
    ));

    // Garbage, foreign host, and another folder's link -> CursorExpired.
    for bad in [
        "not json".to_owned(),
        json!({
            "tag": "wrong-tag",
            "folder": INBOX,
            "target": INBOX,
            "next": format!("https://graph.microsoft.com/v1.0/me/mailFolders/{INBOX}/messages?$skip=2"),
        })
        .to_string(),
        json!({
            "tag": "graph-folder1",
            "folder": INBOX,
            "target": INBOX,
            "next": format!("https://evil.example.com/v1.0/me/mailFolders/{INBOX}/messages?$skip=2"),
        })
        .to_string(),
        json!({
            "tag": "graph-folder1",
            "folder": INBOX,
            "target": INBOX,
            "next": format!("https://graph.microsoft.com/v1.0/me/mailFolders/{SENT}/messages?$skip=2"),
        })
        .to_string(),
    ] {
        assert!(
            matches!(
                mail.folder_page(INBOX, Some(&SyncCursor(bad.clone())), 2)
                    .await,
                Err(Error::CursorExpired(_))
            ),
            "{bad}"
        );
    }

    // Key-form nextLink (`mailfolders('{id}')/messages`) works.
    let key_cursor = SyncCursor(
        json!({
            "tag": "graph-folder1",
            "folder": INBOX,
            "target": INBOX,
            "next": format!(
                "https://graph.microsoft.com/v1.0/me/mailfolders('{INBOX}')/messages?$orderby=receivedDateTime+desc&$top=2&$skip=2"
            ),
        })
        .to_string(),
    );
    let page = mail.folder_page(INBOX, Some(&key_cursor), 2).await.unwrap();
    assert_eq!(ids(&page.changes), ["in00"]);
    assert!(!page.more);
}

/// A refused `internetMessageHeaders` field retries once without it; missing folder
/// maps to `NotFound`; non-item 404 maps to retryable `Server`; 403 maps to `Blocked`.
#[tokio::test]
async fn folder_page_falls_back_on_refused_headers_and_maps_errors() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 2);
    fake.state().refused_fields = vec!["internetMessageHeaders"];
    let mail = source(&fake).with_consent_page(std::sync::Arc::new(|| {
        Some("https://login.microsoftonline.com/common/adminconsent?client_id=test".into())
    }));

    let page = mail.folder_page(INBOX, None, 10).await.unwrap();
    assert_eq!(ids(&page.changes), ["in01", "in00"]);

    fake.state().refused_fields.clear();

    // Deleted folder -> NotFound.
    let err = mail
        .folder_page("no-such-folder", None, 10)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err:?}");

    // Passing 404 (not ErrorItemNotFound) -> Server (retryable).
    fake.fault(404, None, Some("ResourceNotFound"));
    let err = mail.folder_page(INBOX, None, 10).await.unwrap_err();
    assert!(matches!(err, Error::Server { .. }), "{err:?}");

    // 403 ErrorAccessDenied -> Blocked(AdminConsent) with consent page.
    fake.fault(403, None, Some("ErrorAccessDenied"));
    let err = mail.folder_page(INBOX, None, 10).await.unwrap_err();
    assert!(
        matches!(
            err,
            Error::Blocked {
                reason: hyperbox_core::contract::Blocked::AdminConsent,
                help: Some(_),
            }
        ),
        "{err:?}"
    );
}

/// The recheck of refused changes is the first step of each sync: a message that Graph does not
/// show now is left out for the next sync, and the others are confirmed. An answer about the
/// account ends it.
#[tokio::test]
async fn recheck_actions_leaves_out_a_message_graph_does_not_show() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 2);
    let mail = source(&fake);
    let both = ["in00".to_owned(), "in01".to_owned()];
    for (status, code) in FOLDER_FAULTS {
        refuse_message_reads(&fake, status, code);
        fake.state().failed_message_reads = 1;
        let confirmed = mail.recheck_actions(&both).await.unwrap();
        assert!(
            confirmed.iter().all(|c| matches!(
                c,
                Change::Flags { remote_id, .. } | Change::Folders { remote_id, .. }
                    if remote_id == "in01"
            )),
            "{status} {code}: {confirmed:?}"
        );
        assert_eq!(
            folders_after(&confirmed, "in01"),
            Some(vec![INBOX.to_owned()]),
            "{status} {code}"
        );
    }

    fake.fault(503, Some("0"), None);
    let err = mail.recheck_actions(&both).await.unwrap_err();
    assert!(matches!(err, Error::Server { .. }), "{err:?}");
}

/// `recheck_members` confirms moved messages (flags + folder) and deleted messages,
/// never turns a non-item 404 into a delete, and stops at the first error.
#[tokio::test]
async fn recheck_members_confirms_state_and_stops_at_first_error() {
    let fake = FakeGraphMail::start().await;
    seed(&fake, INBOX, "in", 3);
    fake.move_to("in00", SENT);
    fake.mark_read("in00");
    fake.delete("in01");
    let mail = source(&fake);

    let confirmed = mail
        .recheck_members(&["in00".into(), "in01".into()])
        .await
        .unwrap();
    assert!(
        confirmed.iter().any(|c| matches!(
            c,
            Change::Flags { remote_id, flags } if remote_id == "in00" && flags.seen
        )),
        "{confirmed:?}"
    );
    assert!(
        confirmed.contains(&Change::Folders {
            remote_id: "in00".into(),
            folders: vec![SENT.into()],
        }),
        "{confirmed:?}"
    );
    assert!(
        confirmed.contains(&Change::Deleted {
            remote_id: "in01".into(),
        }),
        "{confirmed:?}"
    );

    // Non-item 404 must be a retryable Server error, never a blind delete.
    fake.fault(404, None, Some("ResourceNotFound"));
    let err = mail.recheck_members(&["in02".into()]).await.unwrap_err();
    assert!(matches!(err, Error::Server { .. }), "{err:?}");

    // Stops at the first error: 3 ids, fault on first -> only 1 request sent.
    fake.take_seen();
    fake.fault(503, None, Some("ServiceUnavailable"));
    let err = mail
        .recheck_members(&["in00".into(), "in01".into(), "in02".into()])
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Server { .. }), "{err:?}");
    assert_eq!(fake.take_seen().len(), 1);
}
