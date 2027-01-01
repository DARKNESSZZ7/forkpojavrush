//! The HTTP side: one authorized request to `users/me/…`, with errors mapped to
//! [`contract::Error`](hyperbox_core::contract::Error).

use std::collections::HashSet;
use std::sync::Arc;

use hyperbox_core::contract::Error;
use hyperbox_core::contract::Result;
use hyperbox_core::contract::source::TokenSource;
use hyperbox_core::debug_fetch::{self, Tag};
use hyperbox_net::http::Builder;
use hyperbox_net::{Answer, Gate, Http, Lane, Limiter, Pass, Received};
use reqwest::header::CONTENT_LENGTH;
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::time::Instant;

use crate::error;
use crate::labels;
use crate::quota;
use crate::wire::{BatchDelete, HistoryList, Message};

/// The body limit of normal Gmail API JSON answers (labels, lists, history, metadata).
const JSON_LIMIT: usize = 32 << 20;
/// The body limit of raw message and attachment downloads (covers Gmail's 50 MB received
/// messages in base64url JSON).
const RAW_LIMIT: usize = 80 << 20;
/// The query of a `messages.get` that answers with the labels and no part of the mail.
pub(crate) const LABELS_ONLY: &[(&str, &str)] = &[("format", "minimal")];

/// What the history says right before a delete.
#[derive(Default)]
pub(crate) struct Look {
    /// The Messages that left the trash and Spam.
    pub(crate) left: HashSet<String>,
    /// The history id of this look.
    pub(crate) now: Option<String>,
}

fn history_query<'a>(
    since: &'a str,
    kind: &'a str,
    page: Option<&'a str>,
) -> Vec<(&'a str, &'a str)> {
    let mut query = vec![
        ("startHistoryId", since),
        ("historyTypes", kind),
        ("maxResults", "500"),
    ];
    query.extend(page.map(|page| ("pageToken", page)));
    query
}

/// The builder of every client in this crate.
#[cfg(not(test))]
pub(crate) fn builder() -> Builder {
    Http::builder()
}

/// This crate's own tests run a fake Google under paused tokio time, which jumps to the next
/// timer while the fake answers.
#[cfg(test)]
pub(crate) fn builder() -> Builder {
    Http::builder().without_timeouts()
}

/// A base on this machine: only a test fake, which may use plain HTTP. Every other base gets
/// HTTPS only, and `Http` refuses a plain-HTTP request before it goes out.
pub(crate) fn loopback(base: &Url) -> bool {
    matches!(base.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Normal,
    Paged,
    Delivery,
}

pub struct Api {
    /// The account's transport, with its share of Gmail's per-user quota: every request
    /// spends from it, and a quota answer holds it.
    http: Http,
    /// The API root, such as `https://gmail.googleapis.com`.
    base: Url,
    token: Arc<dyn TokenSource>,
    /// One runner refreshes the token after a 401; the others wait for it.
    gate: Gate,
    json_limit: usize,
    raw_limit: usize,
}

impl Api {
    pub fn new(token: Arc<dyn TokenSource>, base_url: &str) -> Result<Self> {
        let base = Url::parse(base_url).map_err(|_| Error::Invalid("bad Gmail base URL".into()))?;
        if base.cannot_be_a_base() {
            return Err(Error::Invalid("bad Gmail base URL".into()));
        }
        let http = builder()
            .https_only(!loopback(&base))
            .build(
                Arc::new(Limiter::new(quota::BUDGET)),
                hyperbox_net::ErrorStatusHook(error::busy),
            )
            .map_err(|e| error::from_transport(e, false))?;
        Ok(Self {
            http,
            base,
            token,
            gate: Gate::default(),
            json_limit: JSON_LIMIT,
            raw_limit: RAW_LIMIT,
        })
    }

    /// `GET users/me/<path>?<query>` for the sync. A 400 on a request with a `pageToken` is
    /// `CursorExpired`.
    pub async fn get<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T> {
        self.get_in(Lane::Sync, path, query).await
    }

    pub(crate) async fn get_in<T: DeserializeOwned>(
        &self,
        lane: Lane,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<T> {
        let kind = if query.iter().any(|&(key, _)| key == "pageToken") {
            RequestKind::Paged
        } else {
            RequestKind::Normal
        };
        let raw = query.contains(&("format", "raw"));
        let req = self.request(Method::GET, path).query(query);
        let cost = Cost::new(quota::cost(&Method::GET, path, query), lane).traced(path, query);
        self.json(req, cost, kind, raw, None).await
    }

    /// [`Api::get_in`] for a download ahead of need: `None`, with nothing sent, when the
    /// lane's quota units are not there now. It never waits for units.
    pub(crate) async fn try_get_in<T: DeserializeOwned>(
        &self,
        lane: Lane,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Option<T>> {
        let mut cost = Cost::new(quota::cost(&Method::GET, path, query), lane);
        if !self.http.limiter().try_take(cost.units, lane).await {
            return Ok(None);
        }
        cost.paid = true;
        let raw = query.contains(&("format", "raw"));
        let req = self.request(Method::GET, path).query(query);
        self.json(req, cost, RequestKind::Normal, raw, None)
            .await
            .map(Some)
    }

    /// [`Api::get_in`] that reports the bytes of the answer as they arrive (contract v11).
    pub(crate) async fn get_watched<T: DeserializeOwned>(
        &self,
        lane: Lane,
        path: &[&str],
        received: &Received<'_>,
    ) -> Result<T> {
        let req = self.request(Method::GET, path);
        let cost = Cost::new(quota::cost(&Method::GET, path, &[]), lane);
        self.json(req, cost, RequestKind::Normal, true, Some(received))
            .await
    }

    /// `POST users/me/<path>?<query>` with a JSON body.
    pub async fn post<T: DeserializeOwned>(
        &self,
        path: &[&str],
        query: &[(&str, &str)],
        body: &impl Serialize,
    ) -> Result<T> {
        let req = self.request(Method::POST, path).query(query).json(body);
        let cost = Cost::new(quota::cost(&Method::POST, path, query), Lane::Now);
        let kind = if path == ["messages", "send"] {
            RequestKind::Delivery
        } else {
            RequestKind::Normal
        };
        self.json(req, cost, kind, false, None).await
    }

    /// `POST users/me/<path>` with no body; the answer is not read.
    pub async fn post_empty(&self, lane: Lane, path: &[&str]) -> Result<()> {
        let req = self.request(Method::POST, path).header(CONTENT_LENGTH, 0);
        self.post_request(lane, path, req).await
    }

    /// `POST users/me/<path>` with a JSON body; the answer is not read.
    pub async fn post_unread(
        &self,
        lane: Lane,
        path: &[&str],
        body: &impl Serialize,
    ) -> Result<()> {
        let req = self.request(Method::POST, path).json(body);
        self.post_request(lane, path, req).await
    }

    /// `PATCH users/me/<path>` with a JSON body; the answer is not read.
    pub async fn patch_unread(
        &self,
        lane: Lane,
        path: &[&str],
        body: &impl Serialize,
    ) -> Result<()> {
        let cost = Cost::new(quota::cost(&Method::PATCH, path, &[]), lane);
        let req = self.request(Method::PATCH, path).json(body);
        self.send(req, cost, RequestKind::Normal, false, None)
            .await
            .map(drop)
    }

    /// `DELETE users/me/<path>`.
    pub(crate) async fn delete(&self, path: &[&str]) -> Result<()> {
        let cost = Cost::new(quota::cost(&Method::DELETE, path, &[]), Lane::Now);
        let req = self.request(Method::DELETE, path);
        self.send(req, cost, RequestKind::Normal, false, None)
            .await
            .map(drop)
    }

    async fn post_request(&self, lane: Lane, path: &[&str], req: RequestBuilder) -> Result<()> {
        let cost = Cost::new(quota::cost(&Method::POST, path, &[]), lane);
        self.send(req, cost, RequestKind::Normal, false, None)
            .await
            .map(drop)
    }

    pub async fn put_draft<T: DeserializeOwned>(
        &self,
        id: &str,
        body: &impl Serialize,
    ) -> Result<T> {
        let path = ["drafts", id];
        let req = self.request(Method::PUT, &path).json(body);
        self.json(
            req,
            Cost::new(quota::cost(&Method::PUT, &path, &[]), Lane::Sync),
            RequestKind::Normal,
            false,
            None,
        )
        .await
    }

    pub async fn delete_draft(&self, id: &str) -> Result<()> {
        let path = ["drafts", id];
        self.send(
            self.request(Method::DELETE, &path),
            Cost::new(quota::cost(&Method::DELETE, &path, &[]), Lane::Sync),
            RequestKind::Normal,
            false,
            None,
        )
        .await
        .map(drop)
    }

    /// Deletes a Message for good when `may_go` accepts its labels. `false`: it stays.
    ///
    /// Gmail has no delete with a condition, so nothing waits between the look at the labels and
    /// the delete: the units of both are spent before, and both go with the same token. A new
    /// token starts again with the look.
    pub(crate) async fn delete_message(
        &self,
        id: &str,
        may_go: impl Fn(&[String]) -> bool,
        lane: Lane,
    ) -> Result<bool> {
        let units = quota::cost(&Method::GET, &["messages", id], LABELS_ONLY)
            + quota::cost(&Method::DELETE, &["messages", id], &[]);
        let cost = Cost::new(units, lane);
        self.pay(cost).await;
        let pass = self.gate.pass().await;
        let token = self.token.access_token().await?;
        let mut answer = self.look_and_delete(id, &may_go, &token, cost).await?;
        if answer.as_ref().is_some_and(|a| a.refresh) {
            let token = self.new_token(pass, &token).await?;
            self.pay(cost).await;
            answer = self.look_and_delete(id, &may_go, &token, cost).await?;
            if answer.as_ref().is_some_and(|a| a.refresh) {
                self.token.invalidate(&token);
            }
        }
        let Some(answer) = answer else {
            return Ok(false);
        };
        self.body(answer, RequestKind::Normal, false).await?;
        Ok(true)
    }

    /// The answer to the delete, or to a look that failed. `None`: `may_go` refused the labels.
    async fn look_and_delete(
        &self,
        id: &str,
        may_go: &impl Fn(&[String]) -> bool,
        token: &str,
        cost: Cost,
    ) -> Result<Option<Answer>> {
        let (path, kind, limit) = (["messages", id], RequestKind::Normal, self.json_limit);
        let look = self.request(Method::GET, &path).query(LABELS_ONLY);
        let answer = self.attempt(look, token, cost, kind, limit, None).await?;
        if !answer.is_success() {
            return Ok(Some(answer));
        }
        let message: Message = serde_json::from_slice(&answer.body).map_err(error::bad_json)?;
        if !may_go(&message.label_ids.unwrap_or_default()) {
            return Ok(None);
        }
        let delete = self.request(Method::DELETE, &path);
        let answer = self.attempt(delete, token, cost, kind, limit, None).await?;
        if answer.status == StatusCode::FORBIDDEN && answer.busy.is_none() {
            return Err(error::may_not_delete());
        }
        Ok(Some(answer))
    }

    /// Deletes for good those of `ids` that did not leave the trash and Spam after the history id
    /// `since`, from before the list that showed them there. `None`: Gmail does not have this
    /// history any more, so all stay.
    ///
    /// As in [`Self::delete_message`], nothing waits between the last look and the delete.
    pub(crate) async fn delete_listed(
        &self,
        ids: &[&str],
        since: &str,
        lane: Lane,
    ) -> Result<Option<Look>> {
        let units = quota::cost(&Method::GET, &["history"], &[])
            + quota::cost(&Method::POST, &["messages", "batchDelete"], &[]);
        let cost = Cost::new(units, lane);
        self.pay(cost).await;
        let pass = self.gate.pass().await;
        let token = self.token.access_token().await?;
        let (mut look, mut answer) = self
            .look_and_delete_listed(ids, since, &token, cost)
            .await?;
        if answer.as_ref().is_some_and(|a| a.refresh) {
            let token = self.new_token(pass, &token).await?;
            self.pay(cost).await;
            (look, answer) = self
                .look_and_delete_listed(ids, since, &token, cost)
                .await?;
            if answer.as_ref().is_some_and(|a| a.refresh) {
                self.token.invalidate(&token);
            }
        }
        match (look, answer) {
            (None, Some(answer)) if answer.status == StatusCode::NOT_FOUND => Ok(None),
            (look, None) => Ok(look),
            (look, Some(answer)) => {
                self.body(answer, RequestKind::Normal, false).await?;
                Ok(look)
            }
        }
    }

    /// The look, or `None` when it failed, and the last answer. Without an answer all of them left.
    async fn look_and_delete_listed(
        &self,
        ids: &[&str],
        since: &str,
        token: &str,
        cost: Cost,
    ) -> Result<(Option<Look>, Option<Answer>)> {
        let (kind, limit) = (RequestKind::Normal, self.json_limit);
        let mut seen = Look::default();
        let mut page: Option<String> = None;
        loop {
            // A later page is as new as its request, so a wait before it is no risk.
            let look = self
                .request(Method::GET, &["history"])
                .query(&history_query(since, "labelRemoved", page.as_deref()));
            let answer = self.attempt(look, token, cost, kind, limit, None).await?;
            if !answer.is_success() {
                return Ok((None, Some(answer)));
            }
            let list: HistoryList =
                serde_json::from_slice(&answer.body).map_err(error::bad_json)?;
            for change in list.history.into_iter().flat_map(|h| h.labels_removed) {
                let labels = change.message.label_ids.unwrap_or_default();
                if !labels::in_trash_or_spam(&labels) {
                    seen.left.insert(change.message.id);
                }
            }
            seen.now = list.history_id.or(seen.now);
            match list.next_page_token {
                Some(next) if page.as_ref() != Some(&next) => page = Some(next),
                Some(_) => {
                    return Err(Error::Server {
                        message: "Gmail gave the same page two times".into(),
                        retry_after: None,
                    });
                }
                None => break,
            }
            let more = quota::cost(&Method::GET, &["history"], &[]);
            self.pay(Cost::new(more, cost.lane)).await;
        }
        let ids: Vec<&str> = (ids.iter().copied())
            .filter(|id| !seen.left.contains(*id))
            .collect();
        if ids.is_empty() {
            return Ok((Some(seen), None));
        }
        let delete = self
            .request(Method::POST, &["messages", "batchDelete"])
            .json(&BatchDelete { ids });
        let answer = self.attempt(delete, token, cost, kind, limit, None).await?;
        if answer.status == StatusCode::FORBIDDEN && answer.busy.is_none() {
            return Err(error::may_not_delete());
        }
        Ok((Some(seen), Some(answer)))
    }

    /// The Messages that were deleted for good after the history id `since`, as far as Gmail knows.
    pub(crate) async fn deleted_since(&self, since: &str, lane: Lane) -> Result<HashSet<String>> {
        let mut deleted = HashSet::new();
        let mut page: Option<String> = None;
        loop {
            let query = history_query(since, "messageDeleted", page.as_deref());
            let list: HistoryList = match self.get_in(lane, &["history"], &query).await {
                Err(Error::NotFound(_) | Error::CursorExpired(_)) => return Ok(deleted),
                list => list?,
            };
            let gone = list.history.into_iter().flat_map(|h| h.messages_deleted);
            deleted.extend(gone.map(|change| change.message.id));
            match list.next_page_token {
                Some(next) if page.as_ref() != Some(&next) => page = Some(next),
                _ => return Ok(deleted),
            }
        }
    }

    /// The URL of `users/me/<path>`. Each segment is percent-encoded, so ids from the server or
    /// the store cannot change the path.
    fn url(&self, path: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("checked in new: the base URL can be a base")
            .pop_if_empty()
            .extend(["gmail", "v1", "users", "me"])
            .extend(path);
        url
    }

    fn request(&self, method: Method, path: &[&str]) -> RequestBuilder {
        self.http.request(method, self.url(path))
    }

    async fn json<T: DeserializeOwned>(
        &self,
        req: RequestBuilder,
        cost: Cost,
        kind: RequestKind,
        raw: bool,
        received: Option<&Received<'_>>,
    ) -> Result<T> {
        let body = self.send(req, cost, kind, raw, received).await?;
        serde_json::from_slice(&body).map_err(|e| {
            if kind == RequestKind::Delivery {
                Error::SendUnconfirmed
            } else {
                error::bad_json(e)
            }
        })
    }

    /// Adds a token, sends, and gives the body of a success answer. On a 401 the request goes once
    /// more with a new token. A second 401 is `Auth`.
    async fn send(
        &self,
        req: RequestBuilder,
        cost: Cost,
        kind: RequestKind,
        raw: bool,
        received: Option<&Received<'_>>,
    ) -> Result<Vec<u8>> {
        let limit = if raw { self.raw_limit } else { self.json_limit };
        // Our bodies are bytes, never streams, so the clone is always there.
        let retry = req.try_clone();
        self.pay(cost).await;
        let pass = self.gate.pass().await;
        let token = self.token.access_token().await?;
        let mut answer = self
            .attempt(req, &token, cost, kind, limit, received)
            .await?;
        if answer.refresh {
            let token = self.new_token(pass, &token).await?;
            if let Some(retry) = retry {
                let cost = Cost {
                    paid: false,
                    ..cost
                };
                self.pay(cost).await;
                answer = self
                    .attempt(retry, &token, cost, kind, limit, received)
                    .await?;
                if answer.refresh {
                    self.token.invalidate(&token);
                }
            }
        }
        self.body(answer, kind, raw).await
    }

    /// After a 401 one runner drops the refused token and gets a new one, while the account's
    /// other runners wait at the gate.
    async fn new_token(&self, pass: Pass, refused: &str) -> Result<String> {
        self.gate
            .refresh(
                pass,
                || self.token.invalidate(refused),
                || self.token.access_token(),
            )
            .await
    }

    /// The body of a success answer, or the error for it. A quota answer slows the account down.
    async fn body(&self, answer: Answer, kind: RequestKind, raw: bool) -> Result<Vec<u8>> {
        if answer.is_success() {
            Ok(answer.body)
        } else {
            if kind == RequestKind::Delivery && !answer.status.is_client_error() {
                return Err(Error::SendUnconfirmed);
            }
            if error::is_quota(answer.status, answer.busy) {
                self.http.limiter().slow_down().await;
                return Err(error::from_status(
                    answer.status,
                    answer.busy,
                    kind == RequestKind::Paged,
                ));
            }
            if answer.too_large {
                return Err(error::too_large(raw));
            }
            Err(error::from_status(
                answer.status,
                answer.busy,
                kind == RequestKind::Paged,
            ))
        }
    }

    async fn pay(&self, cost: Cost) {
        let asked = Instant::now();
        if !cost.paid {
            self.http.limiter().take(cost.units, cost.lane).await;
        }
        if let Some(tag) = cost.trace {
            let what = format!("gmail: quota wait ({:?} lane)", cost.lane);
            debug_fetch::stage(tag, &what, Some(asked.elapsed()));
        }
    }

    /// One try with `token`.
    async fn attempt(
        &self,
        req: RequestBuilder,
        token: &str,
        cost: Cost,
        kind: RequestKind,
        limit: usize,
        received: Option<&Received<'_>>,
    ) -> Result<Answer> {
        let sent = Instant::now();
        let answer = self
            .http
            .send_limited(req.bearer_auth(token), received, limit)
            .await
            .map_err(|e| error::from_transport(e, kind == RequestKind::Delivery));
        if let Some(tag) = cost.trace {
            debug_fetch::stage(tag, "gmail: network", Some(sent.elapsed()));
        }
        answer
    }
}

/// The quota units of a request, and its lane. User actions (modify, trash, send, insert) go
/// in [`Lane::Now`]: a person waits for them too. A change of many Messages goes in [`Lane::Bulk`].
#[derive(Clone, Copy)]
struct Cost {
    units: u32,
    lane: Lane,
    /// The first try spent its units already ([`Api::try_get_in`]); a retry after a 401 pays.
    paid: bool,
    /// A body download under `HYPERBOX_DEBUG_FETCH`: its stages go to the log.
    trace: Option<Tag>,
}

impl Cost {
    fn new(units: u32, lane: Lane) -> Self {
        Self {
            units,
            lane,
            paid: false,
            trace: None,
        }
    }

    /// Traces a whole message (`messages/<id>?format=raw`) when the debug switch is on.
    fn traced(mut self, path: &[&str], query: &[(&str, &str)]) -> Self {
        if let ["messages", id] = path
            && query.contains(&("format", "raw"))
            && debug_fetch::on()
        {
            self.trace = Some(Tag::of(id));
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperbox_core::contract::BoxFuture;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Barrier;
    use wiremock::matchers::{header, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct Tokens {
        first_reads: Option<Barrier>,
        invalidations: AtomicUsize,
    }

    impl TokenSource for Tokens {
        fn access_token(&self) -> BoxFuture<'_, Result<String>> {
            Box::pin(async {
                if self.invalidations.load(Ordering::SeqCst) == 0 {
                    if let Some(barrier) = &self.first_reads {
                        barrier.wait().await;
                    }
                    return Ok("expired".into());
                }
                Ok("fresh".into())
            })
        }

        fn invalidate(&self, _: &str) {
            self.invalidations.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn plain_http_goes_only_to_a_fake_on_this_machine() {
        let server = MockServer::start().await;
        Mock::given(path("/gmail/v1/users/me/labels"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .expect(1)
            .mount(&server)
            .await;
        let tokens = || {
            Arc::new(Tokens {
                first_reads: None,
                invalidations: AtomicUsize::new(0),
            })
        };
        let remote = Api::new(tokens(), "http://example.com/").unwrap();
        let local = Api::new(tokens(), &server.uri()).unwrap();

        let refused = remote.get::<serde_json::Value>(&["labels"], &[]).await;
        local
            .get::<serde_json::Value>(&["labels"], &[])
            .await
            .unwrap();

        let Err(Error::Invalid(text)) = refused else {
            panic!("{refused:?}");
        };
        assert!(text.contains("only HTTPS"), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_gmail_requests_repair_one_refused_token() {
        let server = MockServer::start().await;
        for (token, status) in [("Bearer expired", 401), ("Bearer fresh", 200)] {
            Mock::given(header("authorization", token))
                .respond_with(ResponseTemplate::new(status).set_body_string("{}"))
                .expect(2)
                .mount(&server)
                .await;
        }
        let tokens = Arc::new(Tokens {
            first_reads: Some(Barrier::new(2)),
            invalidations: AtomicUsize::new(0),
        });
        let api = Api::new(tokens.clone(), &server.uri()).unwrap();
        let request = || api.get::<serde_json::Value>(&["labels"], &[]);
        let (first, second) = tokio::join!(request(), request());
        first.unwrap();
        second.unwrap();
        assert_eq!(tokens.invalidations.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn gmail_retry_after_holds_all_three_lanes() {
        let server = MockServer::start().await;
        Mock::given(path("/gmail/v1/users/me/labels"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30"))
            .mount(&server)
            .await;
        let api = Api::new(
            Arc::new(Tokens {
                first_reads: None,
                invalidations: AtomicUsize::new(0),
            }),
            &server.uri(),
        )
        .unwrap();
        let result = api.get::<serde_json::Value>(&["labels"], &[]).await;
        assert!(matches!(
            result,
            Err(Error::Server {
                retry_after: Some(30),
                ..
            })
        ));
        for lane in [Lane::Now, Lane::Sync, Lane::Background] {
            assert!(!api.http.limiter().try_take(1, lane).await);
        }
        let start = Instant::now();
        api.http.limiter().take(1, Lane::Now).await;
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_waits_between_the_labels_and_the_delete() {
        use futures_util::FutureExt;
        use wiremock::matchers::method;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id": "m1"}"#))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(204))
            .expect(2)
            .mount(&server)
            .await;
        let api = Api::new(tokens(), &server.uri()).unwrap();
        let limiter = api.http.limiter();

        assert_eq!(
            api.delete_message("m1", |_| true, Lane::Now).await,
            Ok(true)
        );
        // Both requests are paid: 20 and 10 of the 100 units that can go at once.
        assert!(!limiter.try_take(71, Lane::Now).await);

        // Another request of the account gets a 429 with `Retry-After` at the worst moment.
        let hold = |_: &[String]| {
            let until = Instant::now() + Duration::from_secs(60);
            limiter.throttle(until).now_or_never().unwrap();
            true
        };
        let start = Instant::now();
        assert_eq!(api.delete_message("m1", hold, Lane::Now).await, Ok(true));
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn calendar_retry_after_holds_the_other_grant() {
        use crate::calendar::{GoogleCalendar, RequestLimiter};
        use wiremock::matchers::method;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30"))
            .expect(2)
            .mount(&server)
            .await;
        let limiter = RequestLimiter::new();
        let client = || {
            GoogleCalendar::with_limiter(
                Arc::new(Tokens {
                    first_reads: None,
                    invalidations: AtomicUsize::new(0),
                }),
                &server.uri(),
                limiter.clone(),
            )
            .unwrap()
        };
        let reader = client();
        let writer = client();
        for (client, wait) in [(&reader, 0), (&writer, 30)] {
            let start = Instant::now();
            assert!(matches!(
                client.calendars().await,
                Err(Error::Server {
                    retry_after: Some(30),
                    ..
                })
            ));
            assert_eq!(start.elapsed(), Duration::from_secs(wait));
        }
    }
    // Send valid headers, then close the connection before Content-Length bytes arrive.
    fn interrupted_server(statuses: &[u16]) -> String {
        scripted_server(statuses.iter().map(|&status| (status, None)).collect())
    }

    fn scripted_server(responses: Vec<(u16, Option<&'static str>)>) -> String {
        use std::io::{BufRead, BufReader, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for (status, complete_body) in responses {
                let (mut socket, _) = server.accept().unwrap();
                let mut reader = BufReader::new(&socket);
                let mut line = String::new();
                let mut length = 0;
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                std::io::Read::read_exact(&mut reader, &mut vec![0; length]).unwrap();
                let length = complete_body.map_or(99, str::len);
                let body = complete_body.unwrap_or("x");
                write!(socket, "HTTP/1.1 {status} response\r\nContent-Length: {length}\r\nRetry-After: 37\r\nConnection: close\r\n\r\n{body}").unwrap();
            }
        });
        url
    }

    fn tokens() -> Arc<Tokens> {
        Arc::new(Tokens {
            first_reads: None,
            invalidations: AtomicUsize::new(0),
        })
    }

    #[tokio::test(start_paused = true)]
    async fn cut_quota_body_preserves_wait_and_download_progress() {
        let api = Api::new(tokens(), &interrupted_server(&[429])).unwrap();
        let result = api
            .get_watched::<serde_json::Value>(Lane::Now, &["labels"], &|_| {
                panic!("error body progress")
            })
            .await;
        assert!(matches!(
            result,
            Err(Error::Server {
                retry_after: Some(37),
                ..
            })
        ));
        let start = Instant::now();
        api.http.limiter().take(1, Lane::Now).await;
        assert_eq!(start.elapsed(), Duration::from_secs(37));
    }

    #[tokio::test(start_paused = true)]
    async fn interrupted_delivery_replays_only_after_refusal() {
        for (statuses, auth) in [
            (&[401, 401][..], true),
            (&[401, 200], false),
            (&[503][..], false),
        ] {
            let token = tokens();
            let api = Api::new(token.clone(), &interrupted_server(statuses)).unwrap();
            let result = api
                .post::<serde_json::Value>(&["messages", "send"], &[], &"mail")
                .await;
            if auth {
                assert!(matches!(result, Err(Error::Auth(_))));
            } else {
                assert!(matches!(result, Err(Error::SendUnconfirmed)));
            }
            assert_eq!(
                token.invalidations.load(Ordering::SeqCst),
                statuses.iter().filter(|&&s| s == 401).count()
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn interrupted_calendar_headers_drive_sign_in() {
        use crate::calendar::GoogleCalendar;
        let token = tokens();
        let client = GoogleCalendar::new(token.clone(), &interrupted_server(&[401, 401])).unwrap();
        assert!(matches!(client.calendars().await, Err(Error::Auth(_))));
        assert_eq!(token.invalidations.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn new_request_waits_for_token_publication() {
        use tokio::sync::Notify;
        struct Publishing {
            started: Notify,
            release: Notify,
            reads: AtomicUsize,
        }
        impl TokenSource for Publishing {
            fn invalidate(&self, token: &str) {
                assert_eq!(token, "expired");
            }
            fn access_token(&self) -> BoxFuture<'_, Result<String>> {
                Box::pin(async {
                    match self.reads.fetch_add(1, Ordering::SeqCst) {
                        0 => return Ok("expired".into()),
                        1 => {
                            self.started.notify_one();
                            self.release.notified().await;
                        }
                        _ => {}
                    }
                    Ok("fresh".into())
                })
            }
        }
        let server = MockServer::start().await;
        for (token, status, count) in [("Bearer expired", 401, 1), ("Bearer fresh", 200, 2)] {
            Mock::given(header("authorization", token))
                .respond_with(ResponseTemplate::new(status).set_body_string("{}"))
                .expect(count)
                .mount(&server)
                .await;
        }
        let tokens = Arc::new(Publishing {
            started: Notify::new(),
            release: Notify::new(),
            reads: AtomicUsize::new(0),
        });
        let api = Api::new(tokens.clone(), &server.uri()).unwrap();
        let request = || api.get::<serde_json::Value>(&["labels"], &[]);
        let second = async {
            tokens.started.notified().await;
            let mut request = Box::pin(request());
            assert!(futures_util::poll!(&mut request).is_pending());
            assert_eq!(tokens.reads.load(Ordering::SeqCst), 2);
            tokens.release.notify_one();
            request.await
        };
        let (a, b) = tokio::join!(request(), second);
        a.unwrap();
        b.unwrap();
    }

    #[tokio::test]
    async fn gmail_answers_over_their_size_limit_stop_without_reading_all() {
        let server = MockServer::start().await;
        let big = format!(r#"{{"id":"{}"}}"#, "x".repeat(2048));
        Mock::given(path("/gmail/v1/users/me/labels"))
            .respond_with(ResponseTemplate::new(200).set_body_string(big.clone()))
            .mount(&server)
            .await;
        Mock::given(path("/gmail/v1/users/me/messages/m1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(big.clone()))
            .mount(&server)
            .await;
        Mock::given(path("/gmail/v1/users/me/messages/send"))
            .respond_with(ResponseTemplate::new(200).set_body_string(big))
            .mount(&server)
            .await;
        let mut api = Api::new(tokens(), &server.uri()).unwrap();
        api.json_limit = 512;
        api.raw_limit = 1024;

        let list = api.get::<serde_json::Value>(&["labels"], &[]).await;
        assert!(matches!(list, Err(Error::Server { .. })), "{list:?}");

        let raw = api
            .get_in::<serde_json::Value>(Lane::Now, &["messages", "m1"], &[("format", "raw")])
            .await;
        assert!(matches!(raw, Err(Error::Rejected(_))), "{raw:?}");

        let sent = api
            .post::<serde_json::Value>(&["messages", "send"], &[], &"mail")
            .await;
        assert_eq!(sent, Err(Error::SendUnconfirmed));
    }

    #[tokio::test]
    async fn calendar_answer_over_the_size_limit_is_a_server_error() {
        use crate::calendar::GoogleCalendar;
        let server = MockServer::start().await;
        let body = format!(
            r#"{{"kind":"calendar#calendarList","etag":"{}","items":[]}}"#,
            "x".repeat(2048)
        );
        Mock::given(path("/calendar/v3/users/me/calendarList"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        let client = GoogleCalendar::new(tokens(), &server.uri())
            .unwrap()
            .with_response_limit(512);

        let err = client.calendars().await.unwrap_err();
        assert!(
            matches!(&err, Error::Server { message, .. } if message.contains("too large")),
            "{err:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn calendar_429_slows_down_its_limiter() {
        use crate::calendar::{GoogleCalendar, RequestLimiter};
        use wiremock::matchers::method;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"kind":"calendar#calendarList","items":[]}"#),
            )
            .mount(&server)
            .await;

        let limiter = RequestLimiter::new();
        let client =
            GoogleCalendar::with_limiter(tokens(), &server.uri(), limiter.clone()).unwrap();
        // First request hits 429 with 1 s Retry-After and halves the rate from 400/min to 200/min.
        assert!(matches!(
            client.calendars().await,
            Err(Error::Server {
                retry_after: Some(1),
                ..
            })
        ));
        // Next request clears the 1 s hold, then a third waits ~300 ms (200/min) instead of ~150 ms.
        client.calendars().await.unwrap();
        let before = Instant::now();
        // Bypass the calendar list etag cache by using a second client on the shared limiter.
        let second = GoogleCalendar::with_limiter(tokens(), &server.uri(), limiter).unwrap();
        second.calendars().await.unwrap();
        assert!(
            before.elapsed() >= Duration::from_millis(290),
            "expected halved rate (>= 290 ms), got {:?}",
            before.elapsed()
        );
    }
}
