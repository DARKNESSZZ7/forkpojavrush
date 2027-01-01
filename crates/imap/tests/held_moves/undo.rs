//! The Undo of a large archive while the sync after it is between two pages.

use std::sync::Arc;
use std::time::Duration;

use hyperbox_conformance::engine::imap_account;
use hyperbox_conformance::imap::{FakeImap, PASSWORD};
use hyperbox_conformance::servers::{
    Mode, closed_port, message, password, settings, source, submission,
};
use hyperbox_conformance::tls::localhost;
use hyperbox_core::contract::model::MessageMeta;
use hyperbox_core::contract::session::Session;
use hyperbox_sync::{Change, DEFAULT_POLL};

use super::{folder, open, stored, until};

#[tokio::test]
async fn an_undo_between_two_pages_keeps_the_email_in_the_inbox() {
    let tls = localhost();
    let imap = FakeImap::start(
        Mode::Tls,
        &tls,
        &["UIDPLUS", "MOVE", "CONDSTORE", "QRESYNC", "ENABLE"],
    )
    .await;
    {
        let mut s = imap.lock();
        s.add_mailbox("INBOX", &[], 101);
        s.add_mailbox("Archive", &["\\Archive"], 102);
        s.add_mailbox("Projects", &[], 105);
        for n in 1..=400 {
            let id = format!("m{n}@example.com");
            s.append(
                "INBOX",
                &message(&id, &id),
                "01-Nov-2026 10:00:00 +0000",
                &[],
            );
            if n % 4 == 0 {
                s.copy("INBOX", n, "Projects");
            }
        }
    }
    let servers = settings((imap.address, Mode::Tls), (closed_port(), Mode::Tls));
    let session = Session {
        mail: Arc::new(source(servers.clone(), password(PASSWORD), &tls)),
        submit: Arc::new(submission(&servers, password(PASSWORD), &tls)),
        calendar: None,
    };
    let dir = tempfile::tempdir().unwrap();
    let engine = open(&dir).await;
    let id = engine.add_account(imap_account()).await.unwrap();
    engine.start(id, session, DEFAULT_POLL).unwrap();
    until("first sync", &engine, id, || async {
        engine.sync_phase(id).is_none() && stored(&engine, id).await.len() == 400
    })
    .await;
    let inbox = folder(&engine, id, "INBOX").await;
    let projects = folder(&engine, id, "Projects").await;
    let rows = stored(&engine, id).await;
    let ids: Vec<String> = rows.iter().map(|m| m.remote_id.clone()).collect();
    let threads = engine
        .read(move |s| s.threads_for_remote(id, &ids))
        .await
        .unwrap();
    let archive = threads.into_iter().map(Change::Archive).collect();
    let start = imap.lock().log.len();
    let moved: Vec<_> = (engine.change(archive).await.unwrap().into_iter())
        .flat_map(Result::unwrap)
        .collect();
    let (release, paused) = tokio::sync::oneshot::channel();
    loop {
        {
            let mut s = imap.lock();
            if s.log[start..]
                .iter()
                .filter(|c| c.contains("BODY.PEEK[HEADER]") && c.starts_with("UID FETCH"))
                .count()
                >= 3
            {
                s.pause = Some(("EXAMINE Archive".into(), paused));
                break;
            }
        }
        tokio::time::sleep(Duration::from_micros(200)).await;
    }
    until("a page waits", &engine, id, || async {
        imap.lock().pause.is_none()
    })
    .await;
    let back = moved
        .into_iter()
        .map(|m| Change::Back {
            to: None,
            messages: vec![m],
        })
        .collect();
    for undone in engine.change(back).await.unwrap() {
        undone.unwrap();
    }
    drop(release);
    let right = |m: &MessageMeta| {
        m.folders.contains(&inbox) && m.folders.iter().all(|f| [inbox, projects].contains(f))
    };
    let there = |mailbox: &str| imap.lock().mailbox(mailbox).messages.len();
    until("the undo is on the server", &engine, id, || async {
        engine.sync_phase(id).is_none()
            && (there("INBOX"), there("Archive")) == (400, 0)
            && stored(&engine, id).await.iter().all(right)
    })
    .await;

    // One more sync, which the star of another device proves, changes nothing.
    {
        let mut s = imap.lock();
        for mailbox in ["INBOX", "Projects"] {
            for uid in s.uids(mailbox) {
                s.set_flags(mailbox, uid, &["\\Flagged"]);
            }
        }
    }
    until("the next sync", &engine, id, || async {
        engine.sync_phase(id).is_none() && stored(&engine, id).await.iter().all(|m| m.flags.starred)
    })
    .await;
    let rows = stored(&engine, id).await;
    assert_eq!(rows.len(), 400);
    let wrong = rows.iter().find(|m| !right(m));
    assert!(wrong.is_none(), "{wrong:?}");
    assert_eq!((there("INBOX"), there("Archive")), (400, 0));
}
