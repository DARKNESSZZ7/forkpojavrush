//! Push: the session's EventSource (RFC 8620 §7.3), one stream for the whole account.
//!
//! The stream asks for Email and Mailbox changes, and for CalendarEvent changes when the
//! account's calendar is on this server. It never closes after a change (`closeafter=no`), and
//! asks for a ping every [`PING`] seconds. Each `state` event names the types that changed:
//! mail calls `changed` with the Inbox's id (the engine then syncs the account, and
//! `Email/changes` brings what changed in every mailbox), a calendar change with
//! [`CALENDAR_PUSH`] (the engine refreshes the calendar). The opening calls both, for what
//! changed while no stream was open. No ping or event for [`SILENT`] seconds is a dead
//! stream: it ends `Offline`, and the engine opens a new one.
//!
//! The stream's text is untrusted: a line or an event longer than [`MAX_LINE`] ends it as
//! `Server`. Only the names of the changed types are read; an event this crate cannot read
//! counts as a change of everything it watches.

use std::time::Duration;

use hyperbox_core::contract::source::CALENDAR_PUSH;
use hyperbox_core::contract::{Error, Result};
use hyperbox_net::Lane;
use serde_json::Value;

use crate::api::Api;
use crate::body::fill;

/// Seconds between the server's pings.
const PING: u64 = 30;
/// No byte for this long: the stream is dead.
const SILENT: Duration = Duration::from_secs(PING * 3);
/// The longest line or event read; a state change is short.
const MAX_LINE: usize = 64 << 10;

pub(crate) async fn watch(
    api: &Api,
    inbox: &str,
    calendar: bool,
    changed: &(dyn Fn(&str) + Send + Sync),
) -> Result<()> {
    let session = api.session_in(Lane::Sync).await?;
    let ping = PING.to_string();
    let types = if calendar {
        "Email,Mailbox,CalendarEvent"
    } else {
        "Email,Mailbox"
    };
    let url = fill(
        &session.event_source,
        &[("types", types), ("closeafter", "no"), ("ping", &ping)],
    )?;
    let mut answer = api.open_stream(&url).await?;
    log::info!("JMAP: the push stream is open");
    let tell = |what: Changed| {
        if what.mail {
            changed(inbox);
        }
        if what.calendar && calendar {
            changed(CALENDAR_PUSH);
        }
    };
    // A change made while no stream was open said nothing: one sync catches it up.
    tell(Changed::ALL);
    let mut lines = Lines::default();
    loop {
        let chunk = match tokio::time::timeout(SILENT, answer.chunk()).await {
            Err(_) => return Err(Error::Offline("the JMAP push stream went silent".into())),
            Ok(Err(_)) => return Err(Error::Offline("the JMAP push stream was cut".into())),
            Ok(Ok(None)) => {
                return Err(Error::Offline(
                    "the JMAP server closed the push stream".into(),
                ));
            }
            Ok(Ok(Some(chunk))) => chunk,
        };
        for event in lines.push(&chunk)? {
            if event.name == "state" {
                tell(Changed::of(&event.data));
            }
        }
    }
}

/// What a state change is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Changed {
    mail: bool,
    calendar: bool,
}

impl Changed {
    const ALL: Self = Self {
        mail: true,
        calendar: true,
    };

    /// The types of a `StateChange` (`{"changed": {account: {type: state}}}`). One this crate
    /// cannot read changed everything.
    fn of(data: &str) -> Self {
        let Ok(change) = serde_json::from_str::<Value>(data) else {
            return Self::ALL;
        };
        let Some(accounts) = change["changed"].as_object() else {
            return Self::ALL;
        };
        let mut what = Self {
            mail: false,
            calendar: false,
        };
        for types in accounts.values().filter_map(Value::as_object) {
            for name in types.keys() {
                match name.as_str() {
                    "CalendarEvent" | "Calendar" => what.calendar = true,
                    _ => what.mail = true,
                }
            }
        }
        what
    }
}

/// One server-sent event: its name (`message` when it has none, the SSE default) and its data
/// lines joined with newlines.
#[derive(Debug, PartialEq, Eq)]
struct Event {
    name: String,
    data: String,
}

/// Splits the stream into lines and gives each event that ends (a blank line).
#[derive(Default)]
struct Lines {
    line: Vec<u8>,
    name: Option<String>,
    data: String,
    fields: bool,
}

impl Lines {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Event>> {
        let too_long = || Error::Server {
            message: "the JMAP push stream sent an event too long".into(),
            retry_after: None,
        };
        let mut ended = Vec::new();
        for &byte in bytes {
            if byte != b'\n' {
                if self.line.len() >= MAX_LINE {
                    return Err(too_long());
                }
                self.line.push(byte);
                continue;
            }
            let line = std::mem::take(&mut self.line);
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            if line.is_empty() {
                if self.fields {
                    ended.push(Event {
                        name: self.name.take().unwrap_or_else(|| "message".into()),
                        data: std::mem::take(&mut self.data),
                    });
                }
                self.fields = false;
                continue;
            }
            if line.starts_with(b":") {
                continue; // A comment.
            }
            self.fields = true;
            let text = String::from_utf8_lossy(line);
            if let Some(name) = text.strip_prefix("event:") {
                self.name = Some(name.trim().to_owned());
            } else if let Some(data) = text.strip_prefix("data:") {
                if self.data.len() + data.len() > MAX_LINE {
                    return Err(too_long());
                }
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
            }
        }
        Ok(ended)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_end_at_a_blank_line_in_any_chunking() {
        let stream = b": hello\r\n\r\nevent: state\r\ndata: {\"changed\":{}}\r\n\r\nevent: ping\ndata: {\"interval\":30}\n\ndata: x\ndata: y\n\n";
        for size in 1..stream.len() {
            let mut lines = Lines::default();
            let mut events = Vec::new();
            for chunk in stream.chunks(size) {
                events.extend(lines.push(chunk).unwrap());
            }
            let got: Vec<(&str, &str)> = events
                .iter()
                .map(|e| (e.name.as_str(), e.data.as_str()))
                .collect();
            assert_eq!(
                got,
                [
                    ("state", "{\"changed\":{}}"),
                    ("ping", "{\"interval\":30}"),
                    ("message", "x\ny")
                ],
                "chunks of {size}"
            );
        }
    }

    #[test]
    fn a_line_or_an_event_without_end_is_refused_before_it_fills_the_memory() {
        let mut lines = Lines::default();
        let long = vec![b'a'; MAX_LINE + 1];
        assert!(matches!(lines.push(&long), Err(Error::Server { .. })));
        let mut lines = Lines::default();
        let line = format!("data: {}\n", "a".repeat(MAX_LINE / 2));
        let many = line.repeat(3);
        assert!(matches!(
            lines.push(many.as_bytes()),
            Err(Error::Server { .. })
        ));
    }

    #[test]
    fn a_state_change_says_mail_calendar_or_both() {
        let only = |mail, calendar| Changed { mail, calendar };
        assert_eq!(
            Changed::of(r#"{"@type":"StateChange","changed":{"a1":{"Email":"s2"}}}"#),
            only(true, false)
        );
        assert_eq!(
            Changed::of(r#"{"changed":{"a1":{"CalendarEvent":"s9"}}}"#),
            only(false, true)
        );
        assert_eq!(
            Changed::of(r#"{"changed":{"a1":{"Mailbox":"m"},"a2":{"Calendar":"c"}}}"#),
            only(true, true)
        );
        // What it cannot read changed everything.
        for data in ["", "x", "[]", r#"{"changed":1}"#] {
            assert_eq!(Changed::of(data), Changed::ALL, "{data}");
        }
    }
}
