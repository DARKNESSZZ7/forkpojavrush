//! Hiding and showing a label on the fake Gmail API.

use hyperbox_conformance::gmail::{FakeMailbox, Trouble};
use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::MailSource;

fn fake() -> FakeMailbox {
    let fake = FakeMailbox::start();
    let labels = ["Label_1", "Label_2"].map(String::from);
    fake.mailbox().labels.extend(labels);
    fake
}

async fn hidden(source: &impl MailSource) -> Vec<String> {
    let folders = source.folders().await.unwrap().into_iter();
    folders.filter(|f| f.hidden).map(|f| f.remote_id).collect()
}

#[tokio::test]
async fn one_request_changes_only_the_place_of_the_label_in_the_list() {
    let fake = fake();
    let source = fake.source();
    source.set_hidden("Label_1", true).await.unwrap();
    {
        let mailbox = fake.mailbox();
        assert_eq!(mailbox.requests, ["PATCH labels/Label_1"]);
        assert_eq!(
            serde_json::to_value(&mailbox.label_settings["Label_1"]).unwrap(),
            serde_json::json!({"labelListVisibility": "labelHide"})
        );
    }
    assert_eq!(hidden(&source).await, ["Label_1"]);
    source.set_hidden("Label_1", false).await.unwrap();
    assert!(hidden(&source).await.is_empty());
}

#[tokio::test]
async fn gmails_own_labels_are_never_asked_for() {
    let fake = fake();
    let source = fake.source();
    for id in ["INBOX", "TRASH", "CATEGORY_SOCIAL"] {
        let refused = source.set_hidden(id, true).await;
        assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    }
    assert!(fake.mailbox().requests.is_empty());
}

#[tokio::test]
async fn each_failure_has_its_kind() {
    let fake = fake();
    let source = fake.source();
    let gone = source.set_hidden("Label_404", true).await;
    assert!(matches!(gone, Err(Error::NotFound(_))), "{gone:?}");
    let refusal = Trouble::Status(400, None, "invalidArgument");
    fake.mailbox().count_from_now();
    fake.mailbox().trouble.insert(0, refusal);
    let refused = source.set_hidden("Label_1", true).await;
    assert!(matches!(refused, Err(Error::Rejected(_))), "{refused:?}");
    assert!(hidden(&source).await.is_empty());
}
