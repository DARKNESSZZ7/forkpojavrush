//! The cases of `MailSource::folder_ids` that every mail backend has, and what a fake server does
//! at the pages of such a list ([`ListPages`]). A fixture puts emails into its fake server; the
//! suite reads the lists through the [`MailSource`].

use std::collections::BTreeSet;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use hyperbox_core::contract::Error;
use hyperbox_core::contract::source::{Change, MailSource};

pub use crate::list_suite as suite;

#[macro_export]
macro_rules! list_suite {
    ($builder:expr) => {
        #[tokio::test]
        async fn a_list_names_every_email_of_a_folder() {
            $crate::listing::names_every_email(&($builder)().await).await;
        }
        #[tokio::test]
        async fn a_folder_that_is_not_there_has_no_list() {
            $crate::listing::no_folder(&($builder)().await).await;
        }
        #[tokio::test]
        async fn a_list_of_5000_takes_few_requests() {
            $crate::listing::few_requests(&($builder)().await).await;
        }
        #[tokio::test]
        async fn a_page_that_fails_gives_no_part_of_the_list() {
            $crate::listing::a_page_fails(&($builder)().await).await;
        }
        #[tokio::test]
        async fn mail_that_comes_and_goes_hides_no_other_email() {
            $crate::listing::mail_comes_and_goes(&($builder)().await).await;
        }
    };
}

/// The folders of a [`ListFixture`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Inbox,
    Trash,
    Spam,
    /// A folder of the person, with a `/`, a space and letters that are not English when the server
    /// names folders in its ids.
    Named,
    Absent,
}

/// What a server answers in the place of a page, and every page after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Too many requests: wait [`WAIT`] seconds, when the protocol can say it.
    Throttled,
    Broken,
    SignedOut,
    /// The connection ends in the answer.
    Cut,
}

pub const WAIT: u64 = 7;

impl Refusal {
    /// The HTTP status and the `Retry-After`. `None`: the connection ends.
    pub fn status(self) -> Option<(u16, Option<u64>)> {
        match self {
            Self::Throttled => Some((429, Some(WAIT))),
            Self::Broken => Some((500, None)),
            Self::SignedOut => Some((401, None)),
            Self::Cut => None,
        }
    }
}

type Hook<S> = Box<dyn FnOnce(&mut S) + Send>;

/// What happens at the pages of a list. The first page is 1. `S`: the state of the fake server.
pub struct ListPages<S> {
    asked: usize,
    refused: Option<(usize, Refusal)>,
    after: Option<(usize, Hook<S>)>,
}

impl<S> Default for ListPages<S> {
    fn default() -> Self {
        Self {
            asked: 0,
            refused: None,
            after: None,
        }
    }
}

impl<S> fmt::Debug for ListPages<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ListPages({}, {:?})", self.asked, self.refused)
    }
}

impl<S> ListPages<S> {
    /// Every page from `page` on is refused.
    pub fn refuse(&mut self, page: usize, refusal: Refusal) {
        *self = Self {
            refused: Some((page, refusal)),
            ..Self::default()
        };
    }

    /// `change` happens after the answer with `page`.
    pub fn change_after(&mut self, page: usize, change: impl FnOnce(&mut S) + Send + 'static) {
        *self = Self {
            after: Some((page, Box::new(change))),
            ..Self::default()
        };
    }

    /// The server gets a request for a page.
    pub(crate) fn ask(&mut self) -> Option<Refusal> {
        self.asked += 1;
        let (from, refusal) = self.refused?;
        (self.asked >= from).then_some(refusal)
    }

    /// What happens after the page of the last [`Self::ask`].
    pub(crate) fn change(&mut self) -> Option<Hook<S>> {
        let asked = self.asked;
        self.after.take_if(|(page, _)| *page == asked).map(|a| a.1)
    }
}

pub trait ListFixture {
    /// The most requests that a list of 5,000 emails takes.
    const REQUESTS: usize;
    /// The pages that a list of [`MANY`] emails has at least, after [`Self::small_pages`].
    const PAGES: usize;
    /// The time to wait that a refused request gives the client.
    const WAIT: Option<u64> = Some(WAIT);

    fn source(&self) -> Arc<dyn MailSource>;
    fn folder(&self, place: Place) -> String;
    /// Puts the emails with these numbers into the folder, from the oldest to the newest. Returns
    /// their ids.
    fn add(&self, place: Place, numbers: Range<usize>, unread: bool) -> Vec<String>;
    fn small_pages(&self);
    /// Every request from the page `page` on is refused. `None`: the server works again.
    fn refuse(&self, refusal: Option<(usize, Refusal)>);
    /// After `page`, the emails `leave` go away, and the email with the number `comes` comes into
    /// the Inbox.
    fn change_after(&self, page: usize, leave: &[String], comes: usize);
    /// The requests since the last call.
    fn requests(&self) -> usize;
}

/// Emails for a list with more pages.
const MANY: usize = 1_300;

async fn list(f: &impl ListFixture, place: Place, unread_only: bool) -> BTreeSet<String> {
    let folder = f.folder(place);
    let ids = f.source().folder_ids(&folder, unread_only).await.unwrap();
    let set: BTreeSet<String> = ids.iter().cloned().collect();
    assert_eq!(set.len(), ids.len(), "{place:?}: an id is there twice");
    set
}

fn set(ids: &[&[String]]) -> BTreeSet<String> {
    ids.iter().copied().flatten().cloned().collect()
}

pub async fn names_every_email(f: &impl ListFixture) {
    let mut next = 0;
    for place in [Place::Inbox, Place::Trash, Place::Spam, Place::Named] {
        for unread_only in [false, true] {
            let ids = list(f, place, unread_only).await;
            assert!(ids.is_empty(), "{place:?} is empty: {ids:?}");
        }
        let read = f.add(place, next..next + 3, false);
        assert!(list(f, place, true).await.is_empty(), "{place:?}: all read");
        let unread = f.add(place, next + 3..next + 5, true);
        next += 5;
        let all = set(&[&read, &unread]);
        assert_eq!(all.len(), 5);
        assert_eq!(list(f, place, false).await, all, "{place:?}");
        assert_eq!(list(f, place, true).await, set(&[&unread]), "{place:?}");

        let page = f.source().folder_page(&f.folder(place), None, 50).await;
        let page: BTreeSet<String> = (page.unwrap().changes.into_iter())
            .filter_map(|change| match change {
                Change::New(message) => Some(message.remote_id),
                Change::Summary(message) => Some(message.remote_id),
                _ => None,
            })
            .collect();
        assert_eq!(page, all, "{place:?}: the page of the folder has other ids");
        // A list does not mark an email as read.
        assert_eq!(list(f, place, true).await, set(&[&unread]), "{place:?}");
    }
}

pub async fn no_folder(f: &impl ListFixture) {
    for unread_only in [false, true] {
        let folder = f.folder(Place::Absent);
        let list = f.source().folder_ids(&folder, unread_only).await;
        assert!(matches!(list, Err(Error::NotFound(_))), "{list:?}");
    }
}

pub async fn few_requests<F: ListFixture>(f: &F) {
    let read = f.add(Place::Inbox, 0..2_500, false);
    let unread = f.add(Place::Inbox, 2_500..5_000, true);
    let source = f.source();
    let folder = f.folder(Place::Inbox);
    source.folder_page(&folder, None, 100).await.unwrap();
    for (unread_only, wanted) in [(false, set(&[&read, &unread])), (true, set(&[&unread]))] {
        f.requests();
        let ids = source.folder_ids(&folder, unread_only).await.unwrap();
        let requests = f.requests();
        assert_eq!(ids.len(), wanted.len());
        assert_eq!(ids.into_iter().collect::<BTreeSet<_>>(), wanted);
        assert!(
            (1..=F::REQUESTS).contains(&requests),
            "{requests} requests for {} emails",
            wanted.len()
        );
    }
}

pub async fn a_page_fails<F: ListFixture>(f: &F) {
    let all = set(&[&f.add(Place::Inbox, 0..MANY, true)]);
    f.small_pages();
    for refusal in [
        Refusal::Broken,
        Refusal::Cut,
        Refusal::SignedOut,
        Refusal::Throttled,
    ] {
        for unread_only in [false, true] {
            f.refuse(Some((F::PAGES, refusal)));
            // A source of its own: a source keeps the time to wait of a 429.
            let source = f.source();
            let folder = f.folder(Place::Inbox);
            let ids = source.folder_ids(&folder, unread_only).await;
            let error = ids.map(|ids| ids.len()).unwrap_err();
            let right = match refusal {
                Refusal::Throttled => {
                    matches!(error, Error::Server { retry_after, .. } if retry_after == F::WAIT)
                }
                Refusal::Broken => matches!(error, Error::Server { .. }),
                Refusal::SignedOut => matches!(error, Error::Auth(_)),
                // An answer that ends too early reads as a broken one.
                Refusal::Cut => matches!(error, Error::Offline(_) | Error::Server { .. }),
            };
            assert!(right, "{refusal:?}: {error:?}");
            f.refuse(None);
            assert_eq!(list(f, Place::Inbox, unread_only).await, all, "{refusal:?}");
        }
    }
}

pub async fn mail_comes_and_goes<F: ListFixture>(f: &F) {
    let mut there = f.add(Place::Inbox, 0..MANY, true);
    f.small_pages();
    let mut next = MANY;
    // The ends of the list and of its pages.
    for leaves in [0, 497, 499, MANY - 502, MANY - 500, MANY - 3] {
        for unread_only in [false, true] {
            for page in 1..F::PAGES.max(2) {
                // More than one: the email that comes can hide that one went.
                let at = leaves.min(there.len() - 3);
                let gone: Vec<String> = there.drain(at..at + 3).collect();
                f.change_after(page, &gone, next);
                next += 1;
                let mut ids = list(f, Place::Inbox, unread_only).await;
                ids.retain(|id| !gone.contains(id));
                let missed: Vec<_> = there.iter().filter(|id| !ids.contains(*id)).collect();
                assert!(missed.is_empty(), "{leaves}, page {page}: {missed:?}");
                assert!(ids.len() <= there.len() + 1);
                // The email that came is in every list from now on.
                let now = list(f, Place::Inbox, unread_only).await;
                assert_eq!(now.len(), there.len() + 1);
                let came = now.iter().find(|id| !there.contains(id)).unwrap();
                there.push(came.clone());
            }
        }
    }
}
