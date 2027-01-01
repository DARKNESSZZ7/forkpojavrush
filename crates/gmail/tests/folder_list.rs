//! `folder_ids` on the fake Gmail API: the shared cases, and what only Gmail has.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use hyperbox_conformance::gmail::{FakeMailbox, Mailbox};
use hyperbox_conformance::listing::{ListFixture, Place, Refusal};
use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::MailSource;

struct Fixture(FakeMailbox);

async fn build() -> Fixture {
    let fake = FakeMailbox::start();
    fake.mailbox().labels.insert("Label_9".into());
    Fixture(fake)
}

hyperbox_conformance::listing::suite!(build);

fn label(place: Place) -> &'static str {
    match place {
        Place::Inbox => "INBOX",
        Place::Trash => "TRASH",
        Place::Spam => "SPAM",
        Place::Named => "Label_9",
        Place::Absent => "Label_404",
    }
}

fn put(mailbox: &mut Mailbox, label: &str, n: usize, unread: bool) -> String {
    // The list goes by the id: the newest first, as Gmail's does.
    let id = format!("m{:06}", 900_000 - n);
    let labels = [label, "UNREAD"];
    mailbox.add(&id, if unread { &labels } else { &labels[..1] });
    id
}

impl ListFixture for Fixture {
    // 10 pages of 500, and the number of the last change before and after them.
    const REQUESTS: usize = 12;
    const PAGES: usize = 3;

    fn source(&self) -> Arc<dyn MailSource> {
        Arc::new(self.0.source())
    }

    fn folder(&self, place: Place) -> String {
        label(place).into()
    }

    fn add(&self, place: Place, numbers: Range<usize>, unread: bool) -> Vec<String> {
        let mut mailbox = self.0.mailbox();
        numbers
            .map(|n| put(&mut mailbox, label(place), n, unread))
            .collect()
    }

    fn small_pages(&self) {}

    fn refuse(&self, refusal: Option<(usize, Refusal)>) {
        let mut mailbox = self.0.mailbox();
        match refusal {
            Some((page, refusal)) => mailbox.lists.refuse(page, refusal),
            None => mailbox.lists = Default::default(),
        }
    }

    fn change_after(&self, page: usize, leave: &[String], comes: usize) {
        let leave = leave.to_owned();
        self.0.mailbox().lists.change_after(page, move |mailbox| {
            leave.iter().for_each(|id| mailbox.delete(id));
            put(mailbox, "INBOX", comes, true);
        });
    }

    fn requests(&self) -> usize {
        let mut mailbox = self.0.mailbox();
        let requests = mailbox.requests.len();
        mailbox.count_from_now();
        requests
    }
}

#[tokio::test]
async fn an_email_in_two_labels_is_in_both_lists() {
    let fake = FakeMailbox::start();
    fake.mailbox().labels.insert("Label_9".into());
    fake.mailbox().add("a", &["INBOX", "Label_9", "UNREAD"]);
    fake.mailbox().add("b", &["Label_9"]);
    let source = fake.source();
    let ids = async |folder, unread_only| -> BTreeSet<String> {
        let ids = source.folder_ids(folder, unread_only).await.unwrap();
        ids.into_iter().collect()
    };
    assert_eq!(ids("INBOX", false).await, ["a".into()].into());
    assert_eq!(ids("Label_9", false).await, ["a".into(), "b".into()].into());
    assert_eq!(ids("Label_9", true).await, ["a".into()].into());
}

/// Gmail can refuse a request for another reason than a label that is gone.
#[tokio::test]
async fn a_refusal_with_a_label_that_is_there_is_not_a_missing_folder() {
    let (server, source) = hyperbox_conformance::gmail::fake_gmail().await;
    let answer = |path: &str, status, body: serde_json::Value| {
        wiremock::Mock::given(wiremock::matchers::path(format!(
            "/gmail/v1/users/me/{path}"
        )))
        .respond_with(wiremock::ResponseTemplate::new(status).set_body_json(body))
    };
    let labels = serde_json::json!({"labels": [{"id": "INBOX", "name": "INBOX"}]});
    let refusal = serde_json::json!({"error": {"code": 400, "message": "Bad Request"}});
    let profile = serde_json::json!({"historyId": "1", "messagesTotal": 1});
    answer("profile", 200, profile).mount(&server).await;
    answer("labels", 200, labels).mount(&server).await;
    answer("messages", 400, refusal).mount(&server).await;
    let list = source.folder_ids("INBOX", false).await;
    assert!(matches!(list, Err(Error::Rejected(_))), "{list:?}");
    let list = source.folder_ids("Label_404", false).await;
    assert!(matches!(list, Err(Error::NotFound(_))), "{list:?}");
}
