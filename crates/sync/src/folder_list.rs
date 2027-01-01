//! The mail that a Folder has at one moment, to change it later as one selection.
//!
//! The server gives the list one time, and it is fixed: mail that comes later is not in it. The
//! change asks the server again and takes only the emails of both lists, so an email that left the
//! Folder since stays where it is. That is one more list for each change.
//!
//! The person can take Threads out of the selection. The store knows their Messages, and the
//! ones that it does not have are found on the server ([`Worker::absent_of`]).

use std::collections::HashSet;
use std::sync::Arc;

use hyperbox_core::contract::model::{
    AccountId, FolderId, FolderRole, MessageId, MessageMeta, ThreadId,
};
use hyperbox_core::contract::query::{Clause, FolderRef, Query, Term};
use hyperbox_core::contract::source::{Change, SyncCursor};
use hyperbox_core::contract::store::Store;
use hyperbox_core::contract::{Error, Result};

use crate::account::Worker;
use crate::local::Mailbox;
use crate::whole_folder::{FolderChange, Rules, THREADS};

/// Hits of one search for the emails of a Thread.
const HITS: usize = 200;

/// The emails of a Folder when the person selected all of it ([`crate::Engine::list_folder`]).
#[derive(Debug)]
pub struct FolderList {
    account: AccountId,
    folder: FolderId,
    ids: Ids,
    /// The ones that the store had, with their Thread: an id of IMAP changes when a move ends.
    messages: Vec<(MessageId, ThreadId)>,
    /// The Threads of `messages`, each with the number of its emails in the list.
    threads: Vec<(ThreadId, usize)>,
}

impl FolderList {
    pub(crate) fn new(
        account: AccountId,
        folder: FolderId,
        stored: Vec<(String, MessageId, ThreadId)>,
        others: Vec<String>,
    ) -> Self {
        let mut ids = others;
        let mut messages = Vec::with_capacity(stored.len());
        for (id, message, thread) in stored {
            ids.push(id);
            messages.push((message, thread));
        }
        let mut of: Vec<ThreadId> = messages.iter().map(|(_, thread)| *thread).collect();
        of.sort_unstable();
        let threads = of.chunk_by(|a, b| a == b).map(|one| (one[0], one.len()));
        messages.sort_unstable();
        Self {
            account,
            folder,
            threads: threads.collect(),
            messages,
            ids: Ids::new(ids),
        }
    }

    pub fn account(&self) -> AccountId {
        self.account
    }

    pub fn folder(&self) -> FolderId {
        self.folder
    }

    pub fn emails(&self) -> usize {
        self.ids.ends.len()
    }

    /// The Threads of the emails, when all of them are on this computer: else nobody knows it.
    pub fn threads(&self) -> Option<usize> {
        (self.messages.len() == self.emails()).then_some(self.threads.len())
    }

    /// How many emails of the Thread were in the list on this computer. 0: the list can have
    /// some that came here later ([`crate::Engine::listed`]).
    pub fn emails_of(&self, thread: ThreadId) -> usize {
        let at = self.threads.binary_search_by_key(&thread, |(id, _)| *id);
        at.map_or(0, |at| self.threads[at].1)
    }

    /// How many Threads of the list were on this computer.
    pub fn stored(&self) -> usize {
        self.threads.len()
    }

    /// A list for tests: `(message, thread)` of the mail on this computer, and the ids of the
    /// other emails.
    #[doc(hidden)]
    pub fn of(
        account: AccountId,
        folder: FolderId,
        stored: &[(i64, i64)],
        others: Vec<String>,
    ) -> Self {
        let stored = stored.iter().map(|(message, thread)| {
            let id = format!("stored-{message}");
            (id, MessageId(*message), ThreadId(*thread))
        });
        Self::new(account, folder, stored.collect(), others)
    }

    /// [`crate::Engine::listed`].
    pub(crate) fn count(
        &self,
        store: &dyn Store,
        threads: &[ThreadId],
    ) -> Result<Vec<(ThreadId, usize)>> {
        let count = |id: &ThreadId| match store.thread(*id) {
            Ok(all) => Ok((*id, all.iter().filter(|(m, _)| self.has(m)).count())),
            Err(Error::NotFound(_)) => Ok((*id, 0)),
            Err(e) => Err(e),
        };
        threads.iter().map(count).collect()
    }

    pub(crate) fn has(&self, m: &MessageMeta) -> bool {
        let message = self.messages.binary_search_by_key(&m.id, |(id, _)| *id);
        m.account == self.account && (message.is_ok() || self.ids.has(&m.remote_id))
    }
}

/// Sorted ids in one text: a String for each of 50,000 would take three times the memory.
#[derive(Debug)]
struct Ids {
    text: String,
    ends: Vec<usize>,
}

impl Ids {
    fn new(mut ids: Vec<String>) -> Self {
        ids.sort_unstable();
        ids.dedup();
        let mut text = String::with_capacity(ids.iter().map(String::len).sum());
        let ends = ids.iter().map(|id| {
            text.push_str(id);
            text.len()
        });
        let ends = ends.collect();
        Self { text, ends }
    }

    fn has(&self, id: &str) -> bool {
        let start = |at: usize| at.checked_sub(1).map_or(0, |before| self.ends[before]);
        let (mut low, mut high) = (0, self.ends.len());
        while low < high {
            let at = low + (high - low) / 2;
            match self.text[start(at)..self.ends[at]].cmp(id) {
                std::cmp::Ordering::Equal => return true,
                std::cmp::Ordering::Less => low = at + 1,
                std::cmp::Ordering::Greater => high = at,
            }
        }
        false
    }
}

/// Which emails of a Folder a change takes.
pub(crate) enum Scope {
    All,
    Unread,
    /// The ones of this list that are in the Folder still, without these Threads.
    Listed(Arc<FolderList>, Vec<ThreadId>),
}

/// [`Scope`] for the Messages of the store.
pub(crate) struct Chosen {
    list: Option<Arc<FolderList>>,
    without: HashSet<ThreadId>,
}

impl Chosen {
    pub(crate) fn has(&self, thread: ThreadId, m: &MessageMeta) -> bool {
        (self.list.as_ref()).is_none_or(|list| list.has(m) && !self.without.contains(&thread))
    }
}

impl Worker {
    /// [`crate::Engine::list_folder`].
    pub(crate) async fn list_folder(&self, folder: FolderId) -> Result<FolderList> {
        let account = self.account;
        let _reads = self.foreground_gate().await?;
        let _changes = self.changes_too().await;
        // Any change that asks the server for nothing but the list.
        let rules = self
            .db
            .read(move |s| Rules::new(Mailbox::of(s, account)?, folder, false, FolderChange::Read))
            .await?;
        self.reachable("Sign in to refresh this folder.")?;
        let rules = Arc::new(rules);
        let (stored, others, facts) = self.seen(&rules, false).await?;
        let rule = Arc::clone(&rules);
        let here = move |thread, m: &MessageMeta| {
            (rule.takes(m)).then(|| (m.remote_id.clone(), m.id, thread))
        };
        let stored = self.each_stored(stored, here).await?;
        let rule = Arc::clone(&rules);
        let there = move |m: &MessageMeta, _| rule.takes(m).then(|| m.remote_id.clone());
        let others = self.each_absent(others, facts, rules, there).await?;
        Ok(FolderList::new(account, folder, stored, others))
    }

    /// The part of a change that the person chose: how to know it in the store, and the ones of
    /// `others`, which the store does not have.
    pub(crate) async fn chosen(
        &self,
        rules: &Rules,
        scope: Scope,
        mut others: Vec<String>,
    ) -> Result<(Chosen, Vec<String>)> {
        let Scope::Listed(list, without) = scope else {
            let all = Chosen {
                list: None,
                without: HashSet::new(),
            };
            return Ok((all, others));
        };
        others.retain(|id| list.ids.has(id));
        let without = self.left_out(&list, without).await?;
        if !without.is_empty() && !others.is_empty() {
            let kin = self.absent_of(rules, &without, &others).await?;
            others.retain(|id| !kin.contains(id));
        }
        let list = Some(list);
        Ok((Chosen { list, without }, others))
    }

    /// The Threads that have the emails of these ones now: new mail can make one Thread of two.
    async fn left_out(
        &self,
        list: &Arc<FolderList>,
        without: Vec<ThreadId>,
    ) -> Result<HashSet<ThreadId>> {
        if without.is_empty() {
            return Ok(HashSet::new());
        }
        let list = Arc::clone(list);
        let read = move |s: &dyn Store| {
            let mut now: HashSet<ThreadId> = without.into_iter().collect();
            let of = (list.messages.iter()).filter(|(_, thread)| now.contains(thread));
            for (message, _) in of.copied().collect::<Vec<_>>() {
                match s.message(message) {
                    Ok((thread, ..)) => {
                        now.insert(thread);
                    }
                    Err(Error::NotFound(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(now)
        };
        self.db.read(read).await
    }

    /// The emails of `others` that belong to these Threads, as the store would put them there. A
    /// search finds them on Gmail. Nobody else can search for a Thread, so that is a look at the
    /// headers of the whole Folder.
    async fn absent_of(
        &self,
        rules: &Rules,
        threads: &HashSet<ThreadId>,
        others: &[String],
    ) -> Result<HashSet<String>> {
        let account = self.account;
        let wanted: Vec<ThreadId> = threads.iter().copied().collect();
        let mut messages: Vec<Vec<MessageMeta>> = Vec::new();
        for part in wanted.chunks(THREADS) {
            let part = part.to_vec();
            let read = move |s: &dyn Store| {
                let mut found = Vec::new();
                for thread in part {
                    match s.thread(thread) {
                        Ok(all) => {
                            let mine = all.into_iter().map(|(m, _)| m);
                            found.push(mine.filter(|m| m.account == account).collect());
                        }
                        Err(Error::NotFound(_)) => {}
                        Err(e) => return Err(e),
                    }
                }
                Ok(found)
            };
            messages.extend(self.db.read(read).await?);
        }
        let mut kin = Kin::default();
        messages.iter().flatten().for_each(|m| kin.add(m));
        if rules.mailbox.account.semantics.no_folder
            && let Some(found) = self.search_threads(rules, &messages, &kin).await?
        {
            return Ok(found);
        }
        let others: HashSet<&str> = others.iter().map(String::as_str).collect();
        let mut headers = Vec::new();
        let header = |change| {
            let (id, provider_thread, text) = match change {
                Change::New(m) => (m.remote_id, m.provider_thread, m.raw),
                Change::Summary(m) => (m.remote_id, m.provider_thread, m.headers),
                _ => return,
            };
            if !others.contains(id.as_str()) {
                return;
            }
            match hyperbox_mime::parse(&text, account, &id, None) {
                Ok((mut m, _)) => {
                    m.provider_thread = provider_thread;
                    headers.push(m);
                }
                Err(e) => log::warn!("account {}: skipped a message: {e}", account.0),
            }
        };
        self.each_page(&[&rules.from], header).await?;
        Ok(kin.grow(headers))
    }

    /// `None`: the search cannot give all of them.
    async fn search_threads(
        &self,
        rules: &Rules,
        threads: &[Vec<MessageMeta>],
        kin: &Kin,
    ) -> Result<Option<HashSet<String>>> {
        let account = self.account;
        let mut cursor: Option<SyncCursor> = self.db.read(move |s| s.cursor(account)).await?;
        let mut found = HashSet::new();
        for messages in threads {
            let all_known = messages.iter().all(|m| m.provider_thread.is_some());
            let subject = messages.first().map_or("", |m| base_subject(&m.subject));
            if !all_known || !subject.chars().any(char::is_alphanumeric) {
                return Ok(None);
            }
            let mut clauses = vec![clause(Term::Subject(subject.into()))];
            if let Some(role @ (FolderRole::Trash | FolderRole::Spam)) = rules.from.role {
                clauses.push(clause(Term::In(FolderRef::Role(role))));
            }
            let asked = Query { clauses };
            let page = (self.source.search(&asked, HITS, cursor.as_ref(), self)).await;
            let page = match page {
                Ok(page) => page,
                // The words of this subject are no search.
                Err(Error::Invalid(_) | Error::Rejected(_)) => return Ok(None),
                Err(e) => return Err(e),
            };
            let listed = messages.iter().filter(|m| rules.takes(m));
            let mut ids = listed.map(|m| &m.remote_id);
            // Gmail reads some subjects in another way: then it does not find the known ones.
            if page.more || !ids.all(|id| page.remote_ids.contains(id)) {
                return Ok(None);
            }
            cursor = page.identity_state.or(cursor);
            let same = |id: &String| kin.provider_threads.contains(id);
            let hits = page.messages.into_iter();
            let hits = hits.filter(|m| m.provider_thread.as_ref().is_some_and(same));
            found.extend(hits.map(|m| m.remote_id));
        }
        Ok(Some(found))
    }
}

/// What puts a Message into some Threads: the rule of the store (`threading.rs`).
#[derive(Default)]
struct Kin {
    provider_threads: HashSet<String>,
    /// The Message-IDs that they have or name.
    names: HashSet<String>,
}

impl Kin {
    fn add(&mut self, m: &MessageMeta) {
        self.provider_threads.extend(m.provider_thread.clone());
        self.names.extend(names(m).cloned());
    }

    fn has(&self, m: &MessageMeta) -> bool {
        match &m.provider_thread {
            Some(id) => self.provider_threads.contains(id),
            None => names(m).any(|id| self.names.contains(id)),
        }
    }

    /// Those of `messages` that belong to them, also through another one of `messages`.
    fn grow(mut self, mut messages: Vec<MessageMeta>) -> HashSet<String> {
        let mut found = HashSet::new();
        loop {
            let (new, rest): (Vec<_>, Vec<_>) = messages.into_iter().partition(|m| self.has(m));
            if new.is_empty() {
                return found;
            }
            new.iter().for_each(|m| self.add(m));
            found.extend(new.into_iter().map(|m| m.remote_id));
            messages = rest;
        }
    }
}

fn names(m: &MessageMeta) -> impl Iterator<Item = &String> {
    let all = m.message_id.iter().chain(&m.in_reply_to);
    all.chain(&m.references).filter(|id| !id.trim().is_empty())
}

fn clause(term: Term) -> Clause {
    Clause {
        negated: false,
        term,
    }
}

/// The subject without what a reply or a forward puts before it, in any language: every email of
/// a Thread has the rest on Gmail. Another short word before a colon goes too, and that only
/// finds more.
fn base_subject(subject: &str) -> &str {
    let mut rest = subject.trim();
    while let Some((start, after)) = rest.split_once(':') {
        if start.trim().chars().count() > 6 || after.trim().is_empty() {
            break;
        }
        rest = after.trim();
    }
    rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subject_loses_what_an_answer_puts_before_it() {
        for (subject, base) in [
            ("Gate change", "Gate change"),
            ("Re: Fwd: Gate change", "Gate change"),
            (" AW: Re[2]: Gate: B7", "B7"),
            ("Invoice 2026: paid", "Invoice 2026: paid"),
            ("Re:", "Re:"),
            ("", ""),
        ] {
            assert_eq!(base_subject(subject), base, "{subject}");
        }
    }

    #[test]
    fn the_ids_in_one_text_are_the_same_ids() {
        let ids = ["b", "a", "ab", "a", ""].map(String::from);
        let all = Ids::new(ids.to_vec());
        assert!(ids.iter().all(|id| all.has(id)) && all.ends.len() == 4);
        assert!(!["c", "aa", "abb", "ba"].iter().any(|id| all.has(id)));
        assert!(!Ids::new(Vec::new()).has("a"));
    }
}
