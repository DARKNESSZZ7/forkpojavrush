//! A large move and a long sync at the same time, with the real clients of Gmail, Outlook and JMAP
//! on their fake servers, in real time. `HB_LANE_EMAILS` sets how many emails move.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyperbox_conformance::engine::*;
use hyperbox_conformance::gmail::{FakeMailbox, FakeToken};
use hyperbox_conformance::graph::{FakeGraph, TOKEN as CALENDAR_TOKEN};
use hyperbox_conformance::graph_mail::{self, FakeGraphMail};
use hyperbox_conformance::jmap::{self, FakeJmap, SESSION};
use hyperbox_conformance::lanes::{Lane, Watched};
use hyperbox_conformance::mail::{Fake, gmail_folders, inbox};
use hyperbox_conformance::store::file_store;
use hyperbox_core::contract::calendar::CalendarSource;
use hyperbox_core::contract::model::{Account, FolderId, FolderRole, ServiceConfig};
use hyperbox_core::contract::session::Session;
use hyperbox_core::contract::source::{MailSource, MailSubmission};
use hyperbox_graph::{Graph, GraphMail, MailboxLimit};
use hyperbox_jmap::{Jmap, SignIn};
use hyperbox_sync::{AccountState, DEFAULT_POLL, DEFAULT_UNDO_WINDOW, Engine, FolderChange};
use rusqlite::Connection;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::sleep;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Gmail,
    Outlook,
    Jmap,
}

enum Server {
    Gmail(FakeMailbox),
    Outlook(FakeGraphMail),
    Jmap(FakeJmap),
}

/// The folder of each email, and if it is read.
type Mail = BTreeMap<String, (String, bool)>;

const INBOX: &str = "Inbox";
const TRAVEL: &str = "Travel";

impl Server {
    /// Another device reads every email: as many changes as emails for the next sync.
    fn read_all(&self) {
        match self {
            Self::Gmail(gmail) => {
                let mut mailbox = gmail.mailbox();
                let ids: Vec<String> = mailbox.messages.keys().cloned().collect();
                ids.iter()
                    .for_each(|id| mailbox.change(id, &[], &["UNREAD"]));
            }
            Self::Outlook(server) => {
                let ids: Vec<String> = server.state().messages.keys().cloned().collect();
                ids.iter().for_each(|id| server.mark_read(id));
            }
            Self::Jmap(server) => {
                let mut state = server.state();
                let ids = state.emails.iter().map(|e| e["id"].as_str().unwrap());
                let ids: Vec<String> = ids.map(str::to_owned).collect();
                for id in ids {
                    state.update_email(&id, |e| e["keywords"] = json!({ "$seen": true }));
                }
            }
        }
    }

    /// A new email in the Inbox.
    fn deliver(&self, id: &str) {
        let now = jiff::Timestamp::now().to_string();
        match self {
            Self::Gmail(gmail) => gmail.mailbox().add(id, &["INBOX", "UNREAD"]),
            Self::Outlook(server) => {
                server.deliver(graph_mail::INBOX, id, &format!("Mail {id}"), &now);
            }
            Self::Jmap(server) => server.add_email(jmap::email(id, "mb-inbox", &now)),
        }
    }

    fn slow(&self, delay: Duration) {
        match self {
            Self::Gmail(gmail) => gmail.mailbox().delay = delay,
            Self::Outlook(server) => server.state().delay = delay,
            Self::Jmap(server) => server.state().delay = delay,
        }
    }

    fn mail(&self) -> Mail {
        let name = |id: &str| match id {
            "INBOX" | graph_mail::INBOX | "mb-inbox" => INBOX.to_owned(),
            "Label_1" | graph_mail::PROJECTS | "mb-travel" => TRAVEL.to_owned(),
            other => other.to_owned(),
        };
        match self {
            Self::Gmail(gmail) => {
                let mailbox = gmail.mailbox();
                let mail = mailbox.messages.iter().map(|(id, labels)| {
                    let mut places = labels.iter().filter(|l| *l != "UNREAD");
                    let place = name(places.next().unwrap());
                    assert_eq!(places.next(), None, "{id}: {labels:?}");
                    (id.clone(), (place, !labels.contains("UNREAD")))
                });
                mail.collect()
            }
            Self::Outlook(server) => {
                let state = server.state();
                let mail = state.messages.iter().filter(|(_, m)| !m.deleted);
                mail.map(|(id, m)| (id.clone(), (name(&m.folder), m.json["isRead"] == true)))
                    .collect()
            }
            Self::Jmap(server) => {
                let state = server.state();
                let mail = state.emails.iter().map(|e| {
                    let places = e["mailboxIds"].as_object().unwrap();
                    assert_eq!(places.len(), 1, "{e}");
                    let place = name(places.keys().next().unwrap());
                    let seen = e["keywords"]["$seen"] == true;
                    (e["id"].as_str().unwrap().to_owned(), (place, seen))
                });
                mail.collect()
            }
        }
    }
}

struct World {
    t: Setup,
    server: Server,
    asked: Arc<Watched>,
    _files: TempDir,
}

fn account(kind: Kind) -> Account {
    match kind {
        Kind::Gmail => gmail_account(),
        Kind::Outlook => outlook_account(),
        Kind::Jmap => fastmail_account(),
    }
}

/// `emails` unread emails in the Inbox, at the server and here.
async fn synced(kind: Kind, emails: usize) -> World {
    synced_with(kind, emails, &MailboxLimit::new(), None).await
}

async fn synced_with(
    kind: Kind,
    emails: usize,
    limit: &MailboxLimit,
    calendar: Option<Arc<dyn CalendarSource>>,
) -> World {
    let server = match kind {
        Kind::Gmail => Server::Gmail(FakeMailbox::start()),
        Kind::Outlook => Server::Outlook(FakeGraphMail::start().await),
        Kind::Jmap => Server::Jmap(FakeJmap::start().await),
    };
    if let Server::Gmail(gmail) = &server {
        gmail.mailbox().labels.insert("Label_1".into());
    }
    (1..=emails).for_each(|n| server.deliver(&format!("m{n}")));
    let fake = Fake::new(gmail_folders());
    let files = tempfile::tempdir().unwrap();
    let mut account = account(kind);
    if calendar.is_some() {
        account.calendar = Some(ServiceConfig::new(
            hyperbox_core::contract::model::CalendarBackend::Graph,
            account.mail.credential.clone(),
        ));
    }
    let mut t = setup_on(account, fake.clone(), file_store(&files)).await;
    if let Server::Gmail(gmail) = &server {
        // A first sync from Gmail waits for its quota: 20 units for each Message.
        let cursor = format!("history:{}", gmail.mailbox().history_id());
        let all = (1..=emails as u32).map(inbox).collect();
        fake.page(all, &cursor, false);
        t.start();
        until("the first sync", async || stored(&t).await.len() == emails).await;
        t.engine.shutdown().await;
        let queue = t.dir.path().join("queue.sqlite3");
        t.engine = Engine::open(file_store(&files), queue, DEFAULT_UNDO_WINDOW)
            .await
            .unwrap();
    }
    let (source, submit): (Arc<dyn MailSource>, Arc<dyn MailSubmission>) = match &server {
        Server::Gmail(gmail) => both(Arc::new(gmail.source())),
        Server::Outlook(server) => {
            let token = FakeToken::new(graph_mail::TOKEN);
            both(Arc::new(
                GraphMail::routed(token, &server.uri(), limit).unwrap(),
            ))
        }
        Server::Jmap(server) => {
            let sign_in = SignIn::Bearer(FakeToken::new(jmap::TOKEN));
            both(Arc::new(
                Jmap::routed(sign_in, SESSION, &[], &server.uri()).unwrap(),
            ))
        }
    };
    let asked = Watched::new(source);
    let session = Session {
        mail: asked.clone(),
        submit,
        calendar,
    };
    t.engine.start(t.account, session, DEFAULT_POLL).unwrap();
    until("the first sync of the client", async || {
        stored(&t).await.len() == emails && is_idle(&t)
    })
    .await;
    World {
        t,
        server,
        asked,
        _files: files,
    }
}

fn both<S: MailSource + MailSubmission + 'static>(
    source: Arc<S>,
) -> (Arc<dyn MailSource>, Arc<dyn MailSubmission>) {
    (source.clone(), source)
}

fn is_idle(t: &Setup) -> bool {
    t.engine.account_state(t.account) == Some(AccountState::Idle)
}

async fn until(what: &str, ready: impl AsyncFn() -> bool) -> Duration {
    let started = Instant::now();
    while !ready().await {
        assert!(started.elapsed() < Duration::from_secs(1200), "no {what}");
        sleep(Duration::from_millis(25)).await;
    }
    started.elapsed()
}

async fn stored(t: &Setup) -> Mail {
    let account = t.account;
    let read = move |s: &dyn hyperbox_core::contract::store::Store| {
        let folders = s.folders(account)?;
        let mut mail = Mail::new();
        let ids = s.remote_ids(account)?;
        for thread in s.threads_for_remote(account, &ids)? {
            for (m, _) in s.thread(thread)? {
                assert_eq!(m.folders.len(), 1, "{}", m.remote_id);
                let place = folders.iter().find(|f| f.id == m.folders[0]).unwrap();
                let place = match (place.role, place.name.as_str()) {
                    (Some(FolderRole::Inbox), _) => INBOX,
                    (None, "Travel" | "Projects" | "Label_1") => TRAVEL,
                    other => panic!("{other:?}"),
                };
                let old = mail.insert(m.remote_id.clone(), (place.into(), m.flags.seen));
                assert_eq!(old, None, "{} two times", m.remote_id);
            }
        }
        Ok(mail)
    };
    t.engine.read(read).await.unwrap()
}

async fn folder(t: &Setup, name: &str) -> FolderId {
    let account = t.account;
    let folders = t.engine.read(move |s| s.folders(account)).await.unwrap();
    let is = |f: &&hyperbox_core::contract::model::Folder| match name {
        INBOX => f.role == Some(FolderRole::Inbox),
        _ => matches!(f.name.as_str(), TRAVEL | "Projects" | "Label_1"),
    };
    folders.iter().find(is).unwrap().id
}

impl World {
    async fn move_all(&self) {
        let (from, to) = (folder(&self.t, INBOX).await, folder(&self.t, TRAVEL).await);
        let change = FolderChange::Move(to);
        let engine = &self.t.engine;
        let changed = engine.change_folder(self.t.account, from, false, change);
        changed.await.unwrap();
    }

    fn waiting(&self) -> i64 {
        Connection::open(self.t.dir.path().join("queue.sqlite3"))
            .unwrap()
            .query_row("SELECT count(*) FROM actions", [], |r| r.get(0))
            .unwrap()
    }

    async fn settle(&self) {
        until("end of the changes", async || self.waiting() == 0).await;
        self.t.engine.wake(self.t.account);
        until("same mail as the server", async || {
            is_idle(&self.t) && stored(&self.t).await == self.server.mail()
        })
        .await;
    }
}

fn emails(here: usize) -> usize {
    let asked = std::env::var("HB_LANE_EMAILS").ok();
    asked.map_or(here, |n| n.parse().unwrap())
}

/// Another device read every email, and the person moves them all. The sync reads page after page
/// while the moves go out.
async fn a_move_and_a_sync_run_together(kind: Kind, emails: usize) {
    let world = synced(kind, emails).await;
    let server = &world.server;
    server.slow(Duration::from_millis(80));
    if let Server::Gmail(gmail) = server {
        gmail.mailbox().history_page = Some(emails / 100);
    }
    world.move_all().await;
    server.read_all();
    world.t.engine.wake(world.t.account);
    world.settle().await;
    let mail = server.mail();
    assert_eq!(mail.len(), emails);
    let moved = mail.values().all(|(place, read)| place == TRAVEL && *read);
    assert!(moved, "{mail:?}");
    let (asked, together) = (&world.asked, world.asked.together());
    let pages = asked
        .spans()
        .iter()
        .filter(|s| s.lane == Lane::Read)
        .count();
    println!("{kind:?}: {emails} moves, {pages} reads, both lanes at the server for {together:?}");
    assert!(together > Duration::from_millis(300), "{together:?}");
    assert_eq!((asked.most(Lane::Read), asked.most(Lane::Change)), (1, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gmail_move_and_a_sync_run_together() {
    a_move_and_a_sync_run_together(Kind::Gmail, emails(2000)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outlook_move_and_a_sync_run_together() {
    a_move_and_a_sync_run_together(Kind::Outlook, emails(60)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jmap_move_and_a_sync_run_together() {
    a_move_and_a_sync_run_together(Kind::Jmap, emails(400)).await;
}

/// New mail, a folder that the person opens and its next page do not wait for the end of a large
/// move.
async fn reads_do_not_wait_for_a_move(kind: Kind, emails: usize) {
    let world = synced(kind, emails).await;
    let (t, server) = (&world.t, &world.server);
    server.slow(Duration::from_millis(80));
    world.move_all().await;
    until("first moved email", async || {
        world.waiting() < emails as i64 - 1
    })
    .await;
    let inbox = match kind {
        Kind::Gmail => "INBOX",
        Kind::Outlook => graph_mail::INBOX,
        Kind::Jmap => "mb-inbox",
    };
    t.engine.select_folder(t.account, Some(inbox.into()));
    let started = Instant::now();
    let page = async |from| {
        let started = Instant::now();
        let next = t.engine.folder_page(t.account, inbox.into(), from).await;
        (next.unwrap(), started.elapsed())
    };
    let (next, opened) = page(None).await;
    let older = match next {
        Some(next) => Some(page(Some(next)).await.1),
        None => None,
    };
    server.deliver("new");
    let delivered = Instant::now();
    t.engine.wake(t.account);
    until("new email", async || stored(t).await.contains_key("new")).await;
    let came = delivered.elapsed();
    let (left, asked) = (world.waiting(), started.elapsed());
    let rest = until("end of the changes", async || world.waiting() == 0).await;
    world.settle().await;
    println!(
        "{kind:?}: {emails} moves: the folder opened in {opened:?}, its next page came in \
         {older:?}, the new email in {came:?}; {left} left after {asked:?}, the rest took {rest:?}"
    );
    assert!(left > 0, "the move ended first");
}

#[tokio::test(flavor = "multi_thread")]
async fn gmail_reads_do_not_wait_for_a_move() {
    reads_do_not_wait_for_a_move(Kind::Gmail, emails(2000)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn outlook_reads_do_not_wait_for_a_move() {
    reads_do_not_wait_for_a_move(Kind::Outlook, emails(60)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn jmap_reads_do_not_wait_for_a_move() {
    reads_do_not_wait_for_a_move(Kind::Jmap, emails(1500)).await;
}

/// Outlook takes four requests of a mailbox at once, of the mail and the calendar together.
#[tokio::test(flavor = "multi_thread")]
async fn both_lanes_and_the_calendar_keep_to_four_requests() {
    let limit = MailboxLimit::new();
    let calendar = FakeGraph::start().await;
    let token = FakeToken::new(CALENDAR_TOKEN);
    let source = Arc::new(Graph::routed_with(token, &calendar.uri(), &limit).unwrap());
    let world = synced_with(Kind::Outlook, 60, &limit, Some(source)).await;
    let delay = Duration::from_millis(150);
    world.server.slow(delay);
    calendar.state().delay = delay;
    calendar.take_seen();
    let Server::Outlook(mail) = &world.server else {
        unreachable!()
    };
    mail.take_seen();
    world.move_all().await;
    world.server.read_all();
    while world.waiting() > 0 {
        world.t.engine.wake(world.t.account);
        world.t.engine.sync_calendar(world.t.account);
        sleep(Duration::from_millis(200)).await;
    }
    let calendar: Vec<Instant> = calendar.state().seen.iter().map(|s| s.arrived).collect();
    assert!(calendar.len() > 3, "the calendar asked {}", calendar.len());
    assert!(world.asked.together() > Duration::ZERO);
    // A busy computer does not always send the fourth one.
    let peak = mail.peak_in_flight(&calendar);
    assert!((2..=4).contains(&peak), "{peak} at once");
}

/// Microsoft is busy: what the one lane hears holds the other one and the calendar too.
#[tokio::test(flavor = "multi_thread")]
async fn a_busy_mailbox_holds_both_lanes() {
    let world = synced(Kind::Outlook, 50).await;
    let Server::Outlook(mail) = &world.server else {
        unreachable!()
    };
    world.server.slow(Duration::from_millis(100));
    world.move_all().await;
    world.server.read_all();
    for _ in 0..3 {
        world.t.engine.wake(world.t.account);
        sleep(Duration::from_millis(700)).await;
        mail.take_seen();
        mail.fault(429, Some("2"), Some("TooManyRequests"));
        until("refused request", async || mail.state().faults.is_empty()).await;
        let refused = Instant::now();
        sleep(Duration::from_millis(1800)).await;
        let seen = mail.take_seen();
        // A request that was on its way when the answer came is not stopped.
        let on_its_way = refused + Duration::from_millis(150);
        let late: Vec<_> = seen.iter().filter(|s| s.arrived > on_its_way).collect();
        assert!(late.is_empty(), "{late:?}");
    }
    world.settle().await;
}
