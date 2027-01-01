//! "Select all in a folder": the emails that the server listed, without the Threads that the
//! person took out. The engine holds the ids, so the rows say only which of them are checked.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;

use cxx_qt::{CxxQtType, Threading};
use cxx_qt_lib::QString;
use hyperbox_core::contract::Result;
use hyperbox_core::contract::model::{AccountId, FolderId, ThreadId};
use hyperbox_sync::{FolderChange, FolderList};
use serde_json::{Value, json};

use super::selection::Selection;
use super::{Hidden, Row, count, qobject};
use crate::commands::{self, Undo};
use crate::large_changes;
use crate::service::service;

#[derive(Clone, Default)]
pub(super) struct Whole {
    lists: Vec<Arc<FolderList>>,
    /// The Threads that the person took out, each with its emails in the lists.
    without: HashMap<ThreadId, usize>,
    /// The emails that the lists have of Threads that came to this computer after them.
    late: HashMap<ThreadId, usize>,
}

impl Whole {
    fn new(lists: Vec<Arc<FolderList>>) -> Self {
        Self {
            lists,
            ..Self::default()
        }
    }

    fn emails_of(&self, thread: ThreadId) -> usize {
        let stored = self.lists.iter().map(|list| list.emails_of(thread)).sum();
        match stored {
            0 => self.late.get(&thread).copied().unwrap_or(0),
            n => n,
        }
    }

    /// Whether the Thread is selected.
    pub(super) fn takes(&self, thread: ThreadId) -> bool {
        !self.without.contains_key(&thread) && self.emails_of(thread) > 0
    }

    /// What is selected: Threads when all of their mail is on this computer, else emails, for
    /// the server does not count Threads.
    pub(super) fn count(&self) -> (usize, &'static str) {
        let threads: Option<usize> = self.lists.iter().map(|list| list.threads()).sum();
        if let Some(threads) = threads {
            return (threads.saturating_sub(self.without.len()), "threads");
        }
        let emails: usize = self.lists.iter().map(|list| list.emails()).sum();
        let out: usize = self.without.values().sum();
        (emails.saturating_sub(out), "emails")
    }

    /// The Threads on this computer that the selection takes, at most.
    pub(super) fn stored(&self) -> usize {
        let stored: usize = self.lists.iter().map(|list| list.stored()).sum();
        stored + self.late.len()
    }

    /// For the `whole` of `selectionJson`. `all`: the person took no Thread out.
    pub(super) fn facts(&self) -> Value {
        let (count, unit) = self.count();
        let accounts = self.lists.iter().map(|list| list.account().0);
        json!({
            "count": count, "unit": unit, "all": self.without.is_empty(),
            "accounts": accounts.collect::<Vec<_>>(),
        })
    }

    /// The person checked or unchecked rows: the lists follow. `true`: a row of mail that came
    /// after the lists was checked, and it cannot join them.
    fn follow(&mut self, rows: &[ThreadId], selection: &mut Selection) -> bool {
        let mut stranger = false;
        for &id in rows {
            let emails = self.emails_of(id);
            match (emails > 0, selection.contains(id)) {
                (true, true) => drop(self.without.remove(&id)),
                (true, false) => drop(self.without.insert(id, emails)),
                (false, checked) => stranger |= checked,
            }
        }
        self.settle(rows, selection);
        stranger
    }

    /// The rows changed, or the lists came: the checks of the rows follow the lists.
    fn settle(&self, rows: &[ThreadId], selection: &mut Selection) {
        let listed = rows.iter().copied().filter(|id| self.emails_of(*id) > 0);
        selection.retain(&listed.collect());
        let missing = |id: &ThreadId| self.takes(*id) && !selection.contains(*id);
        let missing: Vec<ThreadId> = rows.iter().copied().filter(missing).collect();
        selection.add(&missing);
    }

    /// For each list the Threads of its account on show that it does not know.
    fn unknown(&self, rows: &[Row]) -> Vec<(Arc<FolderList>, Vec<ThreadId>)> {
        let of = |list: &Arc<FolderList>| {
            let rows = rows
                .iter()
                .filter(|r| r.thread.account == list.account() && self.emails_of(r.thread.id) == 0);
            (list.clone(), rows.map(|r| r.thread.id).collect())
        };
        let all = self.lists.iter().map(of);
        all.filter(|(_, threads): &(_, Vec<_>)| !threads.is_empty())
            .collect()
    }

    fn learn(&mut self, found: Vec<(ThreadId, usize)>) -> bool {
        let before = self.late.len();
        self.late.extend(found.into_iter().filter(|(_, n)| *n > 0));
        self.late.len() != before
    }

    fn parts(&self) -> Vec<(Arc<FolderList>, Vec<ThreadId>)> {
        let without: Vec<ThreadId> = self.without.keys().copied().collect();
        let part = |list: &Arc<FolderList>| (list.clone(), without.clone());
        self.lists.iter().map(part).collect()
    }

    /// Only the lists whose place is in `of`.
    fn only(&self, of: &[usize]) -> Self {
        Self {
            lists: of.iter().map(|at| self.lists[*at].clone()).collect(),
            ..self.clone()
        }
    }
}

/// Threads that an action takes out of the list before the store has them out.
#[derive(Default)]
pub(super) struct Leaving {
    pub(super) threads: HashSet<ThreadId>,
    pub(super) wholes: Vec<Arc<Whole>>,
}

impl Leaving {
    pub(super) fn has(&self, thread: ThreadId) -> bool {
        self.threads.contains(&thread) || self.wholes.iter().any(|w| w.takes(thread))
    }

    /// How many there are at most.
    pub(super) fn len(&self) -> u32 {
        let wholes: usize = self.wholes.iter().map(|w| w.stored()).sum();
        u32::try_from(self.threads.len() + wholes).unwrap_or(u32::MAX)
    }
}

fn change_of(kind: &str, to: f64) -> Option<FolderChange> {
    Some(match kind {
        "read" => FolderChange::Read,
        "unread" => FolderChange::Unread,
        "star" => FolderChange::Star,
        "unstar" => FolderChange::Unstar,
        "archive" => FolderChange::Archive,
        "trash" => FolderChange::Trash,
        "delete" => FolderChange::DeleteForever,
        "move" if to >= 0.0 => FolderChange::Move(FolderId(to as i64)),
        _ => return None,
    })
}

/// What QML reads of one Folder's answer: `emails` is -1 when it failed.
pub(crate) fn answer(account: AccountId, folder: FolderId, emails: Result<usize>) -> Value {
    let (emails, kind, reason) = match emails {
        Ok(emails) => (emails as i64, "", String::new()),
        Err(e) => {
            log::info!("a folder was not listed or changed: {e}");
            let (kind, reason) = large_changes::why_not(e);
            (-1, kind, reason)
        }
    };
    json!({
        "account": account, "folder": folder, "emails": emails, "kind": kind, "reason": reason,
    })
}

fn text(value: Value) -> QString {
    QString::from(&value.to_string())
}

impl qobject::ThreadListModel {
    pub(super) fn list_whole(mut self: Pin<&mut Self>, ask: i32, folders: &QString) {
        let folders: Vec<(AccountId, FolderId)> =
            serde_json::from_str(&folders.to_string()).unwrap_or_default();
        self.as_mut().set_listing(Some(ask));
        let qt = self.qt_thread();
        let s = service();
        s.spawn(async move {
            let lists = commands::list_folders(&s.engine, folders.clone()).await;
            let _ = qt.queue(move |mut model| {
                if model.listing != Some(ask) {
                    return;
                }
                model.as_mut().set_listing(None);
                let mut answers = Vec::new();
                let mut found = Vec::new();
                for ((account, folder), list) in folders.into_iter().zip(lists) {
                    answers.push(answer(
                        account,
                        folder,
                        list.as_ref()
                            .map_or_else(|e| Err(e.clone()), |list| Ok(list.emails())),
                    ));
                    found.extend(list.ok().filter(|list| list.emails() > 0).map(Arc::new));
                }
                if !found.is_empty() {
                    model.as_mut().rust_mut().whole = Some(Whole::new(found));
                    model.as_mut().prune_checked();
                }
                model.whole_listed(ask, text(Value::Array(answers)));
            });
        });
    }

    /// `None`: no list is on its way, or its answer does not count any more.
    fn set_listing(mut self: Pin<&mut Self>, ask: Option<i32>) {
        let (before, now) = (self.listing.is_some(), ask.is_some());
        self.as_mut().rust_mut().listing = ask;
        if before != now {
            self.as_mut().rust_mut().listing_whole = now;
            self.listing_whole_changed();
        }
    }

    /// The person changed the checks: a list on its way stops, and the lists that are here
    /// follow the rows.
    pub(super) fn checks_changed(mut self: Pin<&mut Self>) {
        self.as_mut().set_listing(None);
        let rows: Vec<ThreadId> = self.rows.iter().map(|r| r.thread.id).collect();
        let mut stranger = false;
        {
            let mut rust = self.as_mut().rust_mut();
            let rust = &mut *rust;
            if let Some(whole) = &mut rust.whole {
                stranger = whole.follow(&rows, &mut rust.selection);
                if whole.count().0 == 0 {
                    rust.whole = None;
                    rust.selection.clear();
                }
            }
        }
        self.as_mut().selection_changed();
        if stranger {
            self.later_mail_checked();
        }
    }

    /// Nothing of a whole folder is selected any more, and no list of one is on its way.
    pub(super) fn end_whole(mut self: Pin<&mut Self>) {
        self.as_mut().set_listing(None);
        self.as_mut().rust_mut().whole = None;
    }

    /// After the rows changed, with a whole folder selected: new rows take their checks, and the
    /// engine says which of the rows that the lists do not know are in them.
    pub(super) fn settle_whole(mut self: Pin<&mut Self>) {
        let rows: Vec<ThreadId> = self.rows.iter().map(|r| r.thread.id).collect();
        let mut rust = self.as_mut().rust_mut();
        let rust = &mut *rust;
        let Some(whole) = &rust.whole else {
            return;
        };
        whole.settle(&rows, &mut rust.selection);
        let unknown = whole.unknown(&rust.rows);
        if unknown.is_empty() {
            return;
        }
        let list = unknown[0].0.clone();
        let qt = self.qt_thread();
        let s = service();
        s.spawn(async move {
            let mut found = Vec::new();
            for (list, threads) in unknown {
                match s.engine.listed(list, threads).await {
                    Ok(more) => found.extend(more),
                    Err(e) => log::warn!("the rows of a selected folder: {e}"),
                }
            }
            let _ = qt.queue(move |mut model| {
                let mut rust = model.as_mut().rust_mut();
                let same = |w: &&mut Whole| w.lists.iter().any(|l| Arc::ptr_eq(l, &list));
                let Some(whole) = rust.whole.as_mut().filter(same) else {
                    return;
                };
                if whole.learn(found) {
                    model.prune_checked();
                }
            });
        });
    }

    pub(super) fn count_whole(self: Pin<&mut Self>, ask: i32) {
        let parts = self.whole.as_ref().map(Whole::parts).unwrap_or_default();
        let qt = self.qt_thread();
        let s = service();
        s.spawn(async move {
            let counted = commands::count_listed(&s.engine, parts).await;
            let counted: Result<Vec<usize>> = counted.into_iter().collect();
            let (emails, kind, reason) = match counted {
                Ok(emails) => (emails.iter().sum::<usize>() as f64, "", String::new()),
                Err(e) => {
                    let (kind, reason) = large_changes::why_not(e);
                    (-1.0, kind, reason)
                }
            };
            let (kind, reason) = (QString::from(kind), QString::from(&reason));
            let _ = qt.queue(move |model| model.whole_counted(ask, emails, kind, reason));
        });
    }

    pub(super) fn change_whole(
        mut self: Pin<&mut Self>,
        ask: i32,
        kind: &QString,
        to: f64,
        leaves: bool,
    ) {
        let (Some(whole), Some(change)) = (self.whole.clone(), change_of(&kind.to_string(), to))
        else {
            return;
        };
        let whole = Arc::new(whole);
        if leaves {
            (self.as_mut().rust_mut().away).push((whole.clone(), Hidden::Pending));
            self.as_mut().clear_checked();
            let taken = whole.clone();
            self.as_mut()
                .remove_rows_of(whole.stored(), |id| taken.takes(id));
        }
        let generation = self.generation;
        let qt = self.qt_thread();
        let s = service();
        s.spawn_change(async move {
            let done = commands::change_listed(&s.engine, whole.parts(), change).await;
            let steps = done.iter().flatten().filter_map(|changed| changed.undo);
            let undo = (s.undo_log)
                .keep(&s.engine, steps.map(Undo::from).collect(), None)
                .await;
            let undos = match change {
                FolderChange::DeleteForever if done.iter().any(Result::is_ok) => {
                    s.undo_log.forget_gone(&s.engine).await
                }
                _ => Ok(Vec::new()),
            };
            let undos = undos.unwrap_or_else(|e| {
                log::warn!("the undo of mail that is gone: {e}");
                Vec::new()
            });
            let failed = done.iter().enumerate().filter(|(_, done)| done.is_err());
            let failed: Vec<usize> = failed.map(|(at, _)| at).collect();
            let answers = whole.lists.iter().zip(done);
            let answers = answers
                .map(|(l, done)| answer(l.account(), l.folder(), done.map(|done| done.emails)));
            let answers = text(Value::Array(answers.collect()));
            let _ = qt.queue(move |mut model| {
                if leaves {
                    let next = model.started + 1;
                    for (away, until) in &mut model.as_mut().rust_mut().away {
                        if Arc::ptr_eq(away, &whole) {
                            *until = Hidden::Until(next);
                        }
                    }
                    // What did not change is selected again, unless the person went on.
                    let free = model.whole.is_none() && model.selection.is_empty();
                    if !failed.is_empty() && free && model.generation == generation {
                        model.as_mut().rust_mut().whole = Some(whole.only(&failed));
                        // Before `wholeChanged`: "Try again" is for this selection.
                        model.as_mut().prune_checked();
                    }
                    model.as_mut().reload();
                }
                model.whole_changed(ask, answers, undo, text(json!(undos)));
            });
        });
    }

    /// What the list leaves out in the answer of reload `number`.
    pub(super) fn leaving(&self, number: u64) -> Leaving {
        let threads = self.hidden.iter().filter(|(_, h)| h.holds(number));
        let wholes = self.away.iter().filter(|(_, h)| h.holds(number));
        Leaving {
            threads: threads.map(|(id, _)| *id).collect(),
            wholes: wholes.map(|(whole, _)| whole.clone()).collect(),
        }
    }
}

impl super::ThreadListModelRust {
    /// An action took the Thread out of the list.
    pub(super) fn is_out(&self, thread: ThreadId) -> bool {
        self.hidden.contains_key(&thread) || self.away.iter().any(|(w, _)| w.takes(thread))
    }

    /// The number of the bar.
    pub(super) fn checked_now(&self) -> i32 {
        let whole = self.whole.as_ref();
        count(whole.map_or(self.selection.ids().len(), |whole| whole.count().0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[i64]) -> Vec<ThreadId> {
        v.iter().copied().map(ThreadId).collect()
    }

    /// Threads 1 to 3 with one email each and 4 with two, and `others` emails that only the
    /// server has.
    fn whole(others: usize) -> Whole {
        let stored = [(1, 1), (2, 2), (3, 3), (4, 4), (5, 4)];
        let others = (0..others).map(|n| format!("far-{n}")).collect();
        Whole::new(vec![Arc::new(FolderList::of(
            AccountId(1),
            FolderId(7),
            &stored,
            others,
        ))])
    }

    fn checked(s: &Selection) -> Vec<i64> {
        let mut all: Vec<i64> = s.ids().iter().map(|id| id.0).collect();
        all.sort();
        all
    }

    #[test]
    fn the_number_is_of_threads_only_when_all_mail_is_here() {
        assert_eq!(whole(0).count(), (4, "threads"));
        assert_eq!(whole(3).count(), (8, "emails"));
        let mut taken = whole(3);
        let mut s = Selection::default();
        taken.follow(&ids(&[4]), &mut s);
        assert_eq!(taken.count(), (6, "emails"));
    }

    #[test]
    fn rows_that_load_are_checked_and_later_mail_is_not() {
        let whole = whole(0);
        let mut s = Selection::default();
        whole.settle(&ids(&[9, 1]), &mut s);
        assert_eq!(checked(&s), [1]);
        whole.settle(&ids(&[9, 1, 2, 4]), &mut s);
        assert_eq!(checked(&s), [1, 2, 4]);
    }

    #[test]
    fn an_unchecked_thread_stays_out_until_it_is_checked_again() {
        let mut whole = whole(0);
        let mut s = Selection::default();
        let rows = ids(&[1, 2, 3]);
        whole.settle(&rows, &mut s);
        s.toggle(ThreadId(2));
        assert!(!whole.follow(&rows, &mut s));
        assert!(!whole.takes(ThreadId(2)) && whole.takes(ThreadId(4)));
        // The rows go and come back.
        whole.settle(&[], &mut s);
        whole.settle(&rows, &mut s);
        assert_eq!(checked(&s), [1, 3]);
        assert_eq!(whole.parts()[0].1, ids(&[2]));
        s.toggle(ThreadId(2));
        whole.follow(&rows, &mut s);
        assert!(whole.takes(ThreadId(2)));
        assert!(whole.parts()[0].1.is_empty());
    }

    #[test]
    fn later_mail_does_not_join() {
        let mut whole = whole(0);
        let mut s = Selection::default();
        let rows = ids(&[9, 1]);
        whole.settle(&rows, &mut s);
        s.toggle(ThreadId(9));
        assert!(whole.follow(&rows, &mut s));
        assert_eq!(checked(&s), [1]);
        assert!(!whole.takes(ThreadId(9)));
    }

    #[test]
    fn mail_that_loads_later_joins_when_the_list_has_it() {
        let mut whole = whole(3);
        let mut s = Selection::default();
        let rows = ids(&[8, 9]);
        assert!(whole.learn(vec![(ThreadId(8), 2), (ThreadId(9), 0)]));
        whole.settle(&rows, &mut s);
        assert_eq!(checked(&s), [8]);
        s.toggle(ThreadId(8));
        whole.follow(&rows, &mut s);
        assert_eq!(whole.count(), (6, "emails"));
    }

    #[test]
    fn what_leaves_is_what_the_selection_takes() {
        let mut whole = whole(0);
        whole.without.insert(ThreadId(2), 1);
        let leaving = Leaving {
            threads: HashSet::from([ThreadId(9)]),
            wholes: vec![Arc::new(whole)],
        };
        let out = |id| leaving.has(ThreadId(id));
        assert!(out(1) && out(9) && !out(2) && !out(8));
        assert!(leaving.len() >= 4);
    }
}
