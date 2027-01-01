//! The EventSource push against the fake.

use std::sync::Mutex;

use hyperbox_conformance::jmap::FakeJmap;
use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::{CALENDAR_PUSH, MailSource, PushKind};

use super::{client, password};

#[tokio::test]
async fn each_state_event_calls_changed_with_the_inbox() {
    let fake = FakeJmap::start().await;
    fake.state().events = concat!(
        ": stream open\n\n",
        "event: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Email\":\"s2\"}}}\n\n",
        "event: ping\ndata: {\"interval\":30}\n\n",
        "event: state\r\ndata: {}\r\n\r\n",
    )
    .into();
    let jmap = client(&fake);
    assert_eq!(
        MailSource::connect(&jmap).await.unwrap().push,
        PushKind::EventSource
    );
    let seen = Mutex::new(Vec::new());
    let changed = |folder: &str| seen.lock().unwrap().push(folder.to_owned());
    let folders = ["mb-inbox".to_owned(), "mb-travel".to_owned()];
    // The fake ends the stream after its events: a transient end, so the engine opens it again.
    let end = jmap.watch(&folders, &changed).await;
    assert!(matches!(end, Err(Error::Offline(_))), "{end:?}");
    // The opening, then each state event; the ping and the comment call nothing.
    assert_eq!(*seen.lock().unwrap(), ["mb-inbox", "mb-inbox", "mb-inbox"]);
    assert_eq!(
        fake.state().streams,
        ["types=Email%2CMailbox&closeafter=no&ping=30"]
    );
}

#[tokio::test]
async fn a_refused_password_ends_the_push_for_good() {
    let fake = FakeJmap::start().await;
    let (wrong, _) = password(&fake, "wrong-password");
    let end = wrong.watch(&["mb-inbox".to_owned()], &|_| {}).await;
    assert!(matches!(end, Err(Error::Auth(_))), "{end:?}");
}

#[tokio::test]
async fn no_folder_to_watch_returns_at_once() {
    let fake = FakeJmap::start().await;
    assert_eq!(client(&fake).watch(&[], &|_| {}).await, Ok(()));
    assert!(fake.state().streams.is_empty());
}

#[tokio::test]
async fn a_calendar_on_the_same_server_is_pushed_apart_from_the_mail() {
    let fake = FakeJmap::start().await;
    fake.state().events = concat!(
        "event: state\ndata: {\"changed\":{\"a1\":{\"CalendarEvent\":\"c2\"}}}\n\n",
        "event: state\ndata: {\"changed\":{\"a1\":{\"Email\":\"s3\"}}}\n\n",
    )
    .into();
    let jmap = client(&fake).with_calendar_push();
    let seen = Mutex::new(Vec::new());
    let changed = |folder: &str| seen.lock().unwrap().push(folder.to_owned());
    let _ = jmap.watch(&["mb-inbox".to_owned()], &changed).await;
    assert_eq!(
        *seen.lock().unwrap(),
        // The opening catches both up; then each change says only its own part.
        ["mb-inbox", CALENDAR_PUSH, CALENDAR_PUSH, "mb-inbox"]
    );
    assert_eq!(
        fake.state().streams,
        ["types=Email%2CMailbox%2CCalendarEvent&closeafter=no&ping=30"]
    );
}

#[tokio::test]
async fn without_a_calendar_here_a_calendar_change_says_nothing() {
    let fake = FakeJmap::start().await;
    fake.state().events =
        "event: state\ndata: {\"changed\":{\"a1\":{\"CalendarEvent\":\"c2\"}}}\n\n".into();
    let seen = Mutex::new(Vec::new());
    let changed = |folder: &str| seen.lock().unwrap().push(folder.to_owned());
    let _ = client(&fake)
        .watch(&["mb-inbox".to_owned()], &changed)
        .await;
    assert_eq!(*seen.lock().unwrap(), ["mb-inbox"]);
}
