//! A permanent delete on an Account of the Gmail API, from the person to Google and back. The
//! sign-in of an older Hyperbox version has only the right to change mail, which Google refuses
//! for a permanent delete.

use std::sync::Mutex;

use hyperbox_conformance::engine::stored;
use hyperbox_sync::Event;
use tokio::sync::broadcast;
use wiremock::Request;
use wiremock::matchers::path_regex;

use super::*;

/// The right that older Hyperbox versions asked for.
const CHANGE_MAIL: &str = "https://www.googleapis.com/auth/gmail.modify";
/// The access token of the new sign-in.
const NEW_TOKEN: &str = "access-signed-in";

/// A Gmail mailbox behind the Gmail API.
#[derive(Default)]
struct Mailbox {
    /// Each message with its label, in the order of arrival. No label: it is deleted for good.
    mail: Vec<(&'static str, Option<&'static str>)>,
    /// The rights of the new sign-in.
    rights: String,
}

impl Mailbox {
    fn answer(&mut self, request: &Request) -> ResponseTemplate {
        let query: HashMap<String, String> = request.url.query_pairs().into_owned().collect();
        let last = request.url.path().rsplit('/').next().unwrap();
        let listed = |mail: &[(&str, Option<&str>)]| -> Vec<_> {
            let label = query.get("labelIds");
            mail.iter()
                .filter(|(_, l)| l.is_some_and(|l| label.is_none_or(|want| want == l)))
                .map(|(id, _)| json!({ "id": id, "threadId": id }))
                .collect()
        };
        ok(match last {
            "profile" => {
                json!({ "emailAddress": ADDRESS, "historyId": self.mail.len().to_string() })
            }
            "labels" => json!({ "labels": [
                { "id": "INBOX", "name": "INBOX", "type": "system" },
                { "id": "TRASH", "name": "TRASH", "type": "system" },
            ] }),
            "messages" => json!({ "messages": listed(&self.mail) }),
            "history" => {
                let seen: usize = query["startHistoryId"].parse().unwrap();
                let added = listed(&self.mail[seen..]);
                let added: Vec<_> = added.iter().map(|m| json!({ "message": m })).collect();
                json!({
                    "history": [{ "messagesAdded": added }],
                    "historyId": self.mail.len().to_string(),
                })
            }
            id => {
                let Some(at) = self.mail.iter().position(|m| m.0 == id && m.1.is_some()) else {
                    return ResponseTemplate::new(404);
                };
                if request.method == "DELETE" {
                    return self.delete(at, request);
                }
                json!({
                    "id": id,
                    "threadId": id,
                    "labelIds": [self.mail[at].1],
                    "internalDate": "1762851600000",
                    "payload": { "headers": [{ "name": "Subject", "value": id }] },
                    // "Subject: hi", an empty line, "hi".
                    "raw": "U3ViamVjdDogaGkNCg0KaGk",
                })
            }
        })
    }

    fn delete(&mut self, at: usize, request: &Request) -> ResponseTemplate {
        let new = request.headers["authorization"] == format!("Bearer {NEW_TOKEN}").as_str();
        if new && self.rights.split(' ').any(|right| right == GMAIL_SCOPE) {
            self.mail[at].1 = None;
            return ResponseTemplate::new(204);
        }
        ResponseTemplate::new(403).set_body_json(json!({
            "error": {
                "code": 403,
                "message": "Request had insufficient authentication scopes.",
                "errors": [{ "domain": "global", "reason": "insufficientPermissions" }],
                "status": "PERMISSION_DENIED",
            }
        }))
    }
}

/// A person with an older Gmail account and one message, `m1`, in its trash.
struct Person {
    test: Test,
    id: AccountId,
    mailbox: Arc<Mutex<Mailbox>>,
    events: broadcast::Receiver<Event>,
}

impl Person {
    fn new(name: &str) -> Self {
        let mailbox = Arc::new(Mutex::new(Mailbox {
            mail: vec![("m1", Some("TRASH"))],
            ..Mailbox::default()
        }));
        let mut id = AccountId(0);
        let test = Test::start(name, LONG, |rt, server, dir, secrets| {
            let account = gmail_api_account(ADDRESS, "Gmail", 1);
            id = save(rt, dir, secrets, account, Some("old"));
            let mailbox = Arc::clone(&mailbox);
            rt.block_on(async {
                refresh(server, "old", grant("access-old", None, CHANGE_MAIL)).await;
                userinfo(server, ADDRESS).await;
                Mock::given(path_regex("^/gmail/"))
                    .respond_with(move |request: &Request| mailbox.lock().unwrap().answer(request))
                    .with_priority(1)
                    .mount(server)
                    .await;
            });
        });
        let events = test.service.engine.events();
        let person = Self {
            test,
            id,
            mailbox,
            events,
        };
        person.sees(&["m1: TRASH"]);
        person
    }

    /// Hyperbox shows this mail, now or in a moment.
    fn sees(&self, expected: &[&str]) {
        let engine = &self.test.service.engine;
        let mut last = Vec::new();
        for _ in 0..500 {
            last = self.test.block_on(stored(engine, self.id));
            if last == expected {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("Hyperbox shows {last:?}, not {expected:?}");
    }

    /// Deletes `m1` for good. Gives the error that Hyperbox shows, or `None` when it is gone.
    fn deletes_forever(&mut self) -> Option<Error> {
        let (service, id) = (&self.test.service, self.id);
        self.test
            .block_on(async {
                let message = service.read(move |store| {
                    let thread = store.threads_for_remote(id, &["m1".into()])?[0];
                    Ok(store.thread(thread)?[0].0.id)
                });
                service
                    .engine
                    .delete_forever(vec![message.await.unwrap()])
                    .await
            })
            .unwrap();
        for _ in 0..500 {
            while let Ok(event) = self.events.try_recv() {
                if let Event::DeleteRefused { error, .. } = event {
                    return Some(error);
                }
            }
            // The server has the message no more: the delete is done.
            self.mailbox.lock().unwrap().mail[0].1?;
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no answer to the delete");
    }

    /// New mail comes to the inbox, and the person checks for it.
    fn receives(&self, id: &'static str) {
        let mut mailbox = self.mailbox.lock().unwrap();
        mailbox.mail.push((id, Some("INBOX")));
        drop(mailbox);
        self.test.service.engine.wake(self.id);
    }

    /// Signs in again. `gives` turns the rights that Hyperbox asks for into the granted ones.
    fn signs_in_again(
        &self,
        gives: impl FnOnce(&str) -> String,
    ) -> std::result::Result<Account, SignInError> {
        let (open, opened) = opener();
        let google = async {
            let consent = opened.await.unwrap();
            let query: HashMap<String, String> = Url::parse(&consent)
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect();
            let rights = gives(&query["scope"]);
            trade(&self.test.server, grant(NEW_TOKEN, Some("new"), &rights)).await;
            self.mailbox.lock().unwrap().rights = rights;
            let (page, opened) = oneshot::channel();
            page.send(consent).unwrap();
            browser(opened, "code=fake").await
        };
        let again = self.test.service.reconnect(self.id, open);
        self.test.block_on(async { tokio::join!(again, google) }).0
    }

    /// The deletes that Hyperbox sent to Gmail.
    fn deletes_sent(&self) -> usize {
        let requests = self.test.block_on(self.test.server.received_requests());
        let requests = requests.unwrap();
        requests.iter().filter(|r| r.method == "DELETE").count()
    }
}

/// An answer of Google's token endpoint with these rights.
fn grant(access_token: &str, refresh_token: Option<&str>, rights: &str) -> ResponseTemplate {
    ok(json!({
        "access_token": access_token,
        "expires_in": 3599,
        "refresh_token": refresh_token,
        "token_type": "Bearer",
        "scope": rights,
    }))
}

fn asks_for_a_new_sign_in(error: Option<Error>) -> bool {
    matches!(error, Some(Error::Rejected(text)) if text.contains("sign in to Gmail again"))
}

#[test]
fn an_older_gmail_account_deletes_forever_after_a_new_sign_in() {
    let mut person = Person::new("forever");

    assert!(asks_for_a_new_sign_in(person.deletes_forever()));
    person.sees(&["m1: TRASH"]);
    person.receives("m2");
    person.sees(&["m1: TRASH", "m2: INBOX"]);

    // The person accepts all that Hyperbox asks for.
    person.signs_in_again(str::to_owned).unwrap();
    assert_eq!(person.deletes_forever(), None);
    person.sees(&["m2: INBOX"]);
    person.receives("m3");
    person.sees(&["m2: INBOX", "m3: INBOX"]);
    assert_eq!(person.deletes_sent(), 2);
}

/// Google gives fewer rights than Hyperbox asks for. The account goes on, and Hyperbox neither
/// stops it for one more sign-in nor sends the delete again on its own.
#[test]
fn a_new_sign_in_without_the_right_to_delete_forever_changes_nothing() {
    for (name, rights, accepted) in [
        ("less", format!("openid email {CHANGE_MAIL}"), true),
        ("none", "openid email".to_owned(), false),
    ] {
        let mut person = Person::new(name);
        assert!(asks_for_a_new_sign_in(person.deletes_forever()), "{name}");

        let again = person.signs_in_again(|_| rights);

        assert_eq!(again.is_ok(), accepted, "{name}: {again:?}");
        person.sees(&["m1: TRASH"]);
        assert!(asks_for_a_new_sign_in(person.deletes_forever()), "{name}");
        for (new, shown) in [
            ("m2", &["m1: TRASH", "m2: INBOX"][..]),
            ("m3", &["m1: TRASH", "m2: INBOX", "m3: INBOX"]),
        ] {
            person.receives(new);
            person.sees(shown);
        }
        assert_eq!(person.deletes_sent(), 2, "{name}");
        // The refresh token of the old sign-in, and the code of the new one.
        assert_eq!(person.test.token_requests(), 2, "{name}");
        let state = person.test.service.engine.account_state(person.id);
        assert_ne!(state, Some(AccountState::SignInNeeded), "{name}");
    }
}
