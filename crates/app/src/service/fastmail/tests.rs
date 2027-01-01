//! The Fastmail flows against fakes on 127.0.0.1: an authorization server that registers each
//! device (wiremock), a JMAP server and a CalDAV server. The test reads the consent URL and
//! calls the loopback listener. Nothing here contacts Fastmail or opens a browser.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use hyperbox_auth::Endpoints;
use hyperbox_backends::{Backends, Fastmail};
use hyperbox_conformance::caldav::FakeCalDav;
use hyperbox_conformance::jmap::{FakeJmap, TOKEN, email};
use hyperbox_core::contract::model::{AccountId, CalendarBackend, Issuer};
use hyperbox_sync::AccountState;
use tokio::sync::mpsc;
use url::Url;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::super::gmail::tests::{Test, ok, revoked, save};
use super::super::sign_in::done_text;
use super::*;

const ADDRESS: &str = "lina@example.com";
const DAV: &str = "caldav.fastmail.com";
/// The scopes that Fastmail registers a client with (its `scopes_supported`), as far as Hyperbox
/// needs them.
const SCOPES: [&str; 5] = [
    "openid",
    "email",
    "offline_access",
    "urn:ietf:params:oauth:scope:mail",
    "urn:ietf:params:oauth:scope:calendars",
];
const LONG: Duration = Duration::from_secs(60);

fn block_on<F: Future>(work: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work)
}

fn form(request: &Request) -> HashMap<String, String> {
    url::form_urlencoded::parse(&request.body)
        .into_owned()
        .collect()
}

/// Fastmail on this computer. Each registration gives the next client: `client-1`, `client-2`.
struct Servers {
    auth: MockServer,
    jmap: FakeJmap,
    dav: Arc<FakeCalDav>,
}

impl Servers {
    /// A Fastmail that signs `address` in; each grant opens JMAP and CalDAV.
    fn new(address: &str) -> Self {
        block_on(async {
            let auth = MockServer::start().await;
            let registered = AtomicUsize::new(0);
            Mock::given(method("POST"))
                .and(path("/register"))
                .respond_with(move |request: &Request| {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    let scope = body["scope"].as_str().unwrap();
                    if let Some(unknown) = scope.split(' ').find(|s| !SCOPES.contains(s)) {
                        return ResponseTemplate::new(400).set_body_json(json!({
                            "error": "invalid_client_metadata",
                            "error_description": format!("invalid scopes: {unknown}"),
                        }));
                    }
                    let number = registered.fetch_add(1, Ordering::SeqCst) + 1;
                    ResponseTemplate::new(201).set_body_json(json!({
                        "client_id": format!("client-{number}"),
                        "client_name": "Hyperbox",
                        "redirect_uris": ["http://127.0.0.1/"],
                        "token_endpoint_auth_method": "none",
                    }))
                })
                .mount(&auth)
                .await;
            Mock::given(method("POST"))
                .and(path("/token"))
                .and(body_string_contains("grant_type=authorization_code"))
                .respond_with(ok(json!({
                    "access_token": TOKEN,
                    "expires_in": 3599,
                    "refresh_token": "fm-new",
                    "token_type": "Bearer",
                    "scope": SCOPES.join(" "),
                })))
                .with_priority(5)
                .mount(&auth)
                .await;
            Mock::given(method("GET"))
                .and(path("/userinfo"))
                .respond_with(ok(json!({ "email": address, "email_verified": true })))
                .mount(&auth)
                .await;
            Mock::given(method("POST"))
                .and(path("/revoke"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&auth)
                .await;
            let jmap = FakeJmap::start().await;
            jmap.on_fastmail();
            let dav = Arc::new(FakeCalDav::fastmail(ADDRESS).await);
            dav.state(DAV).bearer = Some(TOKEN.into());
            Self { auth, jmap, dav }
        })
    }

    /// The token endpoint's answer to a request whose body has `with`, before its usual one.
    fn answers(&self, with: &str, answer: ResponseTemplate, times: u64) {
        block_on(
            Mock::given(method("POST"))
                .and(path("/token"))
                .and(body_string_contains(with))
                .respond_with(answer)
                .up_to_n_times(times)
                .with_priority(1)
                .mount(&self.auth),
        );
    }

    fn fastmail(&self) -> Fastmail {
        let at = |path: &str| Url::parse(&format!("{}{path}", self.auth.uri())).unwrap();
        Fastmail {
            endpoints: Endpoints {
                authorize: Url::parse("https://accounts.example.com/oauth/authorize").unwrap(),
                token: at("/token"),
                userinfo: at("/userinfo"),
                revoke: Some(at("/revoke")),
            },
            registration: at("/register"),
        }
    }

    fn backends(&self, backends: Backends) -> Backends {
        backends
            .with_fastmail(self.fastmail())
            .with_jmap_origin(&self.jmap.uri())
            .with_caldav_net(self.dav.clone())
    }

    fn start(&self, name: &str) -> Test {
        Test::start_on(name, LONG, |b| self.backends(b), |_, _, _, _| {})
    }

    /// The service with a saved Account whose refresh token is `fm-old`, of `client-old`.
    fn start_saved(&self, name: &str, calendar: Option<&NewCalendar>) -> (Test, AccountId) {
        let mut id = AccountId(0);
        let test = Test::start_on(
            name,
            LONG,
            |b| self.backends(b),
            |rt, _, dir, secrets| {
                id = save(rt, dir, secrets, self.saved(calendar), Some("fm-old"));
            },
        );
        (test, id)
    }

    /// A Fastmail Account as an earlier sign-in saved it.
    fn saved(&self, calendar: Option<&NewCalendar>) -> Account {
        fastmail_account(
            ADDRESS.into(),
            "Fastmail".into(),
            1,
            self.client("client-old"),
            calendar,
        )
    }

    /// `discovered` of a mail service whose client is `id`.
    fn client(&self, id: &str) -> Value {
        json!({ "oauth_client": {
            "client_id": id,
            "registration": self.fastmail().registration.as_str(),
        }})
    }

    fn requests(&self, path: &str) -> Vec<HashMap<String, String>> {
        block_on(self.auth.received_requests())
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == path)
            .map(form)
            .collect()
    }

    fn registrations(&self) -> usize {
        self.requests("/register").len()
    }
}

/// The person in the browser: each page the app opens goes back to the loopback with `params`.
/// Fastmail refuses a page that does not name both services. Ends when the sign-in ends; gives
/// the pages.
async fn person(mut pages: mpsc::UnboundedReceiver<String>, params: &str) -> Vec<Url> {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut opened = Vec::new();
    while let Some(page) = pages.recv().await {
        let page = Url::parse(&page).unwrap();
        assert_eq!(page.host_str(), Some("accounts.example.com"));
        let query: HashMap<String, String> = page.query_pairs().into_owned().collect();
        let names = |service: &str| {
            page.query_pairs()
                .any(|(name, value)| name == "resource" && value == service)
        };
        let params = if names("https://api.fastmail.com/jmap/session")
            && names("https://caldav.fastmail.com")
        {
            params
        } else {
            "error=invalid_target"
        };
        let back = format!(
            "{}?state={}&{params}",
            query["redirect_uri"], query["state"]
        );
        client.get(back).send().await.unwrap();
        opened.push(page);
    }
    opened
}

/// A sign-in for a new Account where the person answers `params`: its end, the addresses that
/// `checking` got, and the pages.
fn sign_in(
    test: &Test,
    hint: Option<&str>,
    params: &str,
) -> (
    std::result::Result<FastmailSummary, SignInError>,
    Vec<String>,
    Vec<Url>,
) {
    let checked = Mutex::new(Vec::new());
    let (page, pages) = mpsc::unbounded_channel();
    let work = test.service.sign_in_with_fastmail(
        hint.map(str::to_owned),
        move |url| page.send(url.to_owned()).unwrap(),
        |address| checked.lock().unwrap().push(address.to_owned()),
    );
    let (signed_in, pages) = test.block_on(async { tokio::join!(work, person(pages, params)) });
    (signed_in, checked.into_inner().unwrap(), pages)
}

fn reconnect(test: &Test, id: AccountId) -> std::result::Result<Account, SignInError> {
    let (page, pages) = mpsc::unbounded_channel();
    let open = move |url: &str| page.send(url.to_owned()).unwrap();
    let work = test.service.reconnect(id, open);
    test.block_on(async { tokio::join!(work, person(pages, "code=fake")) })
        .0
}

fn stored(test: &Test, id: AccountId) -> Option<Account> {
    test.block_on(test.service.engine.read(|store| store.accounts()))
        .unwrap()
        .into_iter()
        .find(|a| a.id == id)
}

fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + LONG;
    while !done() {
        assert!(Instant::now() < deadline, "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn syncs(test: &Test, id: AccountId) {
    test.wait_for(id, |s| matches!(s, AccountState::Idle));
}

#[test]
fn fastmail_sign_in_waits_for_add_then_syncs_over_jmap() {
    let servers = Servers::new(ADDRESS);
    servers
        .jmap
        .add_email(email("m1", "mb-inbox", "2026-12-20T10:00:00Z"));
    let test = servers.start("fm-add");
    let s = &test.service;

    let (signed_in, checked, pages) = sign_in(&test, Some(ADDRESS), "code=fake");
    let calendars = servers.dav.state(DAV).collections.len();
    let summary = signed_in.unwrap();
    assert_eq!(summary.address, ADDRESS);
    let found = summary.calendars.expect("the calendars were read");
    assert!(found > 0 && found <= calendars, "{found} of {calendars}");
    assert_eq!(checked, [ADDRESS]);
    assert_eq!(pages.len(), 1);
    assert!(
        pages[0]
            .query_pairs()
            .any(|(key, value)| key == "login_hint" && value == ADDRESS),
        "{}",
        pages[0]
    );
    // Nothing is saved until "Add account".
    assert!(s.accounts().is_empty());

    let account = test.block_on(s.add_fastmail_account()).unwrap();
    let oauth = CredentialRef::OAuth {
        grant: GrantId::Mail,
    };
    assert_eq!(account.profile, ProfileId::Fastmail);
    assert_eq!(
        account.mail.backend,
        MailBackend::Jmap {
            session: "https://api.fastmail.com/jmap/session".into()
        }
    );
    assert_eq!(account.mail.credential, oauth);
    assert_eq!(account.mail.discovered, servers.client("client-1"));
    assert_eq!(
        account.submit,
        ServiceConfig::new(SubmitBackend::Jmap, oauth)
    );
    let calendar = account.calendar.clone().unwrap();
    assert_eq!(calendar.credential, CredentialRef::SameAsMail);
    assert!(matches!(
        calendar.backend,
        CalendarBackend::CalDav { home_set } if home_set.starts_with("https://caldav.fastmail.com/")
    ));
    assert_eq!(stored(&test, account.id), Some(account.clone()));
    assert_eq!(test.refresh_token(account.id).as_deref(), Some("fm-new"));
    assert_eq!(done_text(&account, false), "Fastmail added");

    syncs(&test, account.id);
    assert!(
        servers
            .jmap
            .calls()
            .iter()
            .flatten()
            .any(|call| call[0] == "Email/get"),
        "the mail comes over JMAP"
    );
    // A public client: its id, never a secret.
    let requests = servers.requests("/token");
    assert!(
        requests
            .iter()
            .all(|r| r["client_id"] == "client-1" && !r.contains_key("client_secret")),
        "{requests:?}"
    );
    // A second "Add account" has nothing to add.
    assert!(matches!(
        test.block_on(s.add_fastmail_account()),
        Err(SignInError::Failed(Error::Invalid(_)))
    ));
}

#[test]
fn use_another_account_saves_nothing_and_keeps_the_client() {
    let servers = Servers::new(ADDRESS);
    let test = servers.start("fm-discard");
    let s = &test.service;
    sign_in(&test, None, "code=fake").0.unwrap();
    assert!(s.discard_fastmail_sign_in());
    assert!(!s.discard_fastmail_sign_in(), "nothing waits after it");
    assert!(test.block_on(s.add_fastmail_account()).is_err());
    assert!(s.accounts().is_empty());
    assert_eq!(test.refresh_token(AccountId(1)), None);

    sign_in(&test, None, "code=fake").0.unwrap();
    assert_eq!(servers.registrations(), 1, "one device, one client");
}

/// A calendar that Hyperbox cannot read never stops mail, and can be turned on later with the
/// Account's own sign-in: no password.
#[test]
fn an_account_without_its_calendar_is_added_and_turns_it_on_later() {
    let servers = Servers::new(ADDRESS);
    servers.dav.state(DAV).bearer = Some("another-token".into());
    let test = servers.start("fm-no-calendar");
    let s = &test.service;
    let summary = sign_in(&test, None, "code=fake").0.unwrap();
    assert_eq!(summary.calendars, None);
    let account = test.block_on(s.add_fastmail_account()).unwrap();
    assert_eq!(account.calendar, None);
    syncs(&test, account.id);
    assert!(super::super::caldav::can_connect(&account));

    servers.dav.state(DAV).bearer = Some(TOKEN.into());
    test.block_on(s.connect_caldav_calendar(account.id, None))
        .unwrap();
    let calendar = stored(&test, account.id).unwrap().calendar.unwrap();
    assert_eq!(calendar.credential, CredentialRef::SameAsMail);
}

#[test]
fn an_added_fastmail_address_is_refused_before_the_check() {
    let servers = Servers::new("Lina@Example.com");
    servers.answers("grant_type=refresh_token", revoked(), 100);
    let (test, _) = servers.start_saved("fm-twice", None);
    let (signed_in, checked, _) = sign_in(&test, None, "code=fake");
    assert!(matches!(signed_in, Err(SignInError::AlreadyAdded(_))));
    assert!(checked.is_empty());
    assert_eq!(test.service.accounts().len(), 1);
}

/// Fastmail forgets a client that was not used: the device registers again and the page opens
/// once more, with no question.
#[test]
fn a_client_fastmail_forgot_registers_again() {
    let refused = || ResponseTemplate::new(401).set_body_json(json!({ "error": "invalid_client" }));
    // The device has a client from a sign-in that ended well.
    let with_client = |name: &str, times: u64| {
        let servers = Servers::new(ADDRESS);
        let test = servers.start(name);
        sign_in(&test, None, "code=fake").0.unwrap();
        assert!(test.service.discard_fastmail_sign_in());
        servers.answers("grant_type=authorization_code", refused(), times);
        (servers, test)
    };
    let (servers, test) = with_client("fm-forgot", 1);
    let (signed_in, _, pages) = sign_in(&test, None, "code=fake");
    signed_in.unwrap();
    assert_eq!((servers.registrations(), pages.len()), (2, 2));
    let account = test.block_on(test.service.add_fastmail_account()).unwrap();
    assert_eq!(account.mail.discovered, servers.client("client-2"));

    // A second refusal is not a loop: the person sees it.
    let (servers, test) = with_client("fm-forgot-twice", 100);
    let (signed_in, _, pages) = sign_in(&test, None, "code=fake");
    assert!(matches!(signed_in, Err(SignInError::BadClient(_))));
    assert_eq!((servers.registrations(), pages.len()), (2, 2));
}

/// Fastmail shows an unknown client only in the browser, so a sign-in that did not end makes the
/// next one register.
#[test]
fn a_sign_in_that_did_not_end_makes_the_next_one_register() {
    let servers = Servers::new(ADDRESS);
    let test = servers.start("fm-unfinished");
    let (signed_in, checked, _) = sign_in(&test, None, "error=access_denied");
    let error = signed_in.unwrap_err();
    assert!(matches!(error, SignInError::Denied(_)), "{error:?}");
    let text = error.text_for(Issuer::Fastmail);
    assert!(
        !text.contains("Google") && !text.contains("Microsoft"),
        "{text}"
    );
    assert!(checked.is_empty());
    sign_in(&test, None, "code=fake").0.unwrap();
    assert_eq!(servers.registrations(), 2);
}

/// Fastmail refuses to register this device: the person can take an app password, and the device
/// does not ask twice.
#[test]
fn a_refused_registration_is_a_bad_client() {
    let servers = Servers::new(ADDRESS);
    block_on(
        Mock::given(method("POST"))
            .and(path("/register"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({ "error": "invalid_redirect_uri" })),
            )
            .with_priority(1)
            .mount(&servers.auth),
    );
    let test = servers.start("fm-refused");
    let (signed_in, _, pages) = sign_in(&test, None, "code=fake");
    let error = signed_in.unwrap_err();
    assert_eq!(error.state(), "badClient", "{error:?}");
    assert!(pages.is_empty());
    assert_eq!(servers.registrations(), 1);
}

/// Mail and sending must work before "Add this account?".
#[test]
fn an_account_that_cannot_send_or_read_is_not_offered() {
    let servers = Servers::new(ADDRESS);
    servers.jmap.state().session["capabilities"]
        .as_object_mut()
        .unwrap()
        .remove("urn:ietf:params:jmap:submission");
    for (_, account) in servers.jmap.state().session["accounts"]
        .as_object_mut()
        .unwrap()
    {
        account["accountCapabilities"]
            .as_object_mut()
            .unwrap()
            .remove("urn:ietf:params:jmap:submission");
    }
    let test = servers.start("fm-no-send");
    let (signed_in, _, _) = sign_in(&test, None, "code=fake");
    assert!(
        matches!(signed_in, Err(SignInError::NotGranted(_))),
        "{signed_in:?}"
    );
    assert!(!test.service.discard_fastmail_sign_in());

    let servers = Servers::new(ADDRESS);
    servers.jmap.state().raw_session = Some(b"<html>secret".to_vec());
    let test = servers.start("fm-no-mail");
    let (signed_in, _, _) = sign_in(&test, None, "code=secret-code");
    let error = signed_in.unwrap_err();
    let shown = format!(
        "{} {} {error:?}",
        error.text_for(Issuer::Fastmail),
        error.details()
    );
    for secret in [TOKEN, "fm-new", "secret-code"] {
        assert!(!shown.contains(secret), "{shown}");
    }
    assert!(!test.service.discard_fastmail_sign_in());
}

#[test]
fn sign_in_again_uses_and_saves_a_new_client() {
    let servers = Servers::new(ADDRESS);
    servers.answers("refresh_token=fm-old", revoked(), 100);
    let (test, id) = servers.start_saved("fm-again", None);
    test.wait_for(id, |s| *s == AccountState::SignInNeeded);

    let account = reconnect(&test, id).unwrap();
    assert_eq!(done_text(&account, true), "Fastmail is signed in again");
    assert_eq!(account.mail.discovered, servers.client("client-1"));
    assert_eq!(stored(&test, id), Some(account.clone()));
    assert_eq!(test.service.account(id), Some(account));
    assert_eq!(test.refresh_token(id).as_deref(), Some("fm-new"));
    syncs(&test, id);
}

#[test]
fn sign_in_again_with_another_fastmail_account_changes_nothing() {
    let servers = Servers::new("someone.else@example.com");
    servers.answers("refresh_token=fm-old", revoked(), 100);
    let (test, id) = servers.start_saved("fm-wrong", None);
    let error = reconnect(&test, id).unwrap_err();
    assert_eq!(error.state(), "wrongAccount");
    assert_eq!(test.refresh_token(id).as_deref(), Some("fm-old"));
    assert_eq!(
        stored(&test, id).unwrap().mail.discovered,
        servers.client("client-old")
    );
}

#[test]
fn a_removed_account_ends_its_grant_at_fastmail() {
    let servers = Servers::new(ADDRESS);
    servers.answers("refresh_token=fm-old", revoked(), 100);
    let (test, id) = servers.start_saved("fm-remove", None);
    test.block_on(test.service.remove_account(id)).unwrap();
    until("the revocation", || !servers.requests("/revoke").is_empty());
    let sent = &servers.requests("/revoke")[0];
    assert_eq!(sent["token"], "fm-old");
    assert_eq!(sent["client_id"], "client-old");
    assert_eq!(test.refresh_token(id), None);
}
