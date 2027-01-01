//! One account's HTTP transport (docs/adr/0016 D1): the one reqwest client every backend
//! builds with, and the answer path every request of the account goes through.
//!
//! - [`Http::builder`]: rustls only, HTTPS only (a plain-HTTP URL is refused before any
//!   request; only a test fake turns this off), redirects followed on the same origin only (a
//!   redirect to another host would carry the bearer token there), a connect timeout and a
//!   read timeout.
//! - [`Transport`]: what a request without a whole answer gives. Its text never holds the URL
//!   (it holds message ids), a token or a header.
//! - [`ResponseHook`]: the backend's look at each answer. When it says "busy" (a 429, a 503
//!   with `Retry-After`, a rate 403, a busy code inside a 2xx body), [`Http::send`] holds every
//!   lane of the account's [`Limiter`] for that long and marks the [`Answer`], so the backend
//!   maps it to `Server { retry_after }` and never reads it as a success.
//!
//! The backend keeps its token, its quota costs and its error mapping; the 401 path goes
//! through the account's [`Gate`](crate::Gate) in the backend (one runner refreshes, the others
//! wait).

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use tokio::time::{Instant, timeout};

use crate::Limiter;
use crate::backoff::MAX_RETRY_AFTER;
use crate::upload::{in_pieces, within};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Time without any bytes to or from the server. Not a limit on the whole request, so a large
/// attachment on a slow line still works.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const SILENT: &str = "the server stopped answering";

/// A request that got no whole answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    /// The request could not be made: a bad URL or header, or a client that cannot start.
    Invalid(String),
    /// No connection: nothing reached the server.
    Offline(String),
    /// The request went out and the answer did not come, or not whole: a timeout, a cut
    /// connection. `status` when the status line came before the cut.
    Cut {
        status: Option<StatusCode>,
        message: String,
    },
}

/// Response headers and body. A header-defined error can have an empty body after a cut
/// (`cut`).
#[derive(Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    /// The seconds the server asked us to wait, when the hook called this answer busy. Every
    /// lane of the account is held that long already.
    pub busy: Option<u64>,
    /// The backend must repair the credential before it retries.
    pub refresh: bool,
    /// The body was longer than the caller's limit ([`Http::send_limited`]); `body` is empty.
    pub too_large: bool,
    /// The headers decided the answer (a busy hold, a refresh, a conflict) and then the body
    /// was cut; `body` is empty. A read can act on the headers; a send cannot know what the
    /// server did.
    pub cut: bool,
}

impl Answer {
    /// A success that the hook did not call busy.
    pub fn is_success(&self) -> bool {
        self.status.is_success() && self.busy.is_none() && !self.refresh && !self.too_large
    }
}

/// The backend's look at each answer: the seconds to wait when the answer says "busy" (a 429,
/// a 503 with `Retry-After`, a rate 403, a busy code inside a 2xx body), `None` for every
/// other answer. The backend gives the default when the server names no time.
pub trait ResponseHook: Send + Sync {
    /// True when a successful status needs its body checked before reporting progress.
    fn checks_success_body(&self) -> bool {
        true
    }

    fn needs_refresh(&self, status: StatusCode) -> bool {
        status == StatusCode::UNAUTHORIZED
    }

    fn busy(&self, status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Option<u64>;
}

impl<F> ResponseHook for F
where
    F: Fn(StatusCode, &HeaderMap, &[u8]) -> Option<u64> + Send + Sync,
{
    fn busy(&self, status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Option<u64> {
        self(status, headers, body)
    }
}

/// A provider that only throttles on HTTP error statuses can stream successful downloads.
pub struct ErrorStatusHook<F>(pub F);

impl<F> ResponseHook for ErrorStatusHook<F>
where
    F: Fn(StatusCode, &HeaderMap, &[u8]) -> Option<u64> + Send + Sync,
{
    fn checks_success_body(&self) -> bool {
        false
    }

    fn busy(&self, status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Option<u64> {
        if status.is_success() {
            return None;
        }
        (self.0)(status, headers, body)
    }
}

/// Told the bytes of an answer received so far.
pub type Received<'a> = dyn Fn(u64) + Send + Sync + 'a;

pub struct Http {
    client: Client,
    mutations: Client,
    limiter: Arc<Limiter>,
    hook: Box<dyn ResponseHook>,
    https_only: bool,
    read_timeout: Option<Duration>,
}

/// The one reqwest builder.
pub struct Builder {
    /// `None`: no timers at all.
    read_timeout: Option<Duration>,
    https_only: bool,
}

impl Http {
    pub fn builder() -> Builder {
        Builder {
            read_timeout: Some(READ_TIMEOUT),
            https_only: true,
        }
    }

    /// The account's limiter: the backend spends each request's units from it.
    pub fn limiter(&self) -> &Limiter {
        &self.limiter
    }

    pub fn request(&self, method: Method, url: Url) -> RequestBuilder {
        let client = if method == Method::GET || method == Method::HEAD {
            &self.client
        } else {
            &self.mutations
        };
        client.request(method, url)
    }

    /// Sends and reads the whole answer, telling `received` the bytes so far after each
    /// chunk. A busy answer holds every lane of the account. Dropping the future stops the
    /// transfer.
    pub async fn send(
        &self,
        req: RequestBuilder,
        received: Option<&Received<'_>>,
    ) -> Result<Answer, Transport> {
        self.send_limited(req, received, usize::MAX).await
    }

    /// As [`send`](Self::send), but stops reading a body longer than `max` bytes: the answer
    /// then has `too_large` and an empty body. A server cannot fill the memory with it.
    pub async fn send_limited(
        &self,
        req: RequestBuilder,
        received: Option<&Received<'_>>,
        max: usize,
    ) -> Result<Answer, Transport> {
        let (client, req) = req.build_split();
        let mut req = req.map_err(|e| Transport::Invalid(e.without_url().to_string()))?;
        // The token or the password never goes out in plain text.
        if self.https_only && req.url().scheme() != "https" {
            return Err(Transport::Invalid("only HTTPS is allowed".into()));
        }
        let resp = match self.read_timeout {
            Some(limit) => {
                let moved = in_pieces(&mut req);
                (within(limit, &moved, client.execute(req)).await).ok_or_else(|| {
                    Transport::Cut {
                        status: None,
                        message: SILENT.into(),
                    }
                })?
            }
            None => client.execute(req).await,
        };
        let resp = resp.map_err(|e| {
            let e = e.without_url();
            if e.is_builder() {
                Transport::Invalid(e.to_string())
            } else if e.is_connect() {
                Transport::Offline(e.to_string())
            } else {
                Transport::Cut {
                    status: None,
                    message: e.to_string(),
                }
            }
        })?;
        let status = resp.status();
        let headers = resp.headers().clone();
        // Honor a header-based hold even if the error body stalls or is cut short.
        let arrived = Instant::now();
        let header_busy = if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            self.hook.busy(status, &headers, &[])
        } else {
            None
        };
        if let Some(seconds) = header_busy {
            self.hold(arrived, seconds).await;
        }
        let refresh = self.hook.needs_refresh(status);
        let received = received.filter(|_| status.is_success() && !refresh);
        // These headers establish the retry or conflict path even if the body is cut.
        let header_decides = refresh
            || header_busy.is_some()
            || matches!(
                status,
                StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED
            );
        let mut too_large = false;
        let mut cut = false;
        let (body, busy) = match read(
            resp,
            received.filter(|_| !self.hook.checks_success_body()),
            max,
            self.read_timeout,
        )
        .await
        {
            Ok(None) => {
                too_large = true;
                (Vec::new(), header_busy)
            }
            Ok(Some(body)) => {
                let busy = self.hook.busy(status, &headers, &body);
                if busy.is_none()
                    && self.hook.checks_success_body()
                    && !body.is_empty()
                    && let Some(received) = received
                {
                    received(body.len() as u64);
                }
                (body, busy)
            }
            Err(_) if header_decides => {
                cut = true;
                (Vec::new(), header_busy)
            }
            Err(message) => {
                return Err(Transport::Cut {
                    status: Some(status),
                    message,
                });
            }
        };
        if let Some(seconds) = busy.filter(|_| busy != header_busy) {
            self.hold(arrived, seconds).await;
        }
        Ok(Answer {
            status,
            headers,
            body,
            busy,
            refresh,
            too_large,
            cut,
        })
    }

    async fn hold(&self, arrived: Instant, seconds: u64) {
        let wait = Duration::from_secs(seconds.min(MAX_RETRY_AFTER));
        self.limiter.throttle(arrived + wait).await;
    }
}

impl Builder {
    /// No timers at all: for this crate's tests and a backend's own tests, which run a fake
    /// server under paused tokio time. The paused clock jumps to the next timer while the fake
    /// answers, so a timeout or a pool idle timer would cut every request.
    pub fn without_timeouts(mut self) -> Self {
        self.read_timeout = None;
        self
    }

    /// On by default: a request to a URL that is not HTTPS is refused before it goes out.
    /// Only a test fake, a local server without TLS, turns it off.
    pub fn https_only(mut self, on: bool) -> Self {
        self.https_only = on;
        self
    }

    /// The transport for one account, with its limiter and the backend's hook.
    pub fn build(
        self,
        limiter: Arc<Limiter>,
        hook: impl ResponseHook + 'static,
    ) -> Result<Http, Transport> {
        // reqwest counts the time of the upload as time without an answer (`upload.rs`), so only
        // the client that sends no body has its timer.
        let build = |redirect, read_timeout: Option<Duration>| {
            let client = Client::builder()
                .use_rustls_tls()
                .user_agent(format!("hyperbox/{}", hyperbox_core::version()))
                .redirect(redirect);
            let client = if self.read_timeout.is_some() {
                client.connect_timeout(CONNECT_TIMEOUT)
            } else {
                client.pool_idle_timeout(None)
            };
            let client = match read_timeout {
                Some(limit) => client.read_timeout(limit),
                None => client,
            };
            client
                .build()
                .map_err(|_| Transport::Invalid("cannot start the HTTP client".into()))
        };
        Ok(Http {
            client: build(Policy::custom(same_origin), self.read_timeout)?,
            // A redirect after submission does not establish whether the write succeeded.
            mutations: build(Policy::none(), None)?,
            limiter,
            hook: Box::new(hook),
            https_only: self.https_only,
            read_timeout: self.read_timeout,
        })
    }
}

/// Follows a redirect only to the origin (scheme, host, port) the request went to; any other
/// one comes back as the 3xx answer, and the bearer token never goes there.
fn same_origin(attempt: reqwest::redirect::Attempt) -> reqwest::redirect::Action {
    let origin = attempt.url().origin();
    match attempt.previous().last() {
        Some(previous) if previous.origin() == origin && attempt.previous().len() < 10 => {
            attempt.follow()
        }
        _ => attempt.stop(),
    }
}

/// The body chunk by chunk, telling `received` after each one. `None` once it passes `max`
/// bytes. An error is its text, without the URL.
async fn read(
    mut resp: Response,
    received: Option<&Received<'_>>,
    max: usize,
    limit: Option<Duration>,
) -> Result<Option<Vec<u8>>, String> {
    let length = resp.content_length().unwrap_or(0).min(64 << 20) as usize;
    if length > max {
        return Ok(None);
    }
    let mut body = Vec::with_capacity(length);
    loop {
        let chunk = match limit {
            Some(limit) => (timeout(limit, resp.chunk()).await).map_err(|_| SILENT.to_owned())?,
            None => resp.chunk().await,
        };
        let Some(chunk) = chunk.map_err(|e| e.without_url().to_string())? else {
            return Ok(Some(body));
        };
        if body.len() + chunk.len() > max {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
        if let Some(received) = received {
            received(body.len() as u64);
        }
    }
}

/// `Retry-After` in seconds. The HTTP-date form gives `None`: Google sends seconds.
pub fn retry_after(headers: &HeaderMap) -> Option<u64> {
    headers.get(RETRY_AFTER)?.to_str().ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Budget, Lane};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const BUDGET: Budget = Budget {
        rate: 10.0,
        min_rate: 1.0,
        burst: 10.0,
    };

    fn never_busy(_: StatusCode, _: &HeaderMap, _: &[u8]) -> Option<u64> {
        None
    }

    fn http(hook: impl ResponseHook + 'static) -> (Http, Arc<Limiter>) {
        let limiter = Arc::new(Limiter::new(BUDGET));
        let http = Http::builder()
            .without_timeouts()
            .https_only(false)
            .build(Arc::clone(&limiter), hook)
            .unwrap();
        (http, limiter)
    }

    fn url(server: &MockServer, path: &str) -> Url {
        Url::parse(&format!("{}{path}", server.uri())).unwrap()
    }

    #[tokio::test]
    async fn a_plain_http_url_is_refused_before_any_request() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let http = Http::builder()
            .without_timeouts()
            .build(Arc::new(Limiter::new(BUDGET)), never_busy)
            .unwrap();

        let err = http
            .send(
                http.request(Method::GET, url(&server, "/calendars"))
                    .bearer_auth("secret"),
                None,
            )
            .await
            .unwrap_err();

        assert_eq!(err, Transport::Invalid("only HTTPS is allowed".into()));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_redirect_on_the_same_origin_is_followed() {
        let server = MockServer::start().await;
        Mock::given(path("/old"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/new"))
            .mount(&server)
            .await;
        Mock::given(path("/new"))
            .respond_with(ResponseTemplate::new(200).set_body_string("moved"))
            .expect(1)
            .mount(&server)
            .await;
        let (http, _) = http(never_busy);

        let answer = http
            .send(http.request(Method::GET, url(&server, "/old")), None)
            .await
            .unwrap();

        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(answer.body, b"moved");
    }

    #[tokio::test]
    async fn a_redirect_to_another_host_is_refused() {
        let server = MockServer::start().await;
        // Both servers are local. The redirect also changes the host name.
        let other = MockServer::start().await;
        Mock::given(path("/old"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                format!("{}/new", other.uri().replace("127.0.0.1", "localhost")).as_str(),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&other)
            .await;
        let (http, _) = http(never_busy);

        let answer = http
            .send(
                http.request(Method::GET, url(&server, "/old"))
                    .bearer_auth("secret"),
                None,
            )
            .await
            .unwrap();

        assert_eq!(answer.status, StatusCode::FOUND);
        assert!(other.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_error_text_never_holds_the_request_url() {
        // A port that was free a moment ago: the connection is refused, on this machine only.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let (http, _) = http(never_busy);
        let url = Url::parse(&format!("{base}/messages/id-1234567/raw")).unwrap();

        let err = http
            .send(http.request(Method::GET, url).bearer_auth("secret"), None)
            .await
            .unwrap_err();

        let Transport::Offline(text) = &err else {
            panic!("{err:?}");
        };
        assert!(!text.contains("id-1234567"), "{text}");
        assert!(!text.contains(&base), "{text}");
        assert!(!text.contains("secret"), "{text}");
    }

    /// The hook of a backend whose server says "busy" inside a 2xx body.
    fn busy_in_body(status: StatusCode, _: &HeaderMap, body: &[u8]) -> Option<u64> {
        (status.is_success() && body.starts_with(b"busy ")).then(|| {
            std::str::from_utf8(&body[5..])
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(60)
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_answer_inside_a_2xx_body_holds_every_lane() {
        let server = MockServer::start().await;
        Mock::given(path("/busy"))
            .respond_with(ResponseTemplate::new(200).set_body_string("busy 30"))
            .mount(&server)
            .await;
        let (http, limiter) = http(busy_in_body);
        let start = Instant::now();

        let answer = http
            .send(
                http.request(Method::GET, url(&server, "/busy")),
                Some(&|_| panic!("busy body reported progress")),
            )
            .await
            .unwrap();

        assert_eq!(answer.busy, Some(30));
        assert!(!answer.is_success());
        assert!(!limiter.try_take(1, Lane::Background).await);
        limiter.take(1, Lane::Now).await;
        assert_eq!(start.elapsed(), Duration::from_secs(30));
        limiter.take(1, Lane::Sync).await;
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }

    /// A server on this machine that answers one request with `head` and closes.
    fn answers_once(head: &'static str) -> Url {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/busy", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    return;
                }
                request.extend_from_slice(&chunk[..n]);
            }
            stream.write_all(head.as_bytes()).unwrap();
        });
        url
    }

    #[tokio::test]
    async fn a_busy_answer_cut_after_its_headers_says_so() {
        let url =
            answers_once("HTTP/1.1 503 Busy\r\nRetry-After: 1\r\nContent-Length: 64\r\n\r\ncut");
        let (http, _) = http(|status: StatusCode, headers: &HeaderMap, _: &[u8]| {
            (status == StatusCode::SERVICE_UNAVAILABLE).then(|| retry_after(headers).unwrap_or(9))
        });

        let answer = http
            .send(http.request(Method::GET, url), None)
            .await
            .unwrap();

        assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer.busy, Some(1));
        assert!(answer.cut);
        assert!(answer.body.is_empty());
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_not_read() {
        let server = MockServer::start().await;
        Mock::given(path("/big"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 2048]))
            .mount(&server)
            .await;
        let (http, _) = http(never_busy);
        let get = || http.request(Method::GET, url(&server, "/big"));

        let cut = http.send_limited(get(), None, 1024).await.unwrap();
        let whole = http.send_limited(get(), None, 2048).await.unwrap();

        assert!(cut.too_large);
        assert!(cut.body.is_empty());
        assert!(!cut.is_success());
        assert!(!whole.too_large);
        assert_eq!(whole.body.len(), 2048);
        assert!(whole.is_success());
    }

    #[tokio::test(start_paused = true)]
    async fn a_hold_is_an_hour_at_most() {
        let server = MockServer::start().await;
        Mock::given(path("/busy"))
            .respond_with(ResponseTemplate::new(200).set_body_string("busy 86400"))
            .mount(&server)
            .await;
        let (http, limiter) = http(busy_in_body);
        let start = Instant::now();

        http.send(http.request(Method::GET, url(&server, "/busy")), None)
            .await
            .unwrap();
        limiter.take(1, Lane::Now).await;

        assert_eq!(start.elapsed(), Duration::from_secs(MAX_RETRY_AFTER));
    }

    /// A server that takes at most 64 KB of the request, waits `pause`, and so on. After the whole
    /// request it writes `answer` and keeps the connection.
    fn slow_server(pause: Duration, answer: &'static str) -> Url {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/send", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut chunk = vec![0; 64 << 10];
            let (mut got, mut whole) = (0, usize::MAX);
            while got < whole {
                let Ok(n @ 1..) = stream.read(&mut chunk) else {
                    return;
                };
                if got == 0 {
                    let text = String::from_utf8_lossy(&chunk[..n]).to_lowercase();
                    let head = text.find("\r\n\r\n").unwrap() + 4;
                    let length = text.split("content-length: ").nth(1).unwrap();
                    whole = head + length.lines().next().unwrap().parse::<usize>().unwrap();
                }
                got += n;
                std::thread::sleep(pause);
            }
            stream.write_all(answer.as_bytes()).unwrap();
            let _ = stream.read(&mut chunk);
        });
        url
    }

    /// Posts `size` bytes with this read timeout.
    async fn post(url: Url, size: usize, limit: Duration) -> (Result<Answer, Transport>, Duration) {
        let builder = Builder {
            read_timeout: Some(limit),
            https_only: false,
        };
        let http = (builder.build(Arc::new(Limiter::new(BUDGET)), never_busy)).unwrap();
        let start = Instant::now();
        let req = http.request(Method::POST, url).body(vec![b'x'; size]);
        (http.send(req, None).await, start.elapsed())
    }

    const LARGE: usize = 32 << 20;

    #[tokio::test]
    async fn an_upload_that_moves_can_take_longer_than_the_read_timeout() {
        let done = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nsent";
        let url = slow_server(Duration::from_millis(10), done);
        // The last few MB are in the buffers of the system: they must go out within the limit.
        let limit = Duration::from_secs(3);
        let (answer, took) = post(url, LARGE, limit).await;
        assert_eq!(answer.unwrap().body, b"sent");
        assert!(took > limit, "{took:?}");
    }

    #[tokio::test]
    async fn an_upload_or_an_answer_that_stands_still_ends() {
        let limit = Duration::from_secs(1);
        let hour = Duration::from_secs(3600);
        let half = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nse";
        for (pause, answer, size, status) in [
            (hour, "", LARGE, None),
            (hour, "", 10, None),
            (Duration::ZERO, "", LARGE, None),
            (Duration::ZERO, half, 10, Some(StatusCode::OK)),
        ] {
            let (end, took) = post(slow_server(pause, answer), size, limit).await;
            assert!(
                matches!(&end, Err(Transport::Cut { status: s, .. }) if *s == status),
                "{size} bytes, {answer:?}: {end:?}"
            );
            assert!(took < Duration::from_secs(20), "{took:?}");
        }
    }
}
