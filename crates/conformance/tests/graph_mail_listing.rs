//! `folder_ids` on Microsoft Graph (`list_suite!`).

use std::ops::Range;
use std::sync::Arc;

use hyperbox_conformance::gmail::FakeToken;
use hyperbox_conformance::graph_mail::{CLIENTS, FakeGraphMail, INBOX, JUNK, TOKEN, TRASH};
use hyperbox_conformance::listing::{ListFixture, Place, Refusal};
use hyperbox_core::contract::source::MailSource;
use hyperbox_graph::{GraphMail, MailboxLimit};

struct Fixture(FakeGraphMail);

async fn build() -> Fixture {
    Fixture(FakeGraphMail::start().await)
}

hyperbox_conformance::listing::suite!(build);

fn id(place: Place) -> &'static str {
    match place {
        Place::Inbox => INBOX,
        Place::Trash => TRASH,
        Place::Spam => JUNK,
        Place::Named => CLIENTS,
        Place::Absent => "f-gone",
    }
}

impl ListFixture for Fixture {
    // Pages of 1,000 that share one message with the page before.
    const REQUESTS: usize = 6;
    const PAGES: usize = 3;

    fn source(&self) -> Arc<dyn MailSource> {
        let token = FakeToken::new(TOKEN);
        Arc::new(GraphMail::routed(token, &self.0.uri(), &MailboxLimit::new()).unwrap())
    }

    fn folder(&self, place: Place) -> String {
        id(place).into()
    }

    fn add(&self, place: Place, numbers: Range<usize>, unread: bool) -> Vec<String> {
        let put = |n: usize| {
            let name = format!("m{n}");
            let received = jiff::Timestamp::from_second(1_796_000_000 + n as i64).unwrap();
            (self.0).deliver(id(place), &name, "Parcel", &received.to_string());
            if !unread {
                self.0.mark_read(&name);
            }
            name
        };
        numbers.map(put).collect()
    }

    fn small_pages(&self) {
        self.0.state().max_page = Some(500);
    }

    fn refuse(&self, refusal: Option<(usize, Refusal)>) {
        let mut state = self.0.state();
        match refusal {
            Some((page, refusal)) => state.lists.refuse(page, refusal),
            None => state.lists = Default::default(),
        }
    }

    fn change_after(&self, page: usize, leave: &[String], comes: usize) {
        // The email that comes was somewhere else until now.
        let comes = self.add(Place::Named, comes..comes + 1, true).remove(0);
        let leave = leave.to_owned();
        self.0.state().lists.change_after(page, move |state| {
            leave.iter().for_each(|id| state.delete(id));
            state.move_to(&comes, INBOX);
        });
    }

    fn requests(&self) -> usize {
        self.0.take_seen().len()
    }
}
