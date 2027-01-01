//! Sending (RFC 8621 §7): the message is uploaded, then one request imports it and submits it.
//!
//! - The envelope comes from the message's own header, as for SMTP: the sender from `Sender`
//!   or `From`, the recipients from `To`, `Cc` and `Bcc`. The uploaded copy has no `Bcc`.
//! - The identity is the one whose address is the sender, or a wildcard identity of its
//!   domain (`*@example.com`). None is `Rejected`: the server would refuse the From address.
//! - `Email/import` puts the message in Drafts (`$draft`), and `EmailSubmission/set` refers to
//!   it by its creation id in the same request. On success the server moves it to Sent and
//!   takes `$draft` off (`onSuccessUpdateEmail`), so the server keeps the Sent copy.
//! - One request does both, so a request that never arrived left nothing on the server. An
//!   answer cut after the request went out, a server error or an unreadable answer is
//!   `SendUnconfirmed`: the server may have sent it. A refused submission sent nothing: its
//!   imported copy is destroyed, and the refusal is the error.

use hyperbox_core::contract::source::SentCopy;
use hyperbox_core::contract::{Error, Result};
use hyperbox_mime::headers;
use hyperbox_net::Lane;
use serde_json::{Map, Value, json};

use crate::api::{Api, Body, Call};
use crate::error;
use crate::session::is_id;

pub(crate) async fn send(api: &Api, raw: &[u8]) -> Result<SentCopy> {
    let session = api.session_in(Lane::Now).await?;
    if !session.submission {
        return Err(Error::Rejected("this JMAP account cannot send mail".into()));
    }
    let (sender, recipients) = headers::envelope(raw);
    let sender = sender.ok_or_else(|| Error::Rejected("the message has no From address".into()))?;
    if recipients.is_empty() {
        return Err(Error::Rejected("the message has no recipients".into()));
    }
    let account = session.account.clone();
    let place = Place::find(api, &account).await?;
    let identity = identity(api, &account, &sender).await?;
    let blob = api
        .upload(Body {
            bytes: headers::without_bcc(raw),
            kind: "message/rfc822",
        })
        .await?;

    let mut on_success = Map::new();
    if let Some(sent) = &place.sent {
        on_success.insert(format!("mailboxIds/{}", place.drafts), Value::Null);
        on_success.insert(format!("mailboxIds/{sent}"), Value::Bool(true));
    }
    on_success.insert("keywords/$draft".into(), Value::Null);
    let rcpt_to: Vec<Value> = recipients.iter().map(|r| json!({ "email": r })).collect();
    let calls = [
        Call {
            name: "Email/import",
            args: json!({
                "accountId": account,
                "emails": { "m": {
                    "blobId": blob,
                    "mailboxIds": { &place.drafts: true },
                    "keywords": { "$draft": true, "$seen": true },
                } },
            }),
        },
        Call {
            name: "EmailSubmission/set",
            args: json!({
                "accountId": account,
                "create": { "s": {
                    "emailId": "#m",
                    "identityId": identity,
                    "envelope": { "mailFrom": { "email": sender }, "rcptTo": rcpt_to },
                } },
                "onSuccessUpdateEmail": { "#s": on_success },
            }),
        },
    ];
    let mut answers = api.submit(&calls).await?.into_iter();
    let (imported, submitted) = (answers.next(), answers.next());
    let email = imported
        .as_ref()
        .and_then(|a| a["created"]["m"]["id"].as_str())
        .filter(|id| is_id(id))
        .map(str::to_owned);
    let Some(email) = email else {
        // Nothing was imported, so nothing was sent.
        let refusal = imported.map(|a| a["notCreated"]["m"].clone());
        return Err(refused(refusal.as_ref()));
    };
    let submitted = submitted.ok_or(Error::SendUnconfirmed)?;
    if submitted["created"].get("s").is_some() {
        return Ok(SentCopy::ServerKept(Some(email)));
    }
    let Some(refusal) = submitted["notCreated"].get("s") else {
        return Err(Error::SendUnconfirmed);
    };
    // Refused: nothing left. The imported copy goes; if that fails, a draft stays, which the
    // person can see and delete.
    let destroy = Call {
        name: "Email/set",
        args: json!({ "accountId": account, "destroy": [email] }),
    };
    let _ = api.call_in(&[destroy], Lane::Now).await;
    Err(refused(Some(refusal)))
}

/// Where a sent message goes: Drafts while it waits, then Sent.
struct Place {
    drafts: String,
    sent: Option<String>,
}

impl Place {
    async fn find(api: &Api, account: &str) -> Result<Self> {
        let query = |role: &str| Call {
            name: "Mailbox/query",
            args: json!({ "accountId": account, "filter": { "role": role } }),
        };
        let answers = api
            .call_in(&[query("drafts"), query("sent")], Lane::Now)
            .await?;
        let first = |answer: &Value| -> Result<Option<String>> {
            match answer["ids"].as_array().and_then(|ids| ids.first()) {
                None => Ok(None),
                Some(id) => id
                    .as_str()
                    .filter(|id| is_id(id))
                    .map(|id| Some(id.to_owned()))
                    .ok_or_else(|| error::unreadable()),
            }
        };
        let (drafts, sent) = (first(&answers[0])?, first(&answers[1])?);
        // A message waits in Drafts; without Drafts it goes to Sent at once.
        match (drafts, sent) {
            (Some(drafts), sent) => Ok(Self { drafts, sent }),
            (None, Some(sent)) => Ok(Self {
                drafts: sent,
                sent: None,
            }),
            (None, None) => Err(Error::Rejected(
                "this account has no Drafts or Sent folder".into(),
            )),
        }
    }
}

/// The identity that may send as `sender`: its own address, else its domain's wildcard.
async fn identity(api: &Api, account: &str, sender: &str) -> Result<String> {
    let call = Call {
        name: "Identity/get",
        args: json!({ "accountId": account, "properties": ["email"] }),
    };
    let answer = api.call_in(&[call], Lane::Now).await?.remove(0);
    let list = answer["list"].as_array().cloned().unwrap_or_default();
    let domain = sender.rsplit_once('@').map(|(_, d)| d).unwrap_or("");
    let matches = |pattern: &str| {
        pattern.eq_ignore_ascii_case(sender)
            || pattern
                .strip_prefix("*@")
                .is_some_and(|d| d.eq_ignore_ascii_case(domain))
    };
    let exact = list.iter().find(|i| {
        i["email"]
            .as_str()
            .is_some_and(|e| e.eq_ignore_ascii_case(sender))
    });
    let found = exact.or_else(|| {
        list.iter()
            .find(|i| i["email"].as_str().is_some_and(matches))
    });
    found
        .and_then(|i| i["id"].as_str())
        .filter(|id| is_id(id))
        .map(str::to_owned)
        .ok_or_else(|| {
            Error::Rejected("this JMAP account cannot send from this From address".into())
        })
}

/// A refused import or submission (a SetError, RFC 8620 §5.3 and RFC 8621 §7.5): nothing was
/// sent. Only `rateLimit` can work later.
fn refused(refusal: Option<&Value>) -> Error {
    let kind = refusal.and_then(|r| r["type"].as_str()).unwrap_or("");
    if kind == "rateLimit" {
        return Error::Server {
            message: "the JMAP server asked Hyperbox to wait".into(),
            retry_after: None,
        };
    }
    error::from_method("the message", &json!({ "type": kind }))
}
