//! A Thread that moves to a Folder, on each account type: which of its Messages move, what each
//! one leaves, and the undo. Then the same for a Thread that gets one more Folder or leaves one.

use std::time::Duration;

use hyperbox_conformance::engine::*;
use hyperbox_conformance::mail::*;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::{
    Account, Flags, FolderId, FolderRole, MailBackend, MessageMeta, ProfileId, ThreadId,
};
use hyperbox_core::contract::source::{Action, Change, RemoteFolder};
use hyperbox_sync::{Change as Local, Moved, filed};

const OFFLINE: Error = Error::Offline(String::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Imap,
    Outlook,
    GmailApi,
    GmailImap,
    Fastmail,
    Proton,
}
use Kind::*;

const ONE_FOLDER: [Kind; 2] = [Imap, Outlook];
const MANY_FOLDERS: [Kind; 3] = [GmailApi, GmailImap, Fastmail];

fn every_kind() -> impl Iterator<Item = Kind> {
    ONE_FOLDER.into_iter().chain(MANY_FOLDERS)
}

fn account(kind: Kind) -> Account {
    let on = |backend| {
        let mut account = imap_account();
        account.mail.backend = backend;
        account
    };
    match kind {
        Imap => imap_account(),
        Proton => Account {
            profile: ProfileId::Proton,
            ..imap_account()
        },
        Outlook => on(MailBackend::Graph),
        GmailApi => gmail_account(),
        GmailImap => google_imap_account(),
        Fastmail => {
            let mut account = on(MailBackend::Jmap {
                session: "https://jmap.example.com/session".into(),
            });
            account.semantics.many_folders = true;
            account
        }
    }
}

/// One Thread. Message `n` is `m<n>` on the server.
struct Mail {
    t: Setup,
    thread: ThreadId,
    count: usize,
}

impl Mail {
    /// `mail` names the folders of each Message ("INBOX, Work"); one in Drafts is a draft.
    async fn new(kind: Kind, mail: &[&str]) -> Self {
        let messages = (1..).zip(mail).map(|(n, folders)| {
            let folders: Vec<&str> = folders.split(", ").collect();
            let flags = Flags {
                draft: folders.contains(&"Drafts"),
                ..Flags::default()
            };
            new(n, &folders, flags, Some("t-1"))
        });
        Self::of(kind, messages.collect()).await
    }

    async fn of(kind: Kind, messages: Vec<Change>) -> Self {
        Self::among(kind, imap_folders(), messages).await
    }

    async fn among(kind: Kind, mut folders: Vec<RemoteFolder>, messages: Vec<Change>) -> Self {
        folders.extend([
            folder("Drafts", "Drafts", Some(FolderRole::Drafts)),
            folder("Spam", "Spam", Some(FolderRole::Spam)),
            folder("All", "All Mail", Some(FolderRole::All)),
            folder("Starred", "Starred", Some(FolderRole::Starred)),
            folder("Work", "Work", None),
            folder("Labels/Blue", "Labels/Blue", None),
            folder("Labels/Red", "Labels/Red", None),
        ]);
        Self::with(kind, folders, messages).await
    }

    async fn with(kind: Kind, folders: Vec<RemoteFolder>, messages: Vec<Change>) -> Self {
        let fake = Fake::new(folders);
        let count = messages.len();
        fake.page(messages, "c1", false);
        let t = setup(account(kind), fake).await;
        t.start();
        run_for(1).await;
        let account = t.account;
        let ids: Vec<String> = (1..=count).map(|n| format!("m{n}")).collect();
        let threads = t
            .engine
            .read(move |s| s.threads_for_remote(account, &ids))
            .await
            .unwrap();
        assert_eq!(threads.len(), 1, "one thread");
        Self {
            t,
            thread: threads[0],
            count,
        }
    }

    async fn move_to(&self, to: &str, from: Option<&str>) -> Vec<Moved> {
        let to = self.t.folder_id(to).await;
        let from = match from {
            Some(from) => Some(self.t.folder_id(from).await),
            None => None,
        };
        let moved = self.t.engine.move_thread(self.thread, to, from).await;
        moved.unwrap()
    }

    /// Adds the Thread to the Folder `add`, or takes it out of `remove`.
    async fn file(&self, add: &[&str], remove: &[&str]) -> Result<Vec<Moved>, Error> {
        let mut ids = [Vec::new(), Vec::new()];
        for (ids, names) in ids.iter_mut().zip([add, remove]) {
            for name in names {
                ids.push(self.t.folder_id(name).await);
            }
        }
        let [add, remove] = ids;
        let thread = self.thread;
        self.local(Local::Folders {
            thread,
            add,
            remove,
        })
        .await
    }

    async fn local(&self, change: Local) -> Result<Vec<Moved>, Error> {
        self.t.engine.change(vec![change]).await.unwrap().remove(0)
    }

    /// Undoes an archive or a change of Folders.
    async fn take_back(&self, messages: Vec<Moved>) {
        let back = Local::Back { to: None, messages };
        self.local(back).await.unwrap();
    }

    async fn undo(&self, to: &str, moved: &[Moved]) -> Result<(), Error> {
        let to = self.t.folder_id(to).await;
        self.t.engine.move_back(to, moved.to_vec()).await
    }

    async fn messages(&self) -> Vec<MessageMeta> {
        let thread = self.thread;
        let messages = self.t.engine.read(move |s| s.thread(thread)).await.unwrap();
        messages.into_iter().map(|(m, _)| m).collect()
    }

    async fn names(&self, ids: &[FolderId]) -> String {
        let account = self.t.account;
        let folders = self.t.engine.read(move |s| s.folders(account)).await;
        let folders = folders.unwrap();
        let name = |id: &FolderId| folders.iter().find(|f| f.id == *id).unwrap();
        sorted(ids.iter().map(|id| name(id).remote_id.clone()).collect())
    }

    /// The folders of each Message in the store.
    async fn here(&self) -> Vec<String> {
        let mut here = vec!["gone".to_owned(); self.count];
        for m in self.messages().await {
            let n: usize = m.remote_id[1..].parse().unwrap();
            here[n - 1] = self.names(&m.folders).await;
        }
        here
    }

    /// The folders of each Message on the server.
    fn on_the_server(&self) -> Vec<String> {
        let script = self.t.fake.script();
        (1..=self.count)
            .map(|n| sorted(script.server[&format!("m{n}")].folders.clone()))
            .collect()
    }

    fn sent(&self) -> Vec<Action> {
        self.t.fake.script().applied.clone()
    }

    /// Each change of `moved` as `m1: -INBOX +Travel`.
    async fn report(&self, moved: &[Moved]) -> Vec<String> {
        let messages = self.messages().await;
        let mut report = Vec::new();
        for m in moved {
            let meta = messages.iter().find(|meta| meta.id == m.message).unwrap();
            let (left, got) = (self.names(&m.left).await, self.names(&m.got).await);
            report.push(change(&meta.remote_id, &left, &got));
        }
        report
    }
}

fn change(remote_id: &str, left: &str, got: &str) -> String {
    let part = |sign: &str, names: &str| match names {
        "" => String::new(),
        names => format!(" {sign}{names}"),
    };
    format!("{remote_id}:{}{}", part("-", left), part("+", got))
}

/// Each move that the server got, as in [`Mail::report`].
fn moves(actions: &[Action]) -> Vec<String> {
    let describe = |action: &Action| match action {
        Action::Move {
            remote_id,
            add,
            remove,
        } => change(remote_id, &sorted(remove.clone()), &sorted(add.clone())),
        other => panic!("{other:?}"),
    };
    actions.iter().map(describe).collect()
}

fn sorted(mut names: Vec<String>) -> String {
    names.sort();
    names.join(", ")
}

fn move_(remote_id: &str, add: &[&str], remove: &[&str]) -> Action {
    Action::Move {
        remote_id: remote_id.into(),
        add: add.iter().map(|s| s.to_string()).collect(),
        remove: remove.iter().map(|s| s.to_string()).collect(),
    }
}

/// Moves the Thread `mail` to the first name of `way`, out of the second one, and then undoes it.
/// `changes` ("m1: -INBOX +Travel") are what the call answers and what the server gets.
async fn check(
    kind: Kind,
    mail: &[&str],
    way: (&str, Option<&str>),
    after: &[&str],
    changes: &[&str],
) {
    let (to, from) = way;
    let case = format!("{kind:?}: {mail:?} to {to} from {from:?}");
    let m = Mail::new(kind, mail).await;
    let moved = m.move_to(to, from).await;
    assert_eq!(m.report(&moved).await, changes, "{case}");
    assert_eq!(m.here().await, after, "{case}");
    run_for(1).await;
    assert_eq!(moves(&m.sent()), changes, "{case}");
    assert_eq!(m.on_the_server(), after, "{case}, on the server");

    if !moved.is_empty() {
        m.undo(to, &moved).await.unwrap();
    }
    let before: Vec<String> = mail.iter().map(|m| (*m).to_owned()).collect();
    assert_eq!(m.here().await, before, "{case}, after the undo");
    run_for(1).await;
    assert_eq!(m.on_the_server(), before, "{case}, the undo on the server");
}

const TRAVEL: (&str, Option<&str>) = ("Travel", None);

// A received Message, the reply in Sent, a deleted Message and a draft, moved out of a search.

#[tokio::test(start_paused = true)]
async fn imap_moves_the_received_mail_only() {
    check(
        Imap,
        &["INBOX", "Sent", "Trash", "Drafts"],
        TRAVEL,
        &["Travel", "Sent", "Trash", "Drafts"],
        &["m1: -INBOX +Travel"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn outlook_moves_the_received_mail_only() {
    check(
        Outlook,
        &["Work", "Sent", "Trash", "Drafts"],
        TRAVEL,
        &["Travel", "Sent", "Trash", "Drafts"],
        &["m1: -Work +Travel"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_gmail_api_takes_the_thread_out_of_the_inbox_only() {
    check(
        GmailApi,
        &["INBOX, Work", "Sent", "Trash", "Drafts"],
        TRAVEL,
        &["Travel, Work", "Sent, Travel", "Trash", "Drafts"],
        &["m1: -INBOX +Travel", "m2: +Travel"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn gmail_over_imap_takes_the_thread_out_of_the_inbox_only() {
    check(
        GmailImap,
        &["All, INBOX, Work", "All, Sent", "Trash", "All, Drafts"],
        TRAVEL,
        &[
            "All, Travel, Work",
            "All, Sent, Travel",
            "Trash",
            "All, Drafts",
        ],
        &["m1: -INBOX +Travel", "m2: +Travel"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn fastmail_takes_the_thread_out_of_the_inbox_only() {
    check(
        Fastmail,
        &["INBOX, Work", "Sent", "Trash", "Drafts"],
        TRAVEL,
        &["Travel, Work", "Sent, Travel", "Trash", "Drafts"],
        &["m1: -INBOX +Travel", "m2: +Travel"],
    )
    .await;
}

/// Each Message outside Sent, Trash and Spam moves, from the folder that it is in.
#[tokio::test(start_paused = true)]
async fn mail_of_one_thread_in_different_folders_moves_together() {
    let mail = ["INBOX", "Archive", "Work", "Spam"];
    for kind in ONE_FOLDER {
        check(
            kind,
            &mail,
            TRAVEL,
            &["Travel", "Travel", "Travel", "Spam"],
            &[
                "m1: -INBOX +Travel",
                "m2: -Archive +Travel",
                "m3: -Work +Travel",
            ],
        )
        .await;
    }
    // Here a Message keeps its other folders, also the only one.
    for kind in MANY_FOLDERS {
        check(
            kind,
            &mail,
            TRAVEL,
            &["Travel", "Archive, Travel", "Travel, Work", "Spam"],
            &["m1: -INBOX +Travel", "m2: +Travel", "m3: +Travel"],
        )
        .await;
    }
}

/// Gmail has an archived Message in All Mail only: no server lets it leave that.
#[tokio::test(start_paused = true)]
async fn mail_that_is_only_in_all_mail_moves() {
    for kind in every_kind() {
        check(
            kind,
            &["All", "All, Starred", "Trash"],
            TRAVEL,
            &["All, Travel", "All, Starred, Travel", "Trash"],
            &["m1: +Travel", "m2: +Travel"],
        )
        .await;
    }
}

/// The server deletes what stays in Trash or Spam, so the mail leaves it on each account type.
#[tokio::test(start_paused = true)]
async fn deleted_mail_moves_when_nothing_else_is_left() {
    for kind in every_kind() {
        check(
            kind,
            &["Trash", "Spam"],
            TRAVEL,
            &["Travel", "Travel"],
            &["m1: -Trash +Travel", "m2: -Spam +Travel"],
        )
        .await;
    }
    // Also in Trash and in another folder: Gmail keeps its labels there.
    for kind in MANY_FOLDERS.into_iter().chain([Imap]) {
        check(
            kind,
            &["Trash, Work"],
            TRAVEL,
            &["Travel, Work"],
            &["m1: -Trash +Travel"],
        )
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn sent_mail_moves_when_nothing_else_is_left() {
    for kind in ONE_FOLDER {
        check(
            kind,
            &["Sent", "Sent", "Drafts"],
            TRAVEL,
            &["Travel", "Travel", "Drafts"],
            &["m1: -Sent +Travel", "m2: -Sent +Travel"],
        )
        .await;
    }
    for kind in MANY_FOLDERS {
        check(
            kind,
            &["Sent", "Sent", "Drafts"],
            TRAVEL,
            &["Sent, Travel", "Sent, Travel", "Drafts"],
            &["m1: +Travel", "m2: +Travel"],
        )
        .await;
    }
}

/// Mail in Sent and in another folder too is not only sent mail.
#[tokio::test(start_paused = true)]
async fn sent_mail_in_another_folder_counts_as_kept() {
    // The person sent it to themselves.
    check(
        Imap,
        &["INBOX, Sent", "Sent"],
        TRAVEL,
        &["Sent, Travel", "Sent"],
        &["m1: -INBOX +Travel"],
    )
    .await;
    for kind in MANY_FOLDERS {
        check(
            kind,
            &["Sent, Work", "Trash"],
            TRAVEL,
            &["Sent, Travel, Work", "Trash"],
            &["m1: +Travel"],
        )
        .await;
    }
}

/// Deleted mail goes before the reply in Sent.
#[tokio::test(start_paused = true)]
async fn deleted_mail_with_a_reply_moves_out_of_trash() {
    let mail = ["Trash", "Sent"];
    for kind in ONE_FOLDER {
        let changes = ["m1: -Trash +Travel"];
        check(kind, &mail, TRAVEL, &["Travel", "Sent"], &changes).await;
    }
    for kind in MANY_FOLDERS {
        let changes = ["m1: -Trash +Travel", "m2: +Travel"];
        check(kind, &mail, TRAVEL, &["Travel", "Sent, Travel"], &changes).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_draft_never_moves() {
    // Its Thread has no other mail: "nothing changed" would say that it is in Travel already.
    for kind in every_kind() {
        let m = Mail::new(kind, &["Drafts"]).await;
        let (travel, drafts) = (m.t.folder_id("Travel").await, m.t.folder_id("Drafts").await);
        for from in [None, Some(drafts)] {
            let answer = m.t.engine.move_thread(m.thread, travel, from).await;
            assert!(matches!(answer, Err(Error::Invalid(_))), "{kind:?}");
        }
        run_for(1).await;
        assert_eq!(m.here().await, ["Drafts"], "{kind:?}");
        assert!(m.sent().is_empty(), "{kind:?}");
    }
    // The person can hide the Drafts label from IMAP: Gmail then has it in All Mail only.
    let draft = Flags {
        draft: true,
        ..Flags::default()
    };
    let received = new(1, &["INBOX", "All"], Flags::default(), Some("t-1"));
    let messages = vec![received, new(2, &["All"], draft, Some("t-1"))];
    let m = Mail::of(GmailImap, messages).await;
    m.move_to("Travel", None).await;
    assert_eq!(m.here().await, ["All, Travel", "All"]);
    // The person discarded this one: it goes with the deleted thread.
    for kind in every_kind() {
        let m = Mail::new(kind, &["INBOX", "Drafts"]).await;
        m.t.engine.trash(m.thread).await.unwrap();
        let moved = m.move_to("INBOX", Some("Trash")).await;
        assert_eq!(moved.len(), 2, "{kind:?}");
        assert_eq!(m.here().await, ["INBOX", "INBOX"], "{kind:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn mail_that_is_in_the_folder_already_did_not_change() {
    for kind in every_kind() {
        for from in [None, Some("Travel")] {
            check(kind, &["Travel"], ("Travel", from), &["Travel"], &[]).await;
        }
    }
    // It leaves the Inbox: that is a change.
    for kind in MANY_FOLDERS.into_iter().chain([Imap]) {
        check(
            kind,
            &["INBOX, Travel"],
            TRAVEL,
            &["Travel"],
            &["m1: -INBOX"],
        )
        .await;
    }
}

/// A Message in shared folders of an IMAP server is a copy in each: only the Inbox copy goes.
#[tokio::test(start_paused = true)]
async fn an_imap_message_in_several_folders_leaves_only_the_inbox() {
    check(
        Imap,
        &["INBOX, Work"],
        TRAVEL,
        &["Travel, Work"],
        &["m1: -INBOX +Travel"],
    )
    .await;
    check(
        Imap,
        &["Archive, Work"],
        TRAVEL,
        &["Archive, Travel, Work"],
        &["m1: +Travel"],
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn from_a_folder_the_mail_in_it_moves() {
    let mail = ["Work", "INBOX", "Sent", "Trash", "Drafts"];
    let way = ("Travel", Some("Work"));
    for kind in ONE_FOLDER {
        check(
            kind,
            &mail,
            way,
            &["Travel", "INBOX", "Sent", "Trash", "Drafts"],
            &["m1: -Work +Travel"],
        )
        .await;
    }
    for kind in MANY_FOLDERS {
        check(
            kind,
            &mail,
            way,
            &["Travel", "INBOX, Travel", "Sent, Travel", "Trash", "Drafts"],
            &["m1: -Work +Travel", "m2: +Travel", "m3: +Travel"],
        )
        .await;
    }
    // A deleted Message moves from Trash also when the thread has other mail.
    for kind in every_kind() {
        let m = Mail::new(kind, &["Trash", "INBOX"]).await;
        m.move_to("Travel", Some("Trash")).await;
        assert_eq!(m.here().await[0], "Travel", "{kind:?}");
    }
}

/// Gmail fills Sent and All Mail itself, and another app can empty a folder that the screen still
/// shows: the Thread moves as from a search.
#[tokio::test(start_paused = true)]
async fn a_folder_that_the_mail_cannot_leave_counts_as_none() {
    for (kind, from) in [
        (GmailApi, "Sent"),
        (GmailImap, "Sent"),
        (GmailImap, "All"),
        (Imap, "All"),
        (Imap, "Starred"),
        (Fastmail, "Starred"),
    ] {
        let m = Mail::new(kind, &["All, INBOX, Starred", "Sent"]).await;
        m.move_to("Travel", Some(from)).await;
        assert_eq!(m.here().await[0], "All, Starred, Travel", "{kind:?} {from}");
    }
    for kind in every_kind() {
        let m = Mail::new(kind, &["INBOX"]).await;
        m.move_to("Travel", Some("Work")).await;
        assert_eq!(m.here().await, ["Travel"], "{kind:?}");
    }
}

/// A Message in Spam or Trash shows in no other folder. Fastmail keeps the folders that the move
/// does not name, so it leaves them all; on Gmail the label hides them, and "Not spam" finds them
/// again.
#[tokio::test(start_paused = true)]
async fn mail_that_goes_to_spam_or_trash_shows_only_there() {
    let mail = ["INBOX, Work", "Sent"];
    for to in ["Spam", "Trash"] {
        for from in [None, Some("INBOX"), Some("Work")] {
            check(
                Fastmail,
                &mail,
                (to, from),
                &[to, "Sent"],
                &[&format!("m1: -INBOX, Work +{to}")],
            )
            .await;
        }
        for kind in [GmailApi, GmailImap] {
            check(
                kind,
                &mail,
                (to, None),
                &[
                    &sorted(vec![to.into(), "Work".into()]),
                    &sorted(vec!["Sent".into(), to.into()]),
                ],
                &[&format!("m1: -INBOX +{to}"), &format!("m2: +{to}")],
            )
            .await;
        }
    }
    for kind in ONE_FOLDER {
        check(
            kind,
            &["Work", "Sent"],
            ("Spam", None),
            &["Spam", "Sent"],
            &["m1: -Work +Spam"],
        )
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_folder_of_another_account_is_refused() {
    let m = Mail::new(Imap, &["INBOX"]).await;
    let (travel, bad) = (m.t.folder_id("Travel").await, FolderId(9999));
    for (to, from) in [(bad, None), (travel, Some(bad))] {
        assert!(matches!(
            m.t.engine.move_thread(m.thread, to, from).await,
            Err(Error::Invalid(_))
        ));
    }
    assert_eq!(m.here().await, ["INBOX"]);
}

/// Between the move and its undo, another app moves one Message and deletes one.
#[tokio::test(start_paused = true)]
async fn the_undo_leaves_mail_that_another_app_moved_since() {
    for kind in every_kind() {
        let m = Mail::new(kind, &["INBOX", "INBOX", "INBOX"]).await;
        let moved = m.move_to("Travel", None).await;
        run_for(1).await;
        m.t.fake.page(
            vec![
                Change::Folders {
                    remote_id: "m1".into(),
                    folders: vec!["Work".into()],
                },
                Change::Deleted {
                    remote_id: "m2".into(),
                },
            ],
            "c2",
            false,
        );
        m.t.engine.wake(m.t.account);
        run_for(1).await;
        assert_eq!(m.here().await, ["Work", "gone", "Travel"], "{kind:?}");
        let sent = m.sent().len();
        m.undo("Travel", &moved).await.unwrap();
        assert_eq!(m.here().await, ["Work", "gone", "INBOX"], "{kind:?}");
        run_for(1).await;
        assert_eq!(m.sent()[sent..], [move_("m3", &["INBOX"], &["Travel"])]);

        // A second undo finds nothing to move.
        m.undo("Travel", &moved).await.unwrap();
        run_for(1).await;
        assert_eq!(m.sent().len(), sent + 1, "{kind:?}");
        assert!(matches!(
            m.undo("Travel", &moved[1..2]).await,
            Err(Error::NotFound(_))
        ));
    }
}

/// Gmail keeps the labels of a Message that another app deletes.
#[tokio::test(start_paused = true)]
async fn the_undo_leaves_mail_that_another_app_deleted_since() {
    for kind in MANY_FOLDERS {
        let m = Mail::new(kind, &["INBOX", "INBOX"]).await;
        let moved = m.move_to("Travel", None).await;
        run_for(1).await;
        let deleted = Change::Folders {
            remote_id: "m1".into(),
            folders: vec!["Trash".into(), "Travel".into()],
        };
        m.t.fake.page(vec![deleted], "c2", false);
        m.t.engine.wake(m.t.account);
        run_for(1).await;
        m.undo("Travel", &moved).await.unwrap();
        assert_eq!(m.here().await, ["Trash, Travel", "INBOX"], "{kind:?}");
    }
}

/// The undo takes away only the folder that the move gave: a folder that the Message got since
/// stays.
#[tokio::test(start_paused = true)]
async fn the_undo_keeps_a_folder_that_came_since() {
    for kind in MANY_FOLDERS {
        let m = Mail::new(kind, &["INBOX", "Sent"]).await;
        let moved = m.move_to("Travel", None).await;
        let work = m.t.folder_id("Work").await;
        m.t.engine
            .move_to(m.thread, vec![work], vec![])
            .await
            .unwrap();
        m.undo("Travel", &moved).await.unwrap();
        assert_eq!(m.here().await, ["INBOX, Work", "Sent, Work"], "{kind:?}");
    }
}

/// The folder that the mail left is gone. Gmail keeps the mail in All Mail; elsewhere it would be
/// in no folder, so it stays where it is.
#[tokio::test(start_paused = true)]
async fn the_undo_into_a_deleted_folder_loses_no_mail() {
    for kind in every_kind() {
        let m = Mail::new(kind, &["Work"]).await;
        let moved = m.move_to("Travel", Some("Work")).await;
        run_for(1).await;
        m.t.fake.script().folders.retain(|f| f.remote_id != "Work");
        m.t.fake.page(Vec::new(), "c2", false);
        m.t.engine.wake(m.t.account);
        run_for(1).await;
        let undone = m.undo("Travel", &moved).await;
        if matches!(kind, GmailApi | GmailImap) {
            undone.unwrap();
            assert_eq!(m.here().await, [""], "{kind:?}");
        } else {
            assert!(matches!(undone, Err(Error::Rejected(_))), "{kind:?}");
            assert_eq!(m.here().await, ["Travel"], "{kind:?}");
        }
    }
}

/// Offline the mail moves here at once, and on the server when it answers again. An undo before
/// that sends nothing.
#[tokio::test(start_paused = true)]
async fn a_move_and_its_undo_wait_while_offline() {
    for kind in every_kind() {
        let m = Mail::new(kind, &["INBOX", "Sent"]).await;
        m.t.fake.script().down = Some(OFFLINE);
        let moved = m.move_to("Travel", None).await;
        assert_eq!(m.here().await[0], "Travel", "{kind:?}");
        run_for(1).await;
        assert_eq!(m.on_the_server(), ["INBOX", "Sent"], "{kind:?}");
        m.undo("Travel", &moved).await.unwrap();
        assert_eq!(m.here().await, ["INBOX", "Sent"], "{kind:?}");
        m.t.fake.script().down = None;
        run_for(120).await;
        assert!(m.sent().is_empty(), "{kind:?}: {:?}", m.sent());

        m.t.fake.script().down = Some(OFFLINE);
        m.move_to("Travel", None).await;
        run_for(1).await;
        m.t.fake.script().down = None;
        run_for(120).await;
        assert_eq!(m.on_the_server()[0], "Travel", "{kind:?}");
    }
}

/// The undo waits for a move that is on its way, and follows one that the server has.
#[tokio::test(start_paused = true)]
async fn an_undo_after_the_move_left_takes_it_back_on_the_server() {
    for kind in every_kind() {
        for seconds in [2, 20] {
            let m = Mail::new(kind, &["INBOX", "Sent"]).await;
            m.t.fake.script().apply_delay = Some(Duration::from_secs(5));
            let moved = m.move_to("Travel", None).await;
            run_for(seconds).await;
            let arrived = m.on_the_server()[0] == "Travel";
            assert_eq!(arrived, seconds == 20, "{kind:?}");
            m.undo("Travel", &moved).await.unwrap();
            assert_eq!(m.here().await, ["INBOX", "Sent"], "{kind:?}");
            run_for(120).await;
            assert_eq!(m.on_the_server(), ["INBOX", "Sent"], "{kind:?}");
            assert_eq!(m.here().await, ["INBOX", "Sent"], "{kind:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_move_puts_the_mail_back() {
    for kind in every_kind() {
        let mut m = Mail::new(kind, &["Work", "Sent"]).await;
        m.t.events();
        let refused = Error::Rejected("no".into());
        m.t.fake.script().apply_errors = ["m1", "m2"]
            .map(|id| (id.to_owned(), refused.clone()))
            .into();
        m.move_to("Travel", None).await;
        run_for(5).await;
        assert!(action_failed(&m.t.events()), "{kind:?}");
        assert_eq!(m.here().await, ["Work", "Sent"], "{kind:?}");
    }
}

/// Adds the Thread `mail` to Travel or takes it out, and then undoes it: `changes` are what the
/// call answers and what the server gets.
async fn check_folders(
    kind: Kind,
    mail: &[&str],
    way: (&[&str], &[&str]),
    after: &[&str],
    changes: &[&str],
) {
    let case = format!("{kind:?}: {mail:?} {way:?}");
    let m = Mail::new(kind, mail).await;
    let moved = m.file(way.0, way.1).await.unwrap();
    assert_eq!(m.report(&moved).await, changes, "{case}");
    assert_eq!(m.here().await, after, "{case}");
    run_for(1).await;
    assert_eq!(moves(&m.sent()), changes, "{case}");
    assert_eq!(m.on_the_server(), after, "{case}, on the server");

    m.take_back(moved).await;
    let before: Vec<String> = mail.iter().map(|m| (*m).to_owned()).collect();
    assert_eq!(m.here().await, before, "{case}, after the undo");
    run_for(1).await;
    assert_eq!(m.on_the_server(), before, "{case}, the undo on the server");
}

/// The answer in Sent gets the folder too, so the folder shows the whole conversation. A draft
/// and a deleted email do not. The email that was in the folder before stays there.
#[tokio::test(start_paused = true)]
async fn one_more_folder_and_its_undo() {
    for kind in MANY_FOLDERS {
        check_folders(
            kind,
            &["INBOX", "Sent", "INBOX, Travel", "Drafts", "Trash"],
            (&["Travel"], &[]),
            &[
                "INBOX, Travel",
                "Sent, Travel",
                "INBOX, Travel",
                "Drafts",
                "Trash",
            ],
            &["m1: +Travel", "m2: +Travel"],
        )
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn one_folder_less_and_its_undo() {
    for kind in MANY_FOLDERS {
        check_folders(
            kind,
            &["INBOX, Travel", "Sent", "Travel, Work"],
            (&[], &["Travel"]),
            &["INBOX", "Sent", "Work"],
            &["m1: -Travel", "m3: -Travel"],
        )
        .await;
    }
}

/// On Gmail the last folder can go: the email is then only in All Mail. A server with folders
/// refuses it before any change.
#[tokio::test(start_paused = true)]
async fn the_last_folder_of_an_email() {
    for kind in MANY_FOLDERS {
        let m = Mail::new(kind, &["Travel", "Travel, Work"]).await;
        let removed = m.file(&[], &["Travel"]).await;
        if kind == Fastmail {
            assert!(matches!(removed, Err(Error::Rejected(_))));
            assert_eq!(m.here().await, ["Travel", "Travel, Work"]);
            continue;
        }
        assert_eq!(m.here().await, ["", "Work"], "{kind:?}");
        m.take_back(removed.unwrap()).await;
        assert_eq!(m.here().await, ["Travel", "Travel, Work"], "{kind:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_folders_that_hold_the_whole_thread() {
    for (mail, whole) in [
        (vec!["INBOX, Travel", "Sent, Travel"], Some("INBOX, Travel")),
        // A sent answer is in no Inbox.
        (vec!["INBOX, Travel", "Sent"], Some("INBOX")),
        (vec!["INBOX, Travel", "Travel"], Some("Travel")),
        (vec!["Travel", "Sent, Travel"], Some("Travel")),
        // A new folder is not for these two.
        (
            vec!["INBOX, Travel", "Drafts", "Trash"],
            Some("INBOX, Travel"),
        ),
        (vec!["Drafts"], None),
        (vec!["Trash", "Sent"], None),
        (vec!["Spam"], None),
    ] {
        for kind in MANY_FOLDERS {
            let m = Mail::new(kind, &mail).await;
            let id = m.t.account;
            let folders = m.t.engine.read(move |s| s.folders(id)).await.unwrap();
            let held = match filed(&m.messages().await, &folders, &account(kind)) {
                Some(ids) => Some(m.names(&ids).await),
                None => None,
            };
            assert_eq!(held.as_deref(), whole, "{kind:?} {mail:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_folder_gives_the_folders_back() {
    for kind in MANY_FOLDERS {
        for (add, remove) in [(vec!["Travel"], vec![]), (vec![], vec!["Work"])] {
            let mut m = Mail::new(kind, &["INBOX, Work"]).await;
            m.t.events();
            let refused = Error::Rejected("no".into());
            m.t.fake.script().apply_errors = [("m1".to_owned(), refused)].into();
            m.file(&add, &remove).await.unwrap();
            run_for(5).await;
            assert!(action_failed(&m.t.events()), "{kind:?}");
            assert_eq!(m.here().await, ["INBOX, Work"], "{kind:?}");
        }
    }
}

/// With Proton Mail Bridge an email gets a label and stays in its folder; the undo takes only the
/// labels away that came.
#[tokio::test(start_paused = true)]
async fn a_label_comes_and_goes_and_the_email_stays_in_its_folder() {
    let mail = ["Work", "Labels/Blue, Work", "Sent", "Drafts", "Trash"];
    let m = Mail::new(Proton, &mail).await;
    let added = m.file(&["Labels/Blue"], &[]).await.unwrap();
    run_for(5).await;
    let changes = ["m1: +Labels/Blue", "m3: +Labels/Blue"];
    assert_eq!(m.report(&added).await, changes);
    assert_eq!(moves(&m.sent()), changes);
    let with = [
        "Labels/Blue, Work",
        "Labels/Blue, Work",
        "Labels/Blue, Sent",
        "Drafts",
        "Trash",
    ];
    assert_eq!(m.on_the_server(), with);
    m.take_back(added).await;
    run_for(5).await;
    assert_eq!(m.on_the_server(), mail);

    let removed = m.file(&[], &["Labels/Blue"]).await.unwrap();
    run_for(5).await;
    assert_eq!(m.report(&removed).await, ["m2: -Labels/Blue"]);
    assert_eq!(
        m.on_the_server(),
        ["Work", "Work", "Sent", "Drafts", "Trash"]
    );
    m.take_back(removed).await;
    run_for(5).await;
    assert_eq!(m.on_the_server(), mail);
    assert_eq!(m.here().await, mail);
}

/// A label is no folder to stay in, so an email never loses its folder to a change of it.
#[tokio::test(start_paused = true)]
async fn an_email_never_has_only_labels() {
    let m = Mail::new(Proton, &["Labels/Blue, Work"]).await;
    let removed = m.file(&[], &["Work"]).await;
    assert!(matches!(removed, Err(Error::Rejected(_))), "{removed:?}");

    // The folder that it left is gone since: it stays where it is.
    let moved = m.move_to("Travel", Some("Work")).await;
    run_for(5).await;
    m.t.fake.script().folders.retain(|f| f.remote_id != "Work");
    m.t.fake.page(vec![], "c2", false);
    m.t.engine.wake(m.t.account);
    run_for(5).await;
    let back = m.undo("Travel", &moved).await;
    assert!(matches!(back, Err(Error::Rejected(_))), "{back:?}");
    assert_eq!(m.here().await, ["Labels/Blue, Travel"]);
}

/// With the list of a label open, each change is one of the email in its folder.
#[tokio::test(start_paused = true)]
async fn a_change_in_the_list_of_a_label_is_one_of_the_folder() {
    let blue = "Labels/Blue";
    let m = Mail::new(Proton, &["INBOX, Labels/Blue, Labels/Red", "Sent"]).await;
    let moved = m.move_to("Work", Some(blue)).await;
    run_for(5).await;
    assert_eq!(moves(&m.sent()), ["m1: -INBOX +Work"]);
    assert_eq!(m.on_the_server(), ["Labels/Blue, Labels/Red, Work", "Sent"]);
    m.undo("Work", &moved).await.unwrap();
    run_for(5).await;
    assert_eq!(
        m.on_the_server(),
        ["INBOX, Labels/Blue, Labels/Red", "Sent"]
    );

    let thread = m.thread;
    m.local(Local::Archive(thread)).await.unwrap();
    run_for(5).await;
    assert_eq!(moves(&m.sent())[2..], ["m1: -INBOX +Archive"]);
    assert_eq!(m.here().await, ["Archive, Labels/Blue, Labels/Red", "Sent"]);

    // A label as the target is one more label.
    let m = Mail::new(Proton, &["INBOX"]).await;
    m.move_to(blue, Some("INBOX")).await;
    assert_eq!(m.here().await, ["INBOX, Labels/Blue"]);
}

/// The trash takes the labels of an email too; the undo gives them back, its folder first.
#[tokio::test(start_paused = true)]
async fn the_trash_and_its_undo_with_labels() {
    let m = Mail::new(Proton, &["INBOX, Labels/Blue, Labels/Red"]).await;
    let deleted = m.local(Local::Trash(m.thread)).await.unwrap();
    run_for(5).await;
    assert_eq!(m.on_the_server(), ["Trash"]);
    let messages = deleted.into_iter().map(|d| (d.message, d.left)).collect();
    m.local(Local::Restore { messages }).await.unwrap();
    run_for(5).await;
    let back = move_("m1", &["INBOX", "Labels/Blue", "Labels/Red"], &["Trash"]);
    assert_eq!(m.sent().last(), Some(&back));
    assert_eq!(m.here().await, ["INBOX, Labels/Blue, Labels/Red"]);

    // The server lists the labels first, and one folder is gone when the undo comes.
    let folders = vec![
        folder("Labels/Blue", "Labels/Blue", None),
        folder("INBOX", "Inbox", Some(FolderRole::Inbox)),
        folder("Trash", "Trash", Some(FolderRole::Trash)),
        folder("Work", "Work", None),
    ];
    let mail = |n, place| new(n, &["Labels/Blue", place], Flags::default(), Some("t-1"));
    let m = Mail::with(Proton, folders, vec![mail(1, "INBOX"), mail(2, "Work")]).await;
    let deleted = m.local(Local::Trash(m.thread)).await.unwrap();
    run_for(5).await;
    m.t.fake.script().folders.retain(|f| f.remote_id != "Work");
    m.t.fake.page(vec![], "c2", false);
    m.t.engine.wake(m.t.account);
    run_for(5).await;
    let [inbox, work] = [0, 1].map(|i| (deleted[i].message, deleted[i].left.clone()));
    let restore = |mail| {
        m.local(Local::Restore {
            messages: vec![mail],
        })
    };
    restore(inbox).await.unwrap();
    run_for(5).await;
    let back = move_("m1", &["INBOX", "Labels/Blue"], &["Trash"]);
    assert_eq!(m.sent().last(), Some(&back));
    let refused = restore(work).await;
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    assert_eq!(m.here().await, ["INBOX, Labels/Blue", "Trash"]);
}

/// "Labels" of any other IMAP server is a folder.
#[tokio::test(start_paused = true)]
async fn folders_named_labels_are_folders_of_any_other_account() {
    let m = Mail::new(Imap, &["Labels/Blue, Work", "Labels/Blue"]).await;
    let id = m.t.account;
    let folders = m.t.engine.read(move |s| s.folders(id)).await.unwrap();
    assert_eq!(filed(&m.messages().await, &folders, &account(Imap)), None);
    let moved = m.move_to("Travel", Some("Labels/Blue")).await;
    assert_eq!(
        m.report(&moved).await,
        ["m1: -Labels/Blue +Travel", "m2: -Labels/Blue +Travel"]
    );
}

/// Without an Archive folder, an email that is in another folder too only leaves the Inbox. One
/// that is in the Inbox alone needs the archive.
#[tokio::test(start_paused = true)]
async fn out_of_the_inbox_without_an_archive_folder() {
    let mail = |folders: &[&str]| new(1, folders, Flags::default(), Some("t-1"));
    for (kind, folders, works) in [
        (Fastmail, &["INBOX", "Travel"][..], true),
        (Fastmail, &["INBOX", "Starred"], false),
        (Fastmail, &["INBOX"], false),
        (Imap, &["INBOX", "Travel"], false),
    ] {
        let mut all = imap_folders();
        all.retain(|f| !matches!(f.role, Some(FolderRole::Archive | FolderRole::All)));
        all.push(folder("Starred", "Starred", Some(FolderRole::Starred)));
        let m = Mail::with(kind, all, vec![mail(folders)]).await;
        let before = m.here().await;
        let left = m.local(Local::Archive(m.thread)).await;
        run_for(5).await;
        if !works {
            let text = left.unwrap_err().to_string();
            assert!(text.starts_with("This account has no Archive"), "{text}");
            assert_eq!(m.here().await, before, "{kind:?} {folders:?}");
            assert!(m.sent().is_empty());
            continue;
        }
        let left = left.unwrap();
        assert_eq!(moves(&m.sent()), ["m1: -INBOX"]);
        assert_eq!(m.here().await, ["Travel"]);
        m.take_back(left).await;
        assert_eq!(m.here().await, before);
    }
}
