//! A search inside one of two folders with the same name. The mail is older than the sync
//! window, so only the server has it.

use std::sync::Arc;

use hyperbox_conformance::engine::imap_account;
use hyperbox_conformance::imap::{FakeImap, PASSWORD};
use hyperbox_conformance::servers::{
    Mode, closed_port, message, password, settings, source, submission,
};
use hyperbox_conformance::tls::localhost;
use hyperbox_core::contract::model::AccountId;
use hyperbox_core::contract::query::{FolderRef, Query, Term, parse};
use hyperbox_core::contract::session::Session;
use hyperbox_sync::{DEFAULT_POLL, Engine};

use super::{folder, open, stored, until};

/// The subjects that a list shows for the hits of the server.
async fn found(engine: &Engine, account: AccountId, query: Query) -> Vec<String> {
    let (hits, _) = engine.search_remote(account, &query, 20).await.unwrap();
    let rows = engine.read(move |s| s.thread_rows(&s.matching_thread_ids(&query, &hits)?));
    let mut subjects: Vec<_> = rows.await.unwrap().into_iter().map(|r| r.subject).collect();
    subjects.sort();
    subjects
}

#[tokio::test]
async fn a_search_in_one_of_two_folders_with_the_same_name_finds_only_its_mail() {
    let tls = localhost();
    let imap = FakeImap::start(Mode::Tls, &tls, &["UIDPLUS", "MOVE"]).await;
    {
        let mut server = imap.lock();
        server.add_mailbox("INBOX", &[], 101);
        for (path, id, subject) in [
            ("Work/2026", "work@example.com", "Harbour office"),
            ("Home/2026", "home@example.com", "Harbour walk"),
        ] {
            server.add_mailbox(path, &[], 102);
            server.append(
                path,
                &message(id, subject),
                "01-Nov-2026 10:00:00 +0000",
                &[],
            );
        }
    }
    let servers = settings((imap.address, Mode::Tls), (closed_port(), Mode::Tls));
    let session = Session {
        mail: Arc::new(source(servers.clone(), password(PASSWORD), &tls).with_window(14)),
        submit: Arc::new(submission(&servers, password(PASSWORD), &tls)),
        calendar: None,
    };
    let dir = tempfile::tempdir().unwrap();
    let engine = open(&dir).await;
    let id = engine.add_account(imap_account()).await.unwrap();
    engine.start(id, session, DEFAULT_POLL).unwrap();
    until("first sync", &engine, id, || async {
        let folders = engine.read(move |s| s.folders(id)).await.unwrap();
        engine.sync_phase(id).is_none() && folders.iter().filter(|f| f.holds_mail).count() == 3
    })
    .await;
    assert!(stored(&engine, id).await.is_empty());

    for (path, subject) in [
        ("Work/2026", "Harbour office"),
        ("Home/2026", "Harbour walk"),
    ] {
        let inside = Term::In(FolderRef::Id(folder(&engine, id, path).await));
        let query = parse("harbour").unwrap().and(inside);
        assert_eq!(found(&engine, id, query).await, [subject], "{path}");
    }
    let typed = parse("harbour in:2026").unwrap();
    assert_eq!(
        found(&engine, id, typed).await,
        ["Harbour office", "Harbour walk"]
    );
    engine.shutdown().await;
}
