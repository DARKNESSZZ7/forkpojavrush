//! The folder list of `GraphMail` on the fake Graph mail service: the parents, the folders that
//! are not for mail, the refusals that must not stop an account or shorten its list, and the
//! number of requests.

use hyperbox_conformance::gmail::FakeToken;
use hyperbox_conformance::graph_mail::{
    CLIENTS, FakeFolder, FakeGraphMail, INBOX, OUTBOX, PROJECTS, TOKEN, TRASH, personal_folders,
};
use hyperbox_core::contract::model::FolderRole;
use hyperbox_core::contract::source::{FolderRights, MailSource, RemoteFolder, SyncCursor};
use hyperbox_core::contract::{Error, Result};
use hyperbox_graph::{GraphMail, MailboxLimit};
use serde_json::json;

fn source(fake: &FakeGraphMail) -> GraphMail {
    GraphMail::routed(FakeToken::new(TOKEN), &fake.uri(), &MailboxLimit::new()).unwrap()
}

/// The mailbox of [`personal_folders`].
async fn personal() -> (FakeGraphMail, GraphMail) {
    let fake = FakeGraphMail::start().await;
    fake.state().folders = personal_folders();
    fake.state().folder_page = 100;
    let mail = source(&fake);
    (fake, mail)
}

/// The path of each folder, in the order of the alphabet.
fn tree(folders: &[RemoteFolder]) -> Vec<String> {
    let path = |folder: &RemoteFolder| {
        let mut names = vec![folder.name.as_str()];
        let mut parent = folder.parent.as_ref();
        while let Some(id) = parent {
            let above = folders.iter().find(|f| f.remote_id == *id);
            let above = above.expect("a parent that is in the list");
            names.push(&above.name);
            assert!(names.len() < 20, "a circle");
            parent = above.parent.as_ref();
        }
        names.reverse();
        names.join("/")
    };
    let mut paths: Vec<String> = folders.iter().map(path).collect();
    paths.sort();
    paths
}

/// The paths of the mailbox of [`personal_folders`], as Outlook on the web shows them.
const PERSONAL: [&str; 16] = [
    "Deleted Items",
    "Drafts",
    "INBOX",
    "INBOX/Sent Items",
    "INBOX/Travel",
    "INBOX/Travel/2026",
    "Inbox",
    "Junk Email",
    "Mailspring",
    "Mailspring (1)",
    "Mailspring (1)/Snoozed",
    "Mailspring/Snoozed",
    "Sent Items",
    "Snoozed",
    "Work",
    "Work/2026",
];

/// The folders that show when Graph does not give the classes.
const NOT_MAIL: [&str; 6] = [
    "Calendar",
    "Calendar/Birthdays",
    "Contacts",
    "Journal",
    "Notes",
    "Tasks",
];

fn without(paths: &[&str], gone: &[&str]) -> Vec<String> {
    let kept = paths.iter().filter(|p| !gone.contains(p));
    kept.map(|p| p.to_string()).collect()
}

/// `paths` and `more`, in the order of the alphabet.
fn with(paths: &[&str], more: &[&str]) -> Vec<String> {
    let mut all: Vec<String> = paths.iter().chain(more).map(|p| p.to_string()).collect();
    all.sort();
    all
}

async fn listed(mail: &GraphMail) -> Vec<String> {
    tree(&mail.folders().await.unwrap())
}

/// The paths of the requests since the last look, after `mailFolders`.
fn asked(fake: &FakeGraphMail) -> Vec<String> {
    let seen = fake.take_seen().into_iter();
    seen.map(|s| s.path.replace("/v1.0/me/mailFolders", ""))
        .collect()
}

/// The requests for classes since the last look.
fn expand(fake: &FakeGraphMail) -> usize {
    let seen = fake.take_seen().into_iter();
    seen.filter(|s| s.query.contains("expand")).count()
}

fn full_lists(asked: &[String]) -> usize {
    asked.iter().filter(|p| p.is_empty()).count()
}

#[tokio::test]
async fn the_list_is_the_one_of_outlook_on_the_web() {
    let (fake, mail) = personal().await;
    let folders = mail.folders().await.unwrap();
    assert_eq!(tree(&folders), PERSONAL);
    assert_eq!(folders[0].remote_id, INBOX, "the Inbox is first");

    let of = |id: &str| folders.iter().find(|f| f.remote_id == id).unwrap();
    for id in [INBOX, "f-snoozed", TRASH] {
        let known = FolderRights {
            rename: false,
            delete: false,
            ..FolderRights::all()
        };
        assert_eq!(of(id).rights, known, "{id}");
    }
    assert_eq!(of("f-travel").rights, FolderRights::all());
    assert_eq!(of("f-snoozed").role, None);
    for f in &folders {
        assert_eq!((f.order, f.hidden, f.holds_mail), (None, false, true));
    }
    let expand = fake.take_seen();
    let expand = expand.iter().filter(|s| s.query.contains("expand"));
    assert!(expand.clone().count() > 0);
    assert!(expand.clone().all(|s| !s.path.ends_with("/delta")));
}

#[tokio::test]
async fn refused_classes_do_not_stop_the_list_and_are_asked_once() {
    for refusal in [(400, "ErrorInvalidRequest"), (403, "ErrorAccessDenied")] {
        let (fake, mail) = personal().await;
        fake.state().refused_expand = Some(refusal);
        let all = NOT_MAIL;
        assert_eq!(listed(&mail).await, with(&PERSONAL, &all), "{refusal:?}");
        assert_eq!(expand(&fake), 1);
        fake.state()
            .folders
            .push(FakeFolder::new("f-new", "New", None));
        assert_eq!(listed(&mail).await.len(), PERSONAL.len() + all.len() + 1);
        fake.state().refused_expand = None;
        for _ in 0..3 {
            mail.folders().await.unwrap();
        }
        assert_eq!(expand(&fake), 0, "the session remembers it");
    }
}

#[tokio::test]
async fn one_server_error_on_the_classes_is_over_with_the_next_sync() {
    for status in [500, 502, 504] {
        let (fake, mail) = personal().await;
        fake.state().refused_expand = Some((status, "ErrorInternalServerError"));
        assert_eq!(listed(&mail).await, with(&PERSONAL, &NOT_MAIL), "{status}");
        fake.state().refused_expand = None;
        // Nothing changed on the server: the delta says "same".
        assert_eq!(listed(&mail).await, PERSONAL, "{status}");
        asked(&fake);
        assert_eq!(listed(&mail).await, PERSONAL);
        assert_eq!(asked(&fake), ["/delta"]);
    }
}

#[tokio::test]
async fn a_server_error_that_stays_costs_two_requests_an_hour() {
    let fake = FakeGraphMail::start().await;
    fake.state().folders = vec![
        FakeFolder::new(INBOX, "Inbox", None).known_as("inbox"),
        FakeFolder::new("f-tasks", "Tasks", None).of_class("IPF.Task"),
    ];
    fake.state().refused_expand = Some((500, "ErrorInternalServerError"));
    let mail = source(&fake);
    let all = ["Inbox", "Tasks"];
    // The first list and the next one ask.
    for _ in 0..2 {
        assert_eq!(listed(&mail).await, all);
        assert_eq!(expand(&fake), 1);
    }
    for _ in 0..60 {
        assert_eq!(listed(&mail).await, all);
        assert_eq!(asked(&fake), ["/delta"]);
    }
    assert_eq!(listed(&mail).await, all);
    assert_eq!(
        asked(&fake),
        ["/delta", "", ""],
        "the list with and without"
    );
    listed(&mail).await;
    assert_eq!(asked(&fake), ["/delta"], "it rests again");
}

#[tokio::test]
async fn classes_that_graph_refuses_later_stay_known() {
    let (fake, mail) = personal().await;
    assert_eq!(listed(&mail).await, PERSONAL);
    fake.state().refused_expand = Some((500, "ErrorInternalServerError"));
    fake.state()
        .folders
        .push(FakeFolder::new("f-new", "New", None));
    assert_eq!(listed(&mail).await, with(&PERSONAL, &["New"]));
}

#[tokio::test]
async fn a_busy_graph_or_a_refused_sign_in_is_no_refusal_of_the_classes() {
    let (fake, mail) = personal().await;
    fake.state().refused_expand = Some((503, "ServiceUnavailable"));
    let busy = mail.folders().await;
    assert!(matches!(busy, Err(Error::Server { .. })), "{busy:?}");
    fake.state().refused_expand = Some((401, "InvalidAuthenticationToken"));
    let out = mail.folders().await;
    assert!(matches!(out, Err(Error::Auth(_))), "{out:?}");
    fake.state().refused_expand = None;
    assert_eq!(listed(&mail).await, PERSONAL);
}

#[tokio::test]
async fn only_a_class_that_is_not_for_mail_hides_a_folder() {
    let (fake, mail) = personal().await;
    {
        let mut state = fake.state();
        let top = |id: &str, class| FakeFolder::new(id, id, None).of_class(class);
        state.folders.extend([
            top("Letters", "ipf.TASK"),
            top("Near", "IPF.Taskforce"),
            top("Own", "IPF.Vendor.Thing"),
            top("Imap", "IPF.Imap"),
            FakeFolder::new("None", "None", None),
            FakeFolder::new(
                "Mail in a calendar",
                "Mail in a calendar",
                Some("f-calendar"),
            ),
        ]);
        // A folder with a known name stays, whatever its class says.
        for folder in &mut state.folders {
            if [INBOX, TRASH, "f-snoozed"].contains(&folder.id.as_str()) {
                folder.class = Some("IPF.Task");
            }
        }
    }
    let more = ["Imap", "Near", "None", "Own"];
    assert_eq!(listed(&mail).await, with(&PERSONAL, &more));
}

#[tokio::test]
async fn an_outbox_that_graph_does_not_name_is_left_out_at_the_top_only() {
    let (fake, mail) = personal().await;
    {
        let mut state = fake.state();
        state
            .folders
            .push(FakeFolder::new("f-own-outbox", "Outbox", Some("f-work")));
        state
            .folders
            .push(FakeFolder::new("f-caps", "OUTBOX", None));
    }
    let more = ["OUTBOX", "Work/Outbox"];
    assert_eq!(listed(&mail).await, with(&PERSONAL, &more));

    // Graph knows the name: a second folder with this name is one that a person made.
    let fake = FakeGraphMail::start().await;
    fake.state().folders.iter_mut().for_each(|f| {
        if f.id == OUTBOX {
            f.name = "Postausgang".into();
        }
    });
    fake.state()
        .folders
        .push(FakeFolder::new("f-own-outbox", "Outbox", None));
    let paths = listed(&source(&fake)).await;
    assert!(paths.contains(&"Outbox".to_string()), "{paths:?}");
    assert!(!paths.contains(&"Postausgang".to_string()), "{paths:?}");
}

#[tokio::test]
async fn a_refused_look_for_snoozed_or_the_chats_does_not_stop_the_list() {
    let (fake, mail) = personal().await;
    fake.state().refused_names.extend([
        ("scheduled", (400, "ErrorInvalidIdMalformed")),
        ("conversationhistory", (500, "ErrorInternalServerError")),
    ]);
    let more = ["Conversation History"];
    assert_eq!(listed(&mail).await, with(&PERSONAL, &more));
}

#[tokio::test]
async fn a_change_of_the_tree_is_seen_and_nothing_else_reads_the_list() {
    let (fake, mail) = personal().await;
    assert_eq!(listed(&mail).await, PERSONAL);
    let first = asked(&fake);
    assert!(full_lists(&first) > 0);

    assert_eq!(listed(&mail).await, PERSONAL);
    assert_eq!(asked(&fake), ["/delta"], "nothing changed");

    let edit = |change: &dyn Fn(&mut FakeFolder)| {
        let mut state = fake.state();
        let folder = state.folders.iter_mut().find(|f| f.id == "f-travel-2026");
        change(folder.unwrap());
    };
    let moved = without(&PERSONAL, &["INBOX/Travel/2026"]);
    let moved: Vec<&str> = moved.iter().map(String::as_str).collect();

    edit(&|f| f.parent = Some("f-mailspring".into()));
    assert_eq!(listed(&mail).await, with(&moved, &["Mailspring/2026"]));
    edit(&|f| f.name = "2027".into());
    assert_eq!(listed(&mail).await, with(&moved, &["Mailspring/2027"]));
    asked(&fake);

    let travel = fake
        .state()
        .folders
        .iter()
        .position(|f| f.id == "f-travel-2026");
    let folder = fake.state().folders.remove(travel.unwrap());
    assert_eq!(listed(&mail).await, moved);
    assert_eq!(listed(&mail).await, moved);
    fake.state().folders.push(folder);
    assert_eq!(listed(&mail).await, with(&moved, &["Mailspring/2027"]));
    assert_eq!(full_lists(&asked(&fake)), 2, "one list for each change");
}

#[tokio::test]
async fn new_mail_that_changes_the_counts_reads_no_list() {
    let (fake, mail) = personal().await;
    fake.state().counts_in_delta = true;
    mail.folders().await.unwrap();
    asked(&fake);
    for n in 0..3 {
        fake.deliver("f-travel", &format!("m{n}"), "Hi", "2026-12-01T10:00:00Z");
        assert_eq!(listed(&mail).await, PERSONAL);
        assert_eq!(asked(&fake), ["/delta"]);
    }
}

#[tokio::test]
async fn a_change_during_the_list_comes_at_the_next_one() {
    let (fake, mail) = personal().await;
    mail.folders().await.unwrap();
    // The list fails after the delta gave the change: the next list still has it.
    fake.state()
        .folders
        .push(FakeFolder::new("f-new", "New", None));
    fake.state().refused_expand = Some((503, "ServiceUnavailable"));
    assert!(mail.folders().await.is_err());
    fake.state().refused_expand = None;
    assert_eq!(listed(&mail).await, with(&PERSONAL, &["New"]));
}

#[tokio::test]
async fn a_refused_delta_never_stops_the_list_and_rests() {
    for refusal in [
        (403, "ErrorQuotaExceeded"),
        (400, "BadRequest"),
        (500, "ErrorInternalServerError"),
        (410, "syncStateNotFound"),
    ] {
        let (fake, mail) = personal().await;
        fake.state().refused_folder_delta = Some(refusal);
        for _ in 0..3 {
            assert_eq!(listed(&mail).await, PERSONAL, "{refusal:?}");
        }
        assert_eq!(deltas(&asked(&fake)), 1, "one question, not one a list");
    }
}

fn deltas(asked: &[String]) -> usize {
    asked.iter().filter(|p| *p == "/delta").count()
}

#[tokio::test]
async fn a_refused_delta_is_asked_again_after_an_hour_of_lists() {
    let fake = FakeGraphMail::start().await;
    fake.state().folders.retain(|f| f.id == INBOX);
    fake.state().refused_folder_delta = Some((403, "ErrorQuotaExceeded"));
    let mail = source(&fake);
    mail.folders().await.unwrap();
    fake.state().refused_folder_delta = None;
    asked(&fake);
    for _ in 0..60 {
        mail.folders().await.unwrap();
    }
    assert_eq!(deltas(&asked(&fake)), 0);
    mail.folders().await.unwrap();
    assert_eq!(deltas(&asked(&fake)), 1);
    mail.folders().await.unwrap();
    assert_eq!(asked(&fake), ["/delta"]);
}

#[tokio::test]
async fn an_old_delta_link_gives_a_new_one_with_the_list() {
    let (fake, mail) = personal().await;
    mail.folders().await.unwrap();
    fake.expire_links();
    fake.state()
        .folders
        .push(FakeFolder::new("f-new", "New", None));
    assert_eq!(listed(&mail).await, with(&PERSONAL, &["New"]));
    asked(&fake);
    assert_eq!(listed(&mail).await, with(&PERSONAL, &["New"]));
    assert_eq!(asked(&fake), ["/delta"]);

    // A link that Graph refuses later: a full list, and no question at the next one.
    fake.state().refused_folder_delta = Some((403, "ErrorQuotaExceeded"));
    fake.state().folders.retain(|f| f.id != "f-new");
    assert_eq!(listed(&mail).await, PERSONAL);
    asked(&fake);
    assert_eq!(listed(&mail).await, PERSONAL);
    assert!(!asked(&fake).contains(&"/delta".to_string()));
}

/// Another folder changed, so the list is read again.
fn change_the_list(fake: &FakeGraphMail) {
    fake.state()
        .folders
        .push(FakeFolder::new("f-new", "New", None));
}

#[tokio::test]
async fn a_folder_whose_children_are_refused_keeps_them() {
    for refusal in [
        (403, "ErrorAccessDenied"),
        (500, "ErrorInternalServerError"),
        (404, "ErrorOther"),
    ] {
        let (fake, mail) = personal().await;
        mail.folders().await.unwrap();
        change_the_list(&fake);
        fake.state()
            .refused_children
            .insert("f-imported".into(), refusal);
        assert_eq!(
            listed(&mail).await,
            with(&PERSONAL, &["New"]),
            "{refusal:?}"
        );

        // The list was not whole: the next one is read too, with the change that nobody saw.
        fake.state().folders.retain(|f| f.id != "f-imported-sent");
        mail.folders().await.unwrap();
        fake.state().refused_children.clear();
        let gone = without(
            &with(&PERSONAL, &["New"])
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            &["INBOX/Sent Items"],
        );
        assert_eq!(listed(&mail).await, gone);
        // The delta tells the last change once more.
        assert_eq!(listed(&mail).await, gone);
        asked(&fake);
        assert_eq!(listed(&mail).await, gone);
        assert_eq!(asked(&fake), ["/delta"]);
    }
}

#[tokio::test]
async fn a_folder_that_moved_out_of_a_refused_one_is_in_its_new_place() {
    let (fake, mail) = personal().await;
    mail.folders().await.unwrap();
    {
        let mut state = fake.state();
        let travel = state.folders.iter_mut().find(|f| f.id == "f-travel");
        travel.unwrap().parent = Some("f-work".into());
        let refusal = (403, "ErrorAccessDenied");
        state.refused_children.insert("f-imported".into(), refusal);
    }
    let gone = without(&PERSONAL, &["INBOX/Travel", "INBOX/Travel/2026"]);
    let gone: Vec<&str> = gone.iter().map(String::as_str).collect();
    let paths = with(&gone, &["Work/Travel", "Work/Travel/2026"]);
    assert_eq!(listed(&mail).await, paths);
}

#[tokio::test]
async fn a_first_list_with_a_refused_folder_fails_and_says_the_truth() {
    let (fake, mail) = personal().await;
    let refusal = (403, "ErrorAccessDenied");
    fake.state()
        .refused_children
        .insert("f-imported".into(), refusal);
    let refused = mail.folders().await;
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
}

#[tokio::test]
async fn a_folder_that_goes_during_the_list_is_gone_with_its_children() {
    let (fake, mail) = personal().await;
    let gone = without(
        &PERSONAL,
        &[
            "INBOX",
            "INBOX/Sent Items",
            "INBOX/Travel",
            "INBOX/Travel/2026",
        ],
    );
    let not_found = (404, "ErrorItemNotFound");
    fake.state()
        .refused_children
        .insert("f-imported".into(), not_found);
    assert_eq!(listed(&mail).await, gone, "the first list");
    change_the_list(&fake);
    let gone: Vec<&str> = gone.iter().map(String::as_str).collect();
    assert_eq!(listed(&mail).await, with(&gone, &["New"]));
}

#[tokio::test]
async fn a_list_without_the_inbox_is_an_error() {
    let (fake, mail) = personal().await;
    let hide = |hidden: bool| {
        let mut state = fake.state();
        let inbox = state.folders.iter_mut().find(|f| f.id == INBOX);
        inbox.unwrap().hidden = hidden;
    };
    hide(true);
    let first = mail.folders().await;
    assert!(matches!(first, Err(Error::Server { .. })), "{first:?}");
    hide(false);
    assert_eq!(listed(&mail).await, PERSONAL);
    hide(true);
    change_the_list(&fake);
    let later = mail.folders().await;
    assert!(matches!(later, Err(Error::Server { .. })), "{later:?}");

    // A lookup that finds no Inbox is not kept.
    let (fake, mail) = personal().await;
    let missing = (404, "ErrorItemNotFound");
    fake.state().refused_names.insert("inbox", missing);
    assert!(mail.folders().await.is_err());
    fake.state().refused_names.clear();
    assert_eq!(listed(&mail).await, PERSONAL);
}

#[tokio::test]
async fn a_wrong_value_in_a_row_does_not_stop_the_list() {
    let (fake, mail) = personal().await;
    let odd = |id: &str, field, value| {
        let mut state = fake.state();
        let folder = state.folders.iter_mut().find(|f| f.id == id).unwrap();
        folder.odd.push((field, value));
    };
    odd("f-imported", "childFolderCount", json!("3"));
    odd("f-travel", "childFolderCount", json!(null));
    odd("f-travel", "parentFolderId", json!(7));
    odd("f-work", "singleValueExtendedProperties", json!("IPF.Task"));
    assert_eq!(listed(&mail).await, PERSONAL);

    odd("f-work", "displayName", json!({}));
    change_the_list(&fake);
    let folders = mail.folders().await.unwrap();
    let work = folders.iter().find(|f| f.remote_id == "f-work").unwrap();
    assert_eq!(work.name, "");
}

#[tokio::test]
async fn two_folders_in_each_other_end_the_list() {
    let (fake, mail) = personal().await;
    let odd = |id: &str, value: &str| {
        let mut state = fake.state();
        let folder = state.folders.iter_mut().find(|f| f.id == id).unwrap();
        folder.odd.push(("id", json!(value)));
    };
    // The child of "Mailspring" says that it is "Work", and the child of "Work" is "Mailspring".
    odd("f-mailspring-snoozed", "f-work");
    odd("f-work-2026", "f-mailspring");
    let folders = mail.folders().await.unwrap();
    let of = |id: &str| folders.iter().find(|f| f.remote_id == id).unwrap();
    assert_eq!(
        (&of("f-work").parent, &of("f-mailspring").parent),
        (&None, &None)
    );
    tree(&folders);
}

#[tokio::test]
async fn an_archive_that_outlook_makes_later_gets_its_role() {
    let (fake, mail) = personal().await;
    mail.folders().await.unwrap();
    asked(&fake);
    fake.state()
        .folders
        .push(FakeFolder::new("f-archive", "Archive", None).known_as("archive"));
    let role = |folders: Result<Vec<RemoteFolder>>| {
        let folders = folders.unwrap().into_iter();
        let mut archive = folders.filter(|f| f.remote_id == "f-archive");
        archive.next().unwrap()
    };
    let archive = role(mail.folders().await);
    assert_eq!(archive.role, Some(FolderRole::Archive));
    assert!(!archive.rights.rename);
    assert!(asked(&fake).contains(&"/archive".to_string()));
    change_the_list(&fake);
    assert_eq!(role(mail.folders().await).role, Some(FolderRole::Archive));
    assert!(!asked(&fake).contains(&"/archive".to_string()));
}

/// Every page until `more` is false.
async fn sync(mail: &GraphMail, mut cursor: Option<SyncCursor>) -> SyncCursor {
    mail.folders().await.unwrap();
    loop {
        let page = mail.sync(cursor.as_ref(), 50).await.unwrap();
        if !page.more {
            return page.cursor;
        }
        cursor = Some(page.cursor);
    }
}

/// A sync where nothing changed asks one question about the folders, and the pages of older
/// mail ask none. Without the delta the list of this mailbox is 6 requests (the top level and
/// 5 folders with folders inside).
#[tokio::test]
async fn a_sync_reads_the_list_once_and_only_after_a_change() {
    let fake = FakeGraphMail::start().await;
    {
        let mut state = fake.state();
        state.folder_page = 100;
        for n in 1..5 {
            let (id, below) = (format!("f-p{n}"), format!("f-c{n}"));
            state.folders.push(FakeFolder::new(&id, &id, None));
            state
                .folders
                .push(FakeFolder::new(&below, &below, Some(&id)));
        }
    }
    for n in 0..9 {
        fake.deliver(PROJECTS, &format!("m{n}"), "Hi", "2020-12-01T10:00:00Z");
    }
    let mail = source(&fake).with_window(30);
    let cursor = sync(&mail, None).await;
    let about_folders = |paths: &[String]| {
        let of_mail = |p: &str| p.contains("messages");
        paths.iter().filter(|p| !of_mail(p)).count()
    };
    asked(&fake);

    let cursor = sync(&mail, Some(cursor)).await;
    let quiet = asked(&fake);
    let mut from = None;
    for _ in 0..3 {
        let page = mail.older(from.as_ref(), 3).await.unwrap();
        assert_eq!(page.changes.len(), 3);
        from = Some(page.cursor);
    }
    let older = asked(&fake);
    let list = about_folders(&quiet);
    println!(
        "a sync without a change: {} requests, {list} for the list; three older pages: {}",
        quiet.len(),
        older.len()
    );
    // One question about the folders, and one about the mail of each.
    let folders = mail.folders().await.unwrap().len();
    assert_eq!((list, quiet.len()), (1, 1 + folders));
    assert_eq!(older.len(), 3);
    asked(&fake);

    fake.state().refused_folder_delta = Some((400, "BadRequest"));
    sync(&mail, Some(cursor)).await;
    assert_eq!(about_folders(&asked(&fake)), 1 + 6, "one list, not two");
}

#[tokio::test]
async fn the_folders_of_the_sync_are_the_ones_of_the_last_list() {
    let fake = FakeGraphMail::start().await;
    let mail = source(&fake);
    fake.deliver(CLIENTS, "m1", "Hi", "2026-12-01T10:00:00Z");
    // Without a list, the sync reads one.
    let first = mail.sync(None, 50).await.unwrap();
    assert!(!first.cursor.0.is_empty());
    asked(&fake);
    let keys = mail.message_keys(None).await.unwrap();
    assert!(keys.next.is_some() || keys.keys.len() == 1);
    assert_eq!(full_lists(&asked(&fake)), 0);
}
