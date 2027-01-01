//! The sync side of an Account's loop: `folders`, then `sync` page by page into the store.

use std::collections::{HashMap, HashSet};

use hyperbox_core::contract::model::{
    AccountId, Flags, FolderId, FolderRole, MailBackend, MessageBody, MessageId, MessageMeta,
    Timestamp,
};
use hyperbox_core::contract::source::{Action, Change, SyncCursor};
use hyperbox_core::contract::store::{Edit, Store};
use hyperbox_core::contract::{Error, Result};

use crate::account::{Batch, Worker};
use crate::{Event, OutboxId, SyncedCopy};

use crate::codes;
use crate::db::State;
use crate::delta;
use crate::departed;
use crate::finished::{self, Asked};
use crate::jobs::Marker;
use crate::leftovers;
use crate::local::Mailbox;
use crate::outcomes::Landed;
use crate::queue::Older;

/// Changes asked for per `MailSource::sync` call.
const PAGE: usize = 50;
/// Messages asked for per `MailSource::older` call: 50 more for a list at its end (as Geary).
const OLDER_PAGE: usize = 50;
const DAY: i64 = 24 * 60 * 60;
/// Messages deleted per store call at the end of a full sync.
pub(crate) const SWEEP_CHUNK: usize = 500;

impl hyperbox_core::contract::source::StoredMessages for Worker {
    fn existing<'a>(
        &'a self,
        ids: &'a [String],
    ) -> hyperbox_core::contract::BoxFuture<'a, Result<HashSet<String>>> {
        Box::pin(async move {
            if ids.is_empty() {
                return Ok(HashSet::new());
            }
            let ids = ids.to_vec();
            let account = self.account;
            self.db
                .call(move |s| {
                    Ok(s.store
                        .existing_remote_ids(account, &ids)?
                        .into_iter()
                        .collect())
                })
                .await
        })
    }
}

impl Worker {
    /// Syncs until the server has no more changes.
    ///
    /// A full sync starts from `None` (a first sync, or after `CursorExpired`) and goes on only
    /// from its own cursor in the queue file, also after a restart, never from the Account's
    /// older cursor. It counts its progress and, when it reaches its end, removes the stored
    /// Messages it did not see.
    ///
    /// Between two pages, one slice of the due jobs goes first
    /// (`Worker::slice`); the rest waits for the next pages and the round after them. Its errors
    /// do not stop the sync: the first one is returned after it.
    ///
    /// At the end of the run, first the holds made before the run are decided (`decide`), then
    /// a full sync sweeps: the sweep never runs between a hold and its decision.
    ///
    /// The Messages to ask for (`recheck`) go first when no answer means a full sync, else last:
    /// the pages answer for most of them.
    pub(crate) async fn sync(&self, batch: &mut Batch) -> Result<()> {
        let account = self.account;
        let setup = self.signals.reads.lock().await;
        self.sure_of_paths().await?;
        let reconcile = self
            .db
            .call(move |s| s.queue.needs_reconciliation(account))
            .await?;
        if reconcile {
            // No page has named a closed Folder yet.
            self.recheck(&[]).await?;
        }
        let (stored, resumed, markers, known, began) = self
            .db
            .call(move |s| {
                // A change that the server refused meanwhile is for the next sync, which asks first.
                if reconcile {
                    s.queue.start_reconciliation(account)?;
                }
                // The holds made before this run: it saw the server after their moves.
                let markers = s.queue.markers(account)?;
                // Only to tell new Messages from known ones, and only when a hold waits.
                let known: HashSet<String> = if markers.is_empty() {
                    HashSet::new()
                } else {
                    s.store.remote_ids(account)?.into_iter().collect()
                };
                Ok((
                    s.store.cursor(account)?,
                    s.queue.full_sync(account)?,
                    markers,
                    known,
                    s.queue.last_finished()?,
                ))
            })
            .await?;
        let collect = !markers.is_empty();
        let mut found: Vec<Found> = Vec::new();
        let mut full = match (resumed, stored) {
            (Some(_), _) => true,
            (None, Some(_)) => false,
            (None, None) => {
                self.db
                    .call(move |s| s.queue.begin_full_sync(account))
                    .await?;
                true
            }
        };
        self.set_phase(Some(crate::SyncPhase::Folders));
        self.renames.start_round(tokio::time::Instant::now());
        let mut folders = self.refresh_folders().await?;
        drop(setup);
        self.set_phase(Some(if full {
            crate::SyncPhase::Headers
        } else {
            crate::SyncPhase::Changes
        }));
        // For the progress only: a failure leaves it out.
        let total = if full {
            self.source.sync_total().await.unwrap_or_else(|e| {
                log::info!("account {}: no sync total: {e}", account.0);
                None
            })
        } else {
            None
        };
        let mut restarted = false;
        let mut deferred = None;
        loop {
            let guard = self.signals.reads.lock().await;
            self.sure_of_paths().await?;
            if self.paths.is_some() {
                // A rename between two pages.
                folders = self.stored_folders().await?;
            }
            // A foreground IMAP page may have learned new UID aliases between background pages.
            // The end of a change can have started a full sync (again).
            let (cursor, mut asked, in_full) = self
                .db
                .call(move |s| {
                    let full = s.queue.full_sync(account)?.is_some();
                    Ok((current_cursor(s, account)?, s.queue.asked()?, full))
                })
                .await?;
            full = in_full;
            // An explicit open can interrupt a slow read. The checkpoint has not advanced.
            let page = tokio::select! {
                biased;
                () = self.signals.foreground_waiting.notified() => {
                    drop(guard);
                    self.slice_between_pages(batch, &mut deferred).await?;
                    continue;
                }
                page = self.source.sync(cursor.as_ref(), PAGE) => page,
            };
            let page = match page {
                // At most once per call, so a server that keeps refusing cannot loop.
                Err(Error::CursorExpired(reason)) if cursor.is_some() && !restarted => {
                    log::info!("account {}: full sync: {reason}", account.0);
                    self.db
                        .call(move |s| s.queue.begin_full_sync(account))
                        .await?;
                    restarted = true;
                    self.set_phase(Some(crate::SyncPhase::Headers));
                    continue;
                }
                page => {
                    (self.sync_works).store(page.is_ok(), std::sync::atomic::Ordering::SeqCst);
                    page?
                }
            };
            // A partial page must advance its checkpoint. Retain the last durable page
            // and retry with backoff instead of spinning or sweeping an incomplete scan.
            if page.more && cursor.as_ref() == Some(&page.cursor) {
                return Err(Error::Server {
                    message: "The server repeated a sync page. Retrying shortly.".into(),
                    retry_after: None,
                });
            }
            if names_unknown_folders(&page.changes, &folders) {
                folders = self.refresh_folders().await?;
            }
            let unopened = folder_ids(&page.unopened, &folders);
            let map = folders.clone();
            let read = if full { Read::History } else { Read::Changes };
            let now = self.clock.mail_now_ms();
            let mut steps = tokio::task::spawn_blocking(move || {
                parse_page(account, page.changes, &map, read, now)
            })
            .await
            .map_err(|e| Error::Storage(format!("a parse task stopped: {e}")))?;
            steps.unopened = unopened.clone();
            let next = page.cursor.clone();
            asked.more = page.more;
            let (mut saved, current) = self
                .db
                .call(move |s| {
                    // A full sync that started while the server answered begins at its first page.
                    // With the cursor of this page, its sweep would remove all mail before it.
                    let current = current_cursor(s, account)? == cursor
                        && s.queue.full_sync(account)?.is_some() == full;
                    let next = current.then_some(&next);
                    let saved = save(s, account, steps, asked, next, full, collect)?;
                    Ok((saved, current))
                })
                .await?;
            found.extend(
                std::mem::take(&mut saved.found)
                    .into_iter()
                    .filter(|f| !known.contains(&f.remote_id)),
            );
            if saved.changed {
                self.emit(Event::ThreadsChanged { account });
            }
            if saved.calendar {
                self.signals.calendar_kick.notify_one();
            }
            report_arrivals(&self.events, account, saved.arrivals);
            self.report_copies(saved.copies);
            if let Some(messages) = saved.progress {
                self.emit(Event::SyncProgress {
                    account,
                    messages,
                    total,
                });
            }
            if !page.more && current {
                self.note_unopened(&unopened);
                self.decide(markers, found, &unopened).await?;
                if full {
                    self.sweep(&unopened).await?;
                }
                // The store has what the pages said, so an error only waits for the next sync.
                if let Err(e) = self.recheck(&unopened).await {
                    log::warn!("account {}: the state of changed messages: {e}", account.0);
                }
                if let Err(e) = self.leftovers(&unopened).await {
                    log::warn!("account {}: old mail in Trash and Spam: {e}", account.0);
                }
                if let Err(e) = self.remove_departed(&unopened).await {
                    log::warn!("account {}: mail of folders that are gone: {e}", account.0);
                }
                self.forget_finished(began, &unopened).await?;
                return deferred.map_or(Ok(()), Err);
            }
            if !batch.failed {
                self.report_answer();
            }
            drop(guard);
            self.slice_between_pages(batch, &mut deferred).await?;
        }
    }

    /// Removes the finished changes that this sync, which began after the change `until`, saw. In
    /// steps, so app reads do not wait for one long store call.
    async fn forget_finished(&self, until: i64, unopened: &[FolderId]) -> Result<()> {
        let account = self.account;
        let mut from = Some(0);
        while let Some(id) = from {
            let unopened = unopened.to_vec();
            from = self
                .db
                .call(move |s| s.queue.forget_finished(account, id, until, &unopened))
                .await?;
        }
        Ok(())
    }

    /// Asks the server for the Messages whose state a finished job left open
    /// (`Queue::settle_action`) or covered (`crate::finished`), and saves it. The server cannot
    /// tell about the `unopened` Folders, so a Message stays in them.
    async fn recheck(&self, unopened: &[FolderId]) -> Result<()> {
        let account = self.account;
        let (rechecks, asked) = self
            .db
            .call(move |s| Ok((s.queue.rechecks(account)?, s.queue.asked()?)))
            .await?;
        for ids in rechecks.chunks(PAGE) {
            let changes = self.source.recheck_actions(ids).await?;
            if changes.is_empty() {
                continue;
            }
            let map = self.folders_for(&changes).await?;
            let now = self.clock.mail_now_ms();
            let mut steps = parse_page(account, changes, &map, Read::History, now);
            steps.unopened = unopened.to_vec();
            let saved = self
                .db
                .call(move |s| save(s, account, steps, asked, None, false, false))
                .await?;
            if saved.changed {
                self.emit(Event::ThreadsChanged { account });
            }
            self.report_copies(saved.copies);
        }
        Ok(())
    }

    /// Removes the mail that an older Hyperbox left in Trash and Spam (`crate::leftovers`). The
    /// Account is done when the server answered for all of it.
    async fn leftovers(&self, unopened: &[FolderId]) -> Result<()> {
        let account = self.account;
        let unopened = unopened.to_vec();
        let folders = self
            .db
            .call(move |s| leftovers::unchecked(s, account, &unopened))
            .await?;
        let Some(folders) = folders else {
            return Ok(());
        };
        let mut failed = None;
        for folder in folders {
            let ids = self
                .db
                .call(move |s| s.store.folder_head(account, &folder, u32::MAX))
                .await?;
            // In chunks, so app reads do not wait for one long store call.
            for ids in ids.chunks(SWEEP_CHUNK) {
                let ids = ids.to_vec();
                let (ids, asked) = self
                    .db
                    .call(move |s| {
                        let ids = leftovers::asked(s, account, ids)?;
                        Ok((ids, s.queue.asked()?))
                    })
                    .await?;
                if ids.is_empty() {
                    continue;
                }
                let changes = match self.source.recheck_members(&ids).await {
                    Ok(changes) => changes,
                    // The other Folder can still answer.
                    Err(e) => {
                        failed.get_or_insert(e);
                        break;
                    }
                };
                let now = self.clock.mail_now_ms();
                let saved = self
                    .db
                    .call(move |s| {
                        let gone = leftovers::gone(s, account, changes)?;
                        let page = parse_page(account, gone, &HashMap::new(), Read::History, now);
                        save(s, account, page, asked, None, false, false)
                    })
                    .await?;
                if saved.changed {
                    self.emit(Event::ThreadsChanged { account });
                }
            }
        }
        match failed {
            Some(e) => Err(e),
            None => {
                self.db
                    .call(move |s| s.queue.set_leftovers_checked(account))
                    .await
            }
        }
    }

    /// The end of a full sync: removes the stored Messages it did not see (a changed IMAP
    /// UIDVALIDITY renames every Message), except Messages with jobs not done yet and mail in
    /// the `unopened` Folders. In chunks, so app reads do not wait for one long store call.
    ///
    /// A full sync of a window of days (contract v8) did not list older mail, so only Messages
    /// dated a day inside the window can go: a Date header can be up to a day after the
    /// server's time (`hyperbox-mime`), and older mail from `older` pages stays.
    async fn sweep(&self, unopened: &[FolderId]) -> Result<()> {
        let account = self.account;
        let since = self
            .source
            .sync_window()
            .map(|days| self.clock.now_ms() / 1000 - i64::from(days) * DAY + DAY);
        let (unseen, listed) = self
            .db
            .call(move |s| {
                let seen = s.queue.seen(account)?;
                let mut ids = match since {
                    Some(since) => s.store.remote_ids_since(account, since)?,
                    None => s.store.remote_ids(account)?,
                };
                ids.retain(|id| !seen.contains(id));
                Ok((ids, s.queue.last_finished()?))
            })
            .await?;
        let mut removed = false;
        // A change can be at the server now, and the server says that the Message is gone. Nothing
        // but this scan knows it: no later sync names a Message that went before the scan.
        let changes_run = self.two_lanes();
        for chunk in unseen.chunks(SWEEP_CHUNK) {
            let (chunk, unopened) = (chunk.to_vec(), unopened.to_vec());
            removed |= self
                .db
                .call(move |s| {
                    if changes_run {
                        s.queue.ask_for_pending(account, &chunk)?;
                    }
                    sweep_chunk(s, account, &chunk, &unopened, listed)
                })
                .await?;
        }
        self.db
            .call(move |s| s.queue.end_full_sync(account))
            .await?;
        if removed {
            self.emit(Event::ThreadsChanged { account });
        }
        Ok(())
    }

    /// Decides the holds made before this run. A held Message's jobs go on with the one
    /// Message that is new in this run, has its Message-ID and is in the move's destination
    /// Folder; their changes are put on that Message in the store too. With none or several,
    /// the jobs are dropped and reported. A hold waits while its destination does not open.
    ///
    /// A permanent delete goes on in the same way with the one Message that the pages kept out
    /// of the store for it. With none, the server has no such Message any more: that is what the
    /// person asked for, so nothing is reported.
    async fn decide(
        &self,
        markers: Vec<Marker>,
        found: Vec<Found>,
        unopened: &[FolderId],
    ) -> Result<()> {
        if markers.is_empty() {
            return Ok(());
        }
        let account = self.account;
        let unopened = unopened.to_vec();
        let (released, dropped) = self
            .db
            .call(move |s| decide_held(s, account, &markers, &found, &unopened))
            .await?;
        if released {
            self.emit(Event::ThreadsChanged { account });
            self.signals.kick();
        }
        if dropped > 0 {
            log::warn!(
                "account {}: {dropped} actions for a moved message were not sent",
                account.0
            );
            self.emit(Event::ActionFailed {
                account,
                error: Error::Rejected(
                    "Hyperbox could not apply your changes to a message that the server moved. \
                     The message shows the server's state again after the next sync."
                        .into(),
                ),
            });
        }
        Ok(())
    }

    /// Loads one page of older mail when the app asked for it (contract v8). It waits while a
    /// full sync runs (the list is not complete yet). A failure that a retry can fix asks again
    /// at the next round; the app hears of every page and every other failure.
    pub(crate) async fn older_work(&self) {
        if !self.signals.take_older() {
            return;
        }
        let account = self.account;
        let outcome = match self.older_page().await {
            Ok(None) => {
                self.signals
                    .older
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                return;
            }
            Ok(Some(more)) => Ok(more),
            Err(e) if e.is_transient() || matches!(e, Error::Auth(_)) => {
                log::info!("account {}: older mail waits: {e}", account.0);
                self.signals
                    .older
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Err(e)
            }
            Err(e) => {
                log::warn!("account {}: older mail: {e}", account.0);
                Err(e)
            }
        };
        self.emit(Event::Older { account, outcome });
    }

    /// One foreground window. Save headers before publishing the new IMAP identity map.
    pub(crate) async fn foreground_page(
        &self,
        folder: &str,
        from: Option<&SyncCursor>,
    ) -> Result<Option<SyncCursor>> {
        let mut selection = self.signals.folder_changes();
        let opening = selection.borrow_and_update().clone();
        if opening.as_ref().is_none_or(|(name, _)| name != folder) {
            return Ok(None);
        }
        let acquire = self.signals.reads.clone().lock_owned();
        tokio::pin!(acquire);
        // Join the fair lock queue before asking the background read to yield.
        let guard = tokio::select! {
            biased;
            guard = &mut acquire => guard,
            () = std::future::ready(()) => {
                self.signals.foreground_waiting.notify_one();
                tokio::select! {
                    _ = selection.changed() => return Ok(None),
                    guard = acquire => guard,
                }
            }
        };
        let account = self.account;
        self.reachable("Sign in to refresh this folder.")?;
        self.sure_of_paths().await?;
        let (current, asked) = self
            .db
            .call(move |s| Ok((current_cursor(s, account)?, s.queue.asked()?)))
            .await?;
        let request = |from| {
            self.source
                .folder_page_cached(folder, from, OLDER_PAGE, current.as_ref(), self)
        };
        let read = async {
            match request(from).await {
                Err(Error::CursorExpired(_)) if from.is_some() => request(None).await,
                result => result,
            }
        };
        let (mut page, replacement) = tokio::select! {
            biased;
            _ = selection.changed() => return Ok(None),
            result = read => result?,
        };
        if replacement.is_none()
            && !page
                .changes
                .iter()
                .all(|c| matches!(c, Change::Summary(_) | Change::New(_)))
        {
            return Err(Error::Invalid(
                "A folder page contained a change outside its window.".into(),
            ));
        }
        if from.is_none() && replacement.is_none() {
            let id = folder.to_owned();
            let limit = if page.more {
                page.changes.len().clamp(1, OLDER_PAGE)
            } else {
                OLDER_PAGE
            };
            let cached = self
                .db
                .call(move |s| s.store.folder_head(account, &id, limit as u32))
                .await?;
            let present: HashSet<_> = page
                .changes
                .iter()
                .filter_map(|change| match change {
                    Change::New(m) => Some(m.remote_id.as_str()),
                    Change::Summary(m) => Some(m.remote_id.as_str()),
                    _ => None,
                })
                .collect();
            let absent: Vec<_> = cached
                .into_iter()
                .filter(|id| !present.contains(id.as_str()))
                .collect();
            if !absent.is_empty() {
                let confirmed = tokio::select! {
                    biased;
                    _ = selection.changed() => return Ok(None),
                    result = self.source.recheck_members(&absent) => result?,
                };
                page.changes.extend(confirmed);
            }
        }
        let folders = self.folders_for(&page.changes).await?;
        let unopened = folder_ids(&page.unopened, &folders);
        let read = if from.is_none() {
            Read::Head
        } else {
            Read::History
        };
        let now = self.clock.mail_now_ms();
        let mut steps = tokio::task::spawn_blocking(move || {
            parse_page(account, page.changes, &folders, read, now)
        })
        .await
        .map_err(|e| Error::Storage(format!("a parse task stopped: {e}")))?;
        steps.unopened = unopened;
        let check_history = from.is_none() && replacement.is_none() && current.is_some();
        let events = self.events.clone();
        let (changed, copies) = self
            .db
            .call(move |s| {
                // A folder switch may cancel the IDLE observer while this blocking write runs.
                // Keep the gate until both the messages and their identity map are durable.
                let _guard = guard;
                let saved = save_folder(s, account, steps, asked, current.is_none(), replacement)?;
                report_arrivals(&events, account, saved.arrivals);
                Ok((saved.changed, saved.copies))
            })
            .await?;
        if changed {
            self.emit(Event::ThreadsChanged { account });
        }
        self.report_copies(copies);
        // Gmail membership removals arrive through history. Catch them on warm opens as well.
        if check_history && self.state() == Some(crate::AccountState::Idle) {
            self.signals.wake.notify_one();
        }
        let active = selection.borrow();
        if from.is_none() && *active == opening {
            let opened = opening;
            self.signals.ready_folder.send_if_modified(|ready| {
                if *ready == opened {
                    return false;
                }
                *ready = opened;
                true
            });
        }
        Ok(page.more.then_some(page.cursor))
    }

    /// One page of older mail into the store. `None` while a full sync runs; else whether more
    /// older mail is on the server.
    async fn older_page(&self) -> Result<Option<bool>> {
        let _guard = self.signals.reads.lock().await;
        let account = self.account;
        let (syncing, from, asked) = self
            .db
            .call(move |s| {
                let syncing =
                    s.queue.full_sync(account)?.is_some() || s.store.cursor(account)?.is_none();
                let asked = s.queue.asked()?;
                Ok((syncing, s.queue.older(account)?, asked))
            })
            .await?;
        let from = match from {
            _ if syncing => return Ok(None),
            Older::Done => return Ok(Some(false)),
            Older::From(from) => from,
        };
        let page = match self.source.older(from.as_ref(), OLDER_PAGE).await {
            Err(Error::CursorExpired(reason)) if from.is_some() => {
                log::info!("account {}: older mail from the start: {reason}", account.0);
                self.source.older(None, OLDER_PAGE).await?
            }
            page => page?,
        };
        let folders = self.folders_for(&page.changes).await?;
        let now = self.clock.mail_now_ms();
        let steps = tokio::task::spawn_blocking(move || {
            parse_page(account, page.changes, &folders, Read::History, now)
        })
        .await
        .map_err(|e| Error::Storage(format!("a parse task stopped: {e}")))?;
        let (cursor, more) = (page.cursor, page.more);
        let saved = self
            .db
            .call(move |s| {
                let saved = save(s, account, steps, asked, None, false, false)?;
                s.queue.set_older(account, &cursor, !more)?;
                Ok(saved)
            })
            .await?;
        if saved.changed {
            self.emit(Event::ThreadsChanged { account });
        }
        self.report_copies(saved.copies);
        Ok(Some(more))
    }

    /// Remote id → local id.
    async fn stored_folders(&self) -> Result<HashMap<String, FolderId>> {
        let account = self.account;
        let stored = self.db.call(move |s| s.store.folders(account)).await?;
        Ok(stored.into_iter().map(|f| (f.remote_id, f.id)).collect())
    }

    /// The Folders from the store, or from the server when `changes` name one the store does
    /// not have; remote id → local id.
    async fn folders_for(&self, changes: &[Change]) -> Result<HashMap<String, FolderId>> {
        let stored = self.stored_folders().await?;
        if names_unknown_folders(changes, &stored) {
            return self.refresh_folders().await;
        }
        Ok(stored)
    }

    pub(crate) async fn search_page(
        &self,
        query: &hyperbox_core::contract::query::Query,
        limit: usize,
    ) -> Result<(Vec<hyperbox_core::contract::model::ThreadId>, bool)> {
        let account = self.account;
        let guard = self.foreground_gate().await?;
        // Check after acquiring the gate. Two readers opening the same search share
        // the first successful download, even when both saw a miss before queuing.
        let key = query.clone();
        let (cached, folders) = self
            .db
            .call(move |s| {
                Ok((
                    s.store.cached_search(account, &key)?,
                    s.store.folders(account)?,
                ))
            })
            .await?;
        let Some(asked) = crate::search::by_folder_path(query, &folders) else {
            return Ok((Vec::new(), false));
        };
        if let Some(page) = &cached
            && crate::search::fresh(page, &self.clock)
            && (page.limit >= limit || !page.more)
        {
            let more = page.more || page.remote_ids.len() > limit;
            let ids = page
                .remote_ids
                .iter()
                .take(limit)
                .cloned()
                .collect::<Vec<_>>();
            let hits = self
                .db
                .call(move |s| s.store.threads_for_remote(account, &ids))
                .await?;
            return Ok((hits, more));
        }
        self.reachable("Sign in to search this account.")?;
        let (current, since) = self
            .db
            .call(move |s| Ok((current_cursor(s, account)?, s.queue.asked()?)))
            .await?;
        let page = self
            .source
            .search(&asked, limit, current.as_ref(), self)
            .await?;
        let parsed = if page.messages.is_empty() {
            ParsedPage::default()
        } else {
            let changes = page
                .messages
                .into_iter()
                .map(Change::Summary)
                .collect::<Vec<_>>();
            let folders = self.folders_for(&changes).await?;
            let now = self.clock.mail_now_ms();
            tokio::task::spawn_blocking(move || {
                parse_page(account, changes, &folders, Read::History, now)
            })
            .await
            .map_err(|e| Error::Storage(format!("a parse task stopped: {e}")))?
        };
        let key = query.clone();
        let more = page.more;
        let result = hyperbox_core::contract::store::CachedSearch {
            remote_ids: page.remote_ids,
            fetched_at: self.clock.now_ms() / 1000,
            limit,
            more,
        };
        let (changed, copies, hits) = self
            .db
            .call(move |s| {
                let _guard = guard;
                let (changed, copies) = if !parsed.steps.is_empty() || page.identity_state.is_some()
                {
                    let first = current.is_none();
                    let saved = save_folder(s, account, parsed, since, first, page.identity_state)?;
                    (saved.changed, saved.copies)
                } else {
                    (false, Vec::new())
                };
                // A foreground search can see mail outside an active backfill's window.
                // Reused hits carry no summary step but still belong to the account.
                if !result.remote_ids.is_empty() && s.queue.full_sync(account)?.is_some() {
                    s.queue
                        .protect_seen(account, result.remote_ids.iter().map(String::as_str))?;
                }
                let hits = s.store.threads_for_remote(account, &result.remote_ids)?;
                s.store.save_search(account, &key, &result)?;
                Ok((changed, copies, hits))
            })
            .await?;
        if changed {
            self.emit(Event::ThreadsChanged { account });
        }
        self.report_copies(copies);
        Ok((hits, more))
    }

    /// The server's Folders into the store; returns remote id → local id.
    pub(crate) async fn refresh_folders(&self) -> Result<HashMap<String, FolderId>> {
        let account = self.account;
        self.finish_rename_before_a_list().await?;
        let done = self.done_hides.clone();
        done.forget();
        // Of the request: what ended since then is not too old for this list, however long it takes.
        let (now, new) = (tokio::time::Instant::now(), self.new_folders.clone());
        let mut remote = self.source.folders().await?;
        let renames = self.renames.clone();
        let moves = self.done_moves.clone();
        let (saved, changed, deleted) = self
            .db
            .call(move |s| {
                new.complete(now, &mut remote);
                renames.apply(now, &mut remote);
                crate::whole_folder::removing::take_out(&mut s.queue, account, now, &mut remote);
                let before = s.store.folders(account)?;
                crate::renames::keep_places(s, account, &before, &mut remote)?;
                crate::folder_moves::keep_places(s, account, &moves, now, &mut remote)?;
                let deleted = crate::label_deletes::keep_deleted(s, account, &mut remote)?;
                departed::note(s, account, &before, &remote)?;
                s.queue
                    .keep_hidden_changes(account, done.list(), &before, &mut remote)?;
                let saved = s.store.set_folders(account, &remote)?;
                let mut by_id = saved.clone();
                by_id.sort_by_key(|f| f.id.0);
                let changed = before != by_id;
                Ok((saved, changed, deleted))
            })
            .await?;
        if changed {
            self.emit(Event::ThreadsChanged { account });
        }
        let saved = saved.into_iter().map(|f| (f.remote_id, f.id));
        Ok(saved.chain(deleted).collect())
    }
}

fn report_arrivals(
    events: &tokio::sync::broadcast::Sender<Event>,
    account: AccountId,
    messages: Vec<(MessageId, Option<Timestamp>)>,
) {
    if !messages.is_empty() {
        let _ = events.send(Event::NewMail { account, messages });
    }
}

impl Worker {
    /// After the store call of a page: the server's copies of sent Messages that it saved.
    pub(crate) fn report_copies(&self, copies: Vec<(OutboxId, SyncedCopy)>) {
        for (outbox, copy) in copies {
            self.emit(Event::SentCopy {
                account: self.account,
                outbox,
                message: copy.message,
                thread: copy.thread,
            });
        }
    }
}

fn save_folder(
    s: &mut State,
    account: AccountId,
    mut page: ParsedPage,
    asked: Asked,
    first: bool,
    replacement: Option<SyncCursor>,
) -> Result<Saved> {
    // A foreground open can win the race with the first background sync.
    let mut full = s.queue.full_sync(account)?.is_some();
    if first && !full {
        s.queue.begin_full_sync(account)?;
        full = true;
    }
    if full {
        page.arrivals.clear();
        s.queue.protect_seen(
            account,
            page.steps.iter().filter_map(|step| match step {
                Step::Save(m) => Some(m.0.remote_id.as_str()),
                Step::Skipped(id) | Step::Folders(id, _) | Step::Flags(id, _) => Some(id.as_str()),
                Step::Delete(..) => None,
            }),
        )?;
    }
    let saved = save(s, account, page, asked, None, false, false)?;
    if let Some(cursor) = replacement {
        if full {
            s.queue.add_seen(account, [], &cursor)?;
        }
        s.store.set_cursor(account, &cursor)?;
    }
    Ok(saved)
}

fn current_cursor(s: &State, account: AccountId) -> Result<Option<SyncCursor>> {
    match s.queue.full_sync(account)? {
        Some(cursor) => Ok(cursor),
        None => s.store.cursor(account),
    }
}

/// A server change, parsed and mapped to local Folder ids.
enum Step {
    Save(Box<(MessageMeta, MessageBody)>),
    /// A new Message that cannot be parsed: logged, not saved, but seen by a full sync.
    Skipped(String),
    Flags(String, Flags),
    Folders(String, Vec<FolderId>),
    /// Gone from every Folder that opened. The Folders are the closed ones that still have it.
    Delete(String, Vec<FolderId>),
}

impl Step {
    fn remote_id(&self) -> &str {
        match self {
            Self::Save(m) => &m.0.remote_id,
            Self::Skipped(id) | Self::Flags(id, _) | Self::Folders(id, _) | Self::Delete(id, _) => {
                id
            }
        }
    }

    /// The Message and all its Folders, when the step says them.
    fn folders(&mut self) -> Option<(&str, &mut Vec<FolderId>)> {
        match self {
            Self::Save(m) => Some((&m.0.remote_id, &mut m.0.folders)),
            Self::Folders(id, folders) => Some((id, folders)),
            Self::Skipped(_) | Self::Flags(..) | Self::Delete(..) => None,
        }
    }
}

fn same_folders(a: &[FolderId], b: &[FolderId]) -> bool {
    a.len() == b.len() && a.iter().all(|f| b.contains(f))
}

fn names_unknown_folders(changes: &[Change], known: &HashMap<String, FolderId>) -> bool {
    changes.iter().any(|c| match c {
        Change::New(m) => m.folders.iter().any(|f| !known.contains_key(f)),
        Change::Summary(m) => m.folders.iter().any(|f| !known.contains_key(f)),
        Change::Folders { folders, .. } => folders.iter().any(|f| !known.contains_key(f)),
        _ => false,
    })
}

/// The ids of the Folders with these names that the store has.
fn folder_ids(names: &[String], folders: &HashMap<String, FolderId>) -> Vec<FolderId> {
    names
        .iter()
        .filter_map(|name| folders.get(name).copied())
        .collect()
}

#[derive(Clone, Copy)]
enum Read {
    /// Account deltas can contain raw deliveries as well as provider-marked summaries.
    Changes,
    /// Only the provider knows whether an item in the current folder head actually arrived.
    Head,
    History,
}

#[derive(Default)]
struct ParsedPage {
    steps: Vec<Step>,
    arrivals: HashMap<String, Option<Timestamp>>,
    /// The iMIP parts of the new Messages.
    invitations: Vec<crate::invitations::Mail>,
    /// The Folders that did not open: `save` keeps the Messages that the store has there.
    unopened: Vec<FolderId>,
}

/// Parses new Messages. One that cannot be parsed is skipped and logged; the batch goes on.
fn parse_page(
    account: AccountId,
    changes: Vec<Change>,
    folders: &HashMap<String, FolderId>,
    read: Read,
    now_ms: i64,
) -> ParsedPage {
    let ids = |names: &[String]| folder_ids(names, folders);
    let mut arrivals = HashMap::new();
    let mut invitations = Vec::new();
    let steps = changes
        .into_iter()
        .map(|change| match change {
            Change::New(m) => {
                if matches!(read, Read::Changes) {
                    arrivals.insert(m.remote_id.clone(), m.received);
                }
                match hyperbox_mime::parse(&m.raw, account, &m.remote_id, m.received) {
                    Ok((mut meta, body)) => {
                        let id = meta.message_id.as_deref();
                        invitations.extend(crate::invitations::Mail::of(
                            &m.raw,
                            id,
                            &meta.from.email,
                            &m.remote_id,
                        ));
                        meta.flags = m.flags;
                        meta.provider_thread = m.provider_thread;
                        meta.folders = ids(&m.folders);
                        meta.code = codes::code(&meta, &body, now_ms);
                        Step::Save(Box::new((meta, body)))
                    }
                    Err(e) => {
                        log::warn!("account {}: skipped a message: {e}", account.0);
                        Step::Skipped(m.remote_id)
                    }
                }
            }
            // The headers parse like a whole message; the server gives the snippet and size.
            Change::Summary(m) => {
                if m.arrived && !matches!(read, Read::History) {
                    arrivals.insert(m.remote_id.clone(), m.received);
                }
                match hyperbox_mime::parse(&m.headers, account, &m.remote_id, m.received) {
                    Ok((mut meta, _)) => {
                        meta.flags = m.flags;
                        meta.provider_thread = m.provider_thread;
                        meta.folders = ids(&m.folders);
                        meta.snippet = m.snippet;
                        meta.size = m.size;
                        meta.attachments = Vec::new();
                        let body = MessageBody {
                            missing: true,
                            ..MessageBody::default()
                        };
                        Step::Save(Box::new((meta, body)))
                    }
                    Err(e) => {
                        log::warn!("account {}: skipped a message: {e}", account.0);
                        Step::Skipped(m.remote_id)
                    }
                }
            }
            Change::Flags { remote_id, flags } => Step::Flags(remote_id, flags),
            Change::Folders { remote_id, folders } => Step::Folders(remote_id, ids(&folders)),
            Change::Deleted { remote_id } => Step::Delete(remote_id, Vec::new()),
        })
        .collect();
    ParsedPage {
        steps,
        arrivals,
        invitations,
        unopened: Vec::new(),
    }
}

/// A Message with a Message-ID saved by this run: a candidate for a held Message.
struct Found {
    header: String,
    remote_id: String,
    folders: Vec<FolderId>,
}

#[derive(Default)]
struct Saved {
    changed: bool,
    arrivals: Vec<(MessageId, Option<Timestamp>)>,
    /// The Messages saved, when the run looks for held Messages.
    found: Vec<Found>,
    /// Messages saved so far by a full sync.
    progress: Option<u64>,
    /// An invitation queued a change of the account's calendar.
    calendar: bool,
    /// The server's copies of Messages this run sent, by Outbox row (`copies`).
    copies: Vec<(OutboxId, SyncedCopy)>,
}

/// Saves one page in order, new Messages in batches, then the cursor (after its batch:
/// at-least-once, and upserts repeat safely). A page of older mail has no sync cursor.
///
/// A Message with jobs the server has not done yet gets the server's state with those jobs
/// put on top (`delta`), so the sync neither undoes a local change nor loses a server change
/// to something else. A job that ended after the page was `asked` for is under them
/// (`crate::finished`). With `collect`, it returns the saved Messages for the hold decision.
///
/// A Message that the person deleted for good stays out of the store while its delete waits, and
/// so does one that is perhaps the same Message under a new id (`deletes`).
fn save(
    s: &mut State,
    account: AccountId,
    mut page: ParsedPage,
    asked: Asked,
    cursor: Option<&SyncCursor>,
    full: bool,
    collect: bool,
) -> Result<Saved> {
    let account_record = crate::local::account(s.store.as_ref(), account)?;
    let one_folder = matches!(account_record.mail.backend, MailBackend::Graph);
    let mut finished = {
        let (remotes, _) = named(&page.steps);
        s.queue.finished(account, &remotes, asked, one_folder)?
    };
    // The store knows the Message under its new id, or the person deleted it.
    let mut gone: HashSet<String> = finished.gone().into_iter().collect();
    if !gone.is_empty() {
        let ids: Vec<String> = gone.iter().cloned().collect();
        for stored in s.store.existing_remote_ids(account, &ids)? {
            gone.remove(&stored);
        }
        page.steps.retain(|step| !gone.contains(step.remote_id()));
    }
    // After a move to Graph (`moving.rs`) or a hold, before the jobs and the batch read the ids.
    let rekeyed = {
        let messages: Vec<(&str, &str, &[FolderId])> = page
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Save(m) => {
                    m.0.message_id
                        .as_deref()
                        .map(|header| (m.0.remote_id.as_str(), header, m.0.folders.as_slice()))
                }
                _ => None,
            })
            .collect();
        if rekey_held(s, account, &messages)? {
            let (remotes, _) = named(&page.steps);
            finished = s.queue.finished(account, &remotes, asked, one_folder)?;
        }
        crate::moving::rekey_left(s, account, &messages)?
    };
    keep_unopened(s, account, &mut page)?;
    let emails = page.steps.iter_mut().filter_map(Step::folders);
    crate::label_deletes::note(s, account, emails)?;
    // The queue can hold thousands of changes, so the page reads only those of its Messages.
    let (remotes, headers) = named(&page.steps);
    let pending = s.queue.pending_actions(account, &remotes)?;
    let sending = match pending.is_empty() {
        true => HashSet::new(),
        false => s.queue.sending(account, &remotes)?,
    };
    let rechecks = s.queue.rechecks_of(account, &remotes)?;
    let mut observed = Vec::new();
    let mailbox = Mailbox::of(s.store.as_ref(), account)?;
    let folder_list = &mailbox.folders;
    let inbox = folder_list
        .iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .map(|f| f.id);
    let sent = folder_list
        .iter()
        .find(|f| f.role == Some(FolderRole::Sent))
        .map(|f| f.id);
    let drafts = folder_list
        .iter()
        .find(|f| f.role == Some(FolderRole::Drafts))
        .map(|f| f.id);
    // Only an Account that sent Messages in the last day looks for their copies.
    let sought = s.queue.outcomes.looks_for(account);
    let mut landed: Vec<MessageId> = Vec::new();
    let places = mailbox.places();
    let on_top =
        |remote_id: &str| -> &[Action] { pending.get(remote_id).map_or(&[], Vec::as_slice) };
    // What a change that the server has, or perhaps has, covers: it can be a newer change of
    // another device.
    let mut covered: Vec<(String, &str, bool)> = Vec::new();
    let looked_for: &[&str] = if crate::edits::keeps_copies(s.store.as_ref(), account)? {
        &headers
    } else {
        &[]
    };
    let mut waiting = s.queue.waiting_deletes(account, &remotes, looked_for)?;
    let mut show = false;

    let store = s.store.as_mut();
    let mut saved = Saved {
        changed: rekeyed,
        ..Saved::default()
    };
    let mut seen = Vec::new();
    let mut count = 0;
    let mut batch = Vec::new();
    let mut candidates = page.arrivals;
    if !candidates.is_empty() {
        let ids = candidates.keys().cloned().collect::<Vec<_>>();
        for known in store.existing_remote_ids(account, &ids)? {
            candidates.remove(&known);
        }
    }
    let mut upsert =
        |store: &mut dyn Store, batch: &mut Vec<(MessageMeta, MessageBody)>| -> Result<u64> {
            if batch.is_empty() {
                return Ok(0);
            }
            let ids = store.upsert_messages(batch)?;
            let count = batch.len() as u64;
            for ((meta, _), id) in batch.drain(..).zip(ids) {
                if sought.as_ref().is_some_and(|sought| {
                    sought.wants(meta.message_id.as_deref(), meta.in_reply_to.as_deref())
                }) {
                    landed.push(id);
                }
                if let Some(received) = candidates.remove(&meta.remote_id)
                    && inbox.is_some_and(|folder| meta.folders.contains(&folder))
                    && !meta.flags.seen
                {
                    saved.arrivals.push((id, received));
                }
            }
            Ok(count)
        };
    for step in page.steps {
        let done = match step {
            Step::Save(m) => {
                let (mut meta, body) = *m;
                if finished.has(&meta.remote_id) {
                    let asks =
                        rechecks.contains(&meta.remote_id) && finished.before(&meta.remote_id);
                    let flags = finished.flags(&meta.remote_id, meta.flags);
                    if std::mem::replace(&mut meta.flags, flags) != flags {
                        covered.push((meta.remote_id.clone(), "flags", true));
                    } else if asks {
                        observed.push((meta.remote_id.clone(), Some("flags")));
                    }
                    let server = meta.folders.clone();
                    meta.folders = finished.folders(&meta.remote_id, server.clone(), &places);
                    if !same_folders(&server, &meta.folders) {
                        covered.push((meta.remote_id.clone(), "folders", true));
                    } else if asks {
                        observed.push((meta.remote_id.clone(), Some("folders")));
                    }
                } else if rechecks.contains(&meta.remote_id) {
                    observed.push((meta.remote_id.clone(), None));
                }
                let jobs = on_top(&meta.remote_id);
                if !jobs.is_empty() {
                    s.queue
                        .observe(account, &meta.remote_id, meta.flags, &meta.folders)?;
                    if let Some(header) = &meta.message_id {
                        crate::jobs::name(&s.queue.conn, account, &meta.remote_id, header)?;
                    }
                }
                let mut deleted = waiting.waits(&meta.remote_id);
                if deleted {
                    waiting.refresh(&s.queue.conn, &meta, &body)?;
                } else if jobs.iter().any(|j| matches!(j, Action::Delete { .. })) {
                    waiting.choose(&s.queue.conn, &places, &meta, &body)?;
                    deleted = true;
                }
                let flags = delta::flags_after(meta.flags, jobs);
                let folders = delta::folders_after(meta.folders.clone(), jobs, &places);
                if sending.contains(&meta.remote_id) {
                    if flags != meta.flags {
                        covered.push((meta.remote_id.clone(), "flags", true));
                    }
                    if !same_folders(&folders, &meta.folders) {
                        covered.push((meta.remote_id.clone(), "folders", true));
                    }
                }
                (meta.flags, meta.folders) = (flags, folders);
                if full {
                    seen.push((meta.remote_id.clone(), true));
                }
                if deleted || (meta.folders.is_empty() && finished.deleted(&meta.remote_id)) {
                    count += upsert(store, &mut batch)?;
                    if store.message_state(account, &meta.remote_id)?.is_none() {
                        continue;
                    }
                    if meta.folders.is_empty() {
                        store.delete_message(account, &meta.remote_id)?;
                        saved.changed = true;
                        continue;
                    }
                }
                let mut place = None;
                if let Some(name) = waiting.place_of(&meta, &places) {
                    place = Some(name.to_owned());
                    count += upsert(store, &mut batch)?;
                    if !waiting.found(&meta.remote_id)
                        && store.message_state(account, &meta.remote_id)?.is_some()
                    {
                        place = None;
                    }
                }
                if place.is_none()
                    && collect
                    && let Some(header) = &meta.message_id
                {
                    saved.found.push(Found {
                        header: header.clone(),
                        remote_id: meta.remote_id.clone(),
                        folders: meta.folders.clone(),
                    });
                }
                let body = crate::sent_bodies::fill(&s.queue.conn, account, sent, &mut meta, body)?;
                crate::sent_bodies::apply_parts(&s.queue.conn, account, sent, &mut meta, &body)?;
                if let Some(place) = place {
                    waiting.keep(&s.queue.conn, &place, &meta, &body)?;
                    continue;
                }
                if waiting.found(&meta.remote_id) {
                    waiting.release(&s.queue.conn, account, &meta.remote_id)?;
                }
                batch.push((meta, body));
                continue;
            }
            Step::Skipped(remote_id) => {
                if full {
                    seen.push((remote_id, false));
                }
                continue;
            }
            Step::Flags(remote_id, flags) if waiting.found(&remote_id) => {
                show |= waiting.change(&s.queue.conn, account, &remote_id, &places, |meta| {
                    meta.flags = flags;
                })?;
                continue;
            }
            Step::Folders(remote_id, folders) | Step::Delete(remote_id, folders)
                if waiting.found(&remote_id) && !folders.is_empty() =>
            {
                show |= waiting.change(&s.queue.conn, account, &remote_id, &places, |meta| {
                    meta.folders = folders;
                })?;
                continue;
            }
            Step::Flags(remote_id, server) => {
                count += upsert(store, &mut batch)?;
                let flags = finished.flags(&remote_id, server);
                if !on_top(&remote_id).is_empty() || rechecks.contains(&remote_id) {
                    s.queue.observe_flags(account, &remote_id, flags)?;
                }
                let told =
                    !finished.has(&remote_id) || (flags == server && finished.before(&remote_id));
                if rechecks.contains(&remote_id) && told {
                    observed.push((remote_id.clone(), Some("flags")));
                }
                let shown = delta::flags_after(flags, on_top(&remote_id));
                if flags != server || (sending.contains(&remote_id) && shown != flags) {
                    covered.push((remote_id.clone(), "flags", true));
                }
                store.set_flags(account, &remote_id, shown)
            }
            Step::Folders(remote_id, server) => {
                count += upsert(store, &mut batch)?;
                let known = finished.folders(&remote_id, server.clone(), &places);
                if !on_top(&remote_id).is_empty() || rechecks.contains(&remote_id) {
                    s.queue.observe_folders(account, &remote_id, &known)?;
                }
                let told = !finished.has(&remote_id)
                    || (same_folders(&server, &known) && finished.before(&remote_id));
                if rechecks.contains(&remote_id) && told {
                    observed.push((remote_id.clone(), Some("folders")));
                }
                let folders = delta::folders_after(known.clone(), on_top(&remote_id), &places);
                if !same_folders(&server, &known)
                    || (sending.contains(&remote_id) && !same_folders(&known, &folders))
                {
                    covered.push((remote_id.clone(), "folders", true));
                }
                let deleted = waiting.waits(&remote_id) || finished.deleted(&remote_id);
                if folders.is_empty() && deleted {
                    store.delete_message(account, &remote_id)
                } else {
                    store.set_message_folders(account, &remote_id, &folders)
                }
            }
            // The server had it when it took the move, so a look at one Folder after another
            // missed it. Only a full sync tells when no answer names it.
            Step::Delete(remote_id, kept) if kept.is_empty() && finished.moved(&remote_id) => {
                covered.push((remote_id, "folders", false));
                continue;
            }
            Step::Delete(remote_id, kept) => {
                count += upsert(store, &mut batch)?;
                let settled = kept.is_empty() || !finished.has(&remote_id);
                if rechecks.contains(&remote_id) && settled {
                    observed.push((remote_id.clone(), None));
                }
                if kept.is_empty() {
                    if waiting.waits(&remote_id) || waiting.found(&remote_id) {
                        waiting.lose(&s.queue.conn, account, &remote_id)?;
                    }
                    store.delete_message(account, &remote_id)
                } else {
                    let server = kept;
                    let known = finished.folders(&remote_id, server.clone(), &places);
                    let jobs = on_top(&remote_id);
                    if !jobs.is_empty() {
                        s.queue.observe_folders(account, &remote_id, &known)?;
                    }
                    let folders = delta::folders_after(known.clone(), jobs, &places);
                    if !same_folders(&server, &known)
                        || (sending.contains(&remote_id) && !same_folders(&known, &folders))
                    {
                        covered.push((remote_id.clone(), "folders", true));
                    }
                    let deleted = waiting.waits(&remote_id) || finished.deleted(&remote_id);
                    if folders.is_empty() && deleted {
                        store.delete_message(account, &remote_id)
                    } else {
                        store.set_message_folders(account, &remote_id, &folders)
                    }
                }
            }
        };
        match done {
            Ok(()) => saved.changed = true,
            // A change for a Message the store does not have.
            Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    count += upsert(store, &mut batch)?;
    s.queue.deletes_pending |= show;
    saved.changed |= count > 0;
    saved.copies = copies(s, account, landed, sent, drafts);
    for (remote, kind) in observed {
        s.queue.observed(account, &remote, kind)?;
    }
    for (remote, kind, known) in covered {
        finished::ask(&s.queue.conn, account, &remote, kind, known)?;
    }
    // Before the cursor: a failure here reads the page again.
    if !page.invitations.is_empty() {
        let trusted = crate::invitations::trusted_server(&account_record);
        let now = crate::invitations::wall_ms();
        for mail in &page.invitations {
            saved.calendar |= crate::invitations::receive(
                s,
                account,
                &account_record.address,
                trusted,
                mail,
                now,
            )?;
        }
    }
    let Some(cursor) = cursor else {
        return Ok(saved);
    };
    if full {
        saved.progress = Some(s.queue.add_seen(
            account,
            seen.iter().map(|(id, parsed)| (id.as_str(), *parsed)),
            cursor,
        )?);
    }
    s.store.set_cursor(account, cursor)?;
    Ok(saved)
}

/// The ids of the Messages that `steps` change, and the Message-ID headers of the new ones.
fn named(steps: &[Step]) -> (Vec<&str>, Vec<&str>) {
    let mut headers = Vec::new();
    let remotes = steps
        .iter()
        .map(|step| {
            if let Step::Save(m) = step {
                headers.extend(m.0.message_id.as_deref());
            }
            step.remote_id()
        })
        .collect();
    (remotes, headers)
}

/// Before a page saves `messages` (their id, Message-ID and Folders), each held Message takes its
/// new id when the page has it: the only Message that the store does not have yet with this
/// Message-ID in the move's destination. The row keeps its [`MessageId`], so an Undo still finds
/// it. The held jobs take the id too and are on top of the page, but they wait for the end of the
/// run (`Worker::decide`), which sees every page.
///
/// The page can name the Message by its copy in another Folder first, before the sync read the
/// destination. Then the move goes on top of the page. Returns whether it did.
fn rekey_held(
    s: &mut State,
    account: AccountId,
    messages: &[(&str, &str, &[FolderId])],
) -> Result<bool> {
    let headers: Vec<&str> = messages.iter().map(|m| m.1).collect();
    let markers = s.queue.markers_of(account, &headers)?;
    if markers.is_empty() {
        return Ok(false);
    }
    let mut on_top = false;
    let ids: Vec<String> = messages.iter().map(|m| m.0.to_owned()).collect();
    let stored = s.store.existing_remote_ids(account, &ids)?;
    // Another device moved a held Message, and the person moved it again under that id: two
    // markers have its Message-ID. The new id is the one of the Message in the store.
    let held: Vec<String> = markers.iter().map(|m| m.remote_id.clone()).collect();
    let held = s.store.existing_remote_ids(account, &held)?;
    let shown: HashSet<String> = markers
        .iter()
        .filter(|m| held.contains(&m.remote_id))
        .filter_map(|m| m.header.clone())
        .collect();
    let folders = s.store.folders(account)?;
    let mut rekeyed = Vec::new();
    for marker in markers {
        let lost = !held.contains(&marker.remote_id);
        if lost && marker.header.as_ref().is_some_and(|h| shown.contains(h)) {
            continue;
        }
        // The row of a Message that the person deleted is its copy in another Folder.
        if marker.found
            || s.queue
                .place_of_delete(account, &marker.remote_id)?
                .is_some()
        {
            continue;
        }
        let destination = folders
            .iter()
            .find(|f| marker.folder.as_ref() == Some(&f.remote_id));
        let new = |there: &dyn Fn(&[FolderId]) -> bool| {
            let mut ids = messages
                .iter()
                .filter(|(id, header, on)| {
                    marker.header.as_deref() == Some(header)
                        && there(on)
                        && !stored.iter().any(|known| known == id)
                })
                .map(|m| m.0);
            let first = ids.next();
            // A page can name one Message more than once.
            (first, ids.any(|id| Some(id) != first))
        };
        let new = match new(&|on| destination.is_some_and(|f| on.contains(&f.id))) {
            (Some(new), false) => new,
            (Some(_), true) => continue,
            (None, _) => {
                let row = server_state(s, account, &marker.remote_id)?;
                let (Some(destination), Some((_, row))) = (destination, row) else {
                    continue;
                };
                let copy = |on: &[FolderId]| !on.is_empty() && on.iter().all(|f| row.contains(f));
                let (Some(new), false) = new(&copy) else {
                    continue;
                };
                let action = Action::Move {
                    remote_id: new.to_owned(),
                    add: vec![destination.remote_id.clone()],
                    remove: Vec::new(),
                };
                let touched = [destination.id];
                finished::note(&s.queue.conn, account, new, &action, false, &touched)?;
                on_top = true;
                new
            }
        };
        rekeyed.push((marker, new.to_owned()));
    }
    (s.queue).found_held(s.store.as_mut(), account, rekeyed)?;
    Ok(on_top)
}

/// What the server has for a stored Message as far as Hyperbox knows: without the changes that
/// wait.
fn server_state(
    s: &State,
    account: AccountId,
    remote: &str,
) -> Result<Option<(Flags, Vec<FolderId>)>> {
    let Some((flags, folders)) = s.store.message_state(account, remote)? else {
        return Ok(None);
    };
    if s.queue.pending_actions(account, &[remote])?.is_empty() {
        return Ok(Some((flags, folders)));
    }
    Ok(Some((
        s.queue.base_flags(account, remote)?.unwrap_or(flags),
        s.queue.base_folders(account, remote)?.unwrap_or(folders),
    )))
}

/// The decisions of `Worker::decide`. Returns whether a job goes on, and how many are dropped.
fn decide_held(
    s: &mut State,
    account: AccountId,
    markers: &[Marker],
    found: &[Found],
    unopened: &[FolderId],
) -> Result<(bool, usize)> {
    // A page of this run can have given a held Message its new id.
    let run: HashSet<i64> = markers.iter().map(|m| m.id).collect();
    let mut markers = s.queue.markers(account)?;
    markers.retain(|m| run.contains(&m.id));
    let places = Mailbox::of(s.store.as_ref(), account)?.places();
    let alike = s.queue.alike(account, &markers)?;
    // The changes of an earlier marker with the same Message-ID are not for these.
    let taken: HashSet<&str> = markers
        .iter()
        .filter(|m| m.found)
        .map(|m| m.remote_id.as_str())
        .collect();
    let (mut released, mut dropped) = (false, 0);
    let mut sure_ones = Vec::new();
    for marker in &markers {
        if !marker.found {
            released |= !sure_ones.is_empty();
            s.queue
                .release_found(account, &std::mem::take(&mut sure_ones))?;
        }
        let place = s.queue.place_of_delete(account, &marker.remote_id)?;
        let looked_in = place.as_ref().or(marker.folder.as_ref());
        let destination = looked_in.and_then(|f| places.ids.get(f));
        if destination.is_some_and(|d| unopened.contains(d)) {
            continue;
        }
        if marker.found {
            // A permanent delete of the found Message named its new id, so no other can be meant.
            let sure = place.is_some()
                || (s.store.message_state(account, &marker.remote_id)?.is_some()
                    && !found.iter().any(|f| {
                        marker.header.as_ref() == Some(&f.header)
                            && f.remote_id != marker.remote_id
                            && destination.is_some_and(|d| f.folders.contains(d))
                    }));
            if sure {
                // The store shows the changes already.
                sure_ones.push(marker);
            } else {
                dropped += drop_found(s, account, marker)?;
            }
            continue;
        }
        if let Some(place) = &place {
            let found = match &marker.header {
                Some(header) if destination.is_some() => {
                    Some(s.queue.candidates(&alike, header, place)?)
                }
                _ => None,
            };
            if let Some([one]) = found.as_deref()
                && !s.queue.has_rival(&alike, marker)?
            {
                s.queue.release(account, marker, one)?;
                released = true;
                continue;
            }
            let gone = found.is_some_and(|found| found.is_empty());
            dropped += not_done(&s.queue.drop_held(account, marker, gone)?, gone);
            continue;
        }
        let matches: HashSet<&str> = found
            .iter()
            .filter(|f| {
                marker.header.as_ref() == Some(&f.header)
                    && destination.is_some_and(|d| f.folders.contains(d))
                    && !taken.contains(f.remote_id.as_str())
            })
            .map(|f| f.remote_id.as_str())
            .collect();
        // Here the permanent deletes are those of Messages that the store never had.
        let gone = matches.is_empty();
        let mut matches = matches.into_iter();
        let (Some(one), None) = (matches.next(), matches.next()) else {
            dropped += not_done(&s.queue.drop_held(account, marker, gone)?, gone);
            continue;
        };
        // Not the state of the page that named it: the person can have changed the Message since.
        let server = server_state(s, account, one)?;
        released |= !s.queue.release(account, marker, one)?.is_empty();
        let Some((flags, folders)) = server else {
            continue;
        };
        s.queue.observe_flags(account, one, flags)?;
        s.queue.observe_folders(account, one, &folders)?;
        let pending = s.queue.pending_actions(account, &[one])?;
        let jobs = pending.get(one).map_or(&[][..], Vec::as_slice);
        let flags = delta::flags_after(flags, jobs);
        let on = delta::folders_after(folders, jobs, &places);
        for done in [
            s.store.set_flags(account, one, flags),
            s.store.set_message_folders(account, one, &on),
        ] {
            match done {
                Ok(()) | Err(Error::NotFound(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }
    released |= !sure_ones.is_empty();
    s.queue.release_found(account, &sure_ones)?;
    Ok((released, dropped))
}

/// How many of the dropped `jobs` of one Message to report. When the Message is `gone`, its
/// permanent delete is done, and so are the changes before it.
fn not_done(jobs: &[Action], gone: bool) -> usize {
    let after = jobs.iter().rev();
    after
        .take_while(|job| !(gone && matches!(job, Action::Delete { .. })))
        .count()
}

/// Drops the held jobs of a Message that has its new id. The store shows them, so it goes back to
/// what the server has. Returns the number of jobs.
fn drop_found(s: &mut State, account: AccountId, marker: &Marker) -> Result<usize> {
    let remote = &marker.remote_id;
    let flags = s.queue.base_flags(account, remote)?;
    let folders = s.queue.base_folders(account, remote)?;
    let dropped = s.queue.drop_held(account, marker, false)?.len();
    if dropped == 0 {
        return Ok(0);
    }
    let edit = Edit {
        remote_id: remote.clone(),
        flags,
        folders,
    };
    match s.store.apply_edits(account, &[edit]) {
        Ok(()) | Err(Error::NotFound(_)) => Ok(dropped),
        Err(e) => Err(e),
    }
}

/// Adds to each change the closed Folders that have the Message: an IMAP page cannot tell about
/// them. The other servers name every Folder of a Message, and so does Gmail over IMAP.
///
/// A deleted Message leaves a closed Folder that the page gives to the same email under another
/// id: another copy names the Message now, and the email would be in that Folder two times.
fn keep_unopened(s: &State, account: AccountId, page: &mut ParsedPage) -> Result<()> {
    if page.unopened.is_empty() {
        return Ok(());
    }
    let profile = crate::local::account(s.store.as_ref(), account)?;
    if profile.semantics.no_folder || !matches!(profile.mail.backend, MailBackend::Imap(_)) {
        return Ok(());
    }
    let header = |remote_id: &str| -> Result<Option<String>> {
        let stored = crate::local::by_remote_id(s.store.as_ref(), account, remote_id)?;
        Ok(stored.and_then(|meta| meta.message_id))
    };
    // What the page itself says, before the loop below adds to it.
    let mut named = HashSet::new();
    for step in &page.steps {
        let (email, folders) = match step {
            Step::Save(m) => (m.0.message_id.clone(), &m.0.folders),
            Step::Folders(id, on) if on.iter().any(|f| page.unopened.contains(f)) => {
                (header(id)?, on)
            }
            _ => continue,
        };
        named.extend(folders.iter().map(|f| (*f, email.clone())));
    }
    for step in &mut page.steps {
        let deleted = matches!(step, Step::Delete(..));
        let (remote_id, folders) = match step {
            Step::Save(m) => {
                let meta = &mut m.0;
                (&meta.remote_id, &mut meta.folders)
            }
            Step::Folders(remote_id, folders) | Step::Delete(remote_id, folders) => {
                (&*remote_id, folders)
            }
            Step::Skipped(_) | Step::Flags(..) => continue,
        };
        let mut closed = server_folders(s, account, remote_id)?;
        closed.retain(|f| page.unopened.contains(f) && !folders.contains(f));
        if deleted
            && !closed.is_empty()
            && let Some(email) = header(remote_id)?
        {
            closed.retain(|f| !named.contains(&(*f, Some(email.clone()))));
        }
        folders.extend(closed);
    }
    Ok(())
}

/// The Folders of a stored Message as the server last gave them, under the waiting changes.
fn server_folders(s: &State, account: AccountId, remote_id: &str) -> Result<Vec<FolderId>> {
    if let Some(folders) = s.queue.base_folders(account, remote_id)? {
        return Ok(folders);
    }
    let state = s.store.message_state(account, remote_id)?;
    Ok(state.map(|(_, folders)| folders).unwrap_or_default())
}

/// Names the server's copy of each Message the Account sent among `landed`, the Messages a page
/// saved, as the store has them once the whole page is in. Only reads the store: a read that
/// fails is logged and costs only that name.
fn copies(
    s: &mut State,
    account: AccountId,
    mut landed: Vec<MessageId>,
    sent: Option<FolderId>,
    drafts: Option<FolderId>,
) -> Vec<(OutboxId, SyncedCopy)> {
    if landed.is_empty() {
        return Vec::new();
    }
    landed.sort();
    landed.dedup();
    let store = &s.store;
    let found: Vec<Landed> = landed
        .into_iter()
        .filter_map(|id| match store.message(id) {
            Ok((thread, meta, body)) => Some(Landed {
                id,
                thread,
                draft: meta.flags.draft || drafts.is_some_and(|f| meta.folders.contains(&f)),
                in_sent: sent.is_some_and(|f| meta.folders.contains(&f)),
                message_id: meta.message_id,
                in_reply_to: meta.in_reply_to,
                from: meta.from.email,
                subject: meta.subject,
                date: meta.date,
                body_missing: body.missing,
            }),
            // A later change of the page deleted it.
            Err(Error::NotFound(_)) => None,
            Err(e) => {
                log::warn!("account {}: a saved message did not read: {e}", account.0);
                None
            }
        })
        .collect();
    note_copies(s, account, &found)
}

/// [`Outcomes::note_copies`](crate::outcomes::Outcomes::note_copies) with the Account's own
/// addresses.
pub(crate) fn note_copies(
    s: &mut State,
    account: AccountId,
    found: &[Landed],
) -> Vec<(OutboxId, SyncedCopy)> {
    let State { store, queue } = s;
    let mut own: Option<HashSet<String>> = None;
    queue.outcomes.note_copies(account, found, |address| {
        own.get_or_insert_with(|| own_addresses(store.as_ref(), account))
            .contains(&address.to_lowercase())
    })
}

/// The Account's address and identities, in lower case.
fn own_addresses(store: &dyn Store, account: AccountId) -> HashSet<String> {
    match crate::local::account(store, account) {
        Ok(record) => std::iter::once(record.address)
            .chain(record.identities.into_iter().map(|i| i.address.email))
            .map(|a| a.to_lowercase())
            .collect(),
        Err(e) => {
            log::warn!("account {}: its addresses did not read: {e}", account.0);
            HashSet::new()
        }
    }
}

/// Deletes these stored Messages, except the ones that got a job since the list was made, also one
/// that ended after it (`listed`: the last finished change then). A Message in one of the
/// `unopened` Folders stays there. Returns whether it removed any.
pub(crate) fn sweep_chunk(
    s: &mut State,
    account: AccountId,
    remote_ids: &[String],
    unopened: &[FolderId],
    listed: i64,
) -> Result<bool> {
    let mut pending: HashSet<String> = s.queue.pending(account, remote_ids)?;
    pending.extend(s.queue.finished_since(account, remote_ids, listed)?);
    let asked = s.queue.rechecks_of(account, remote_ids)?;
    let profile = crate::local::account(s.store.as_ref(), account)?;
    // Labels over IMAP: each label is a mailbox, and the server can hide some of them or
    // refuse to open them. The Gmail API lists every Message, so its scan is complete.
    let labels_over_imap =
        profile.semantics.no_folder && matches!(profile.mail.backend, MailBackend::Imap(_));
    let partial_gmail = if labels_over_imap {
        let folders = s.store.folders(account)?;
        [FolderRole::All, FolderRole::Spam, FolderRole::Trash]
            .iter()
            .any(|role| {
                !folders
                    .iter()
                    .any(|f| f.role == Some(*role) && !unopened.contains(&f.id))
            })
    } else {
        false
    };
    // These three have every Gmail Message, so a closed label has nothing more to say.
    let all_read = unopened.is_empty() || (labels_over_imap && !partial_gmail);
    let mut removed = false;
    for remote_id in remote_ids.iter().filter(|id| !pending.contains(*id)) {
        let known = if all_read {
            Vec::new()
        } else {
            server_folders(s, account, remote_id)?
        };
        let kept: Vec<FolderId> = known
            .iter()
            .filter(|f| unopened.contains(f))
            .copied()
            .collect();
        if !kept.is_empty() && kept == known {
            continue;
        }
        // Gmail can hide mailboxes from IMAP. A scan of the visible mailboxes can
        // clear those memberships, but cannot prove that the message was deleted.
        let result = if partial_gmail || !kept.is_empty() {
            s.store.set_message_folders(account, remote_id, &kept)
        } else {
            // The server has no answer for it any more, so no sync has to ask (`recheck`).
            if asked.contains(remote_id) {
                s.queue.observed(account, remote_id, None)?;
            }
            s.store.delete_message(account, remote_id)
        };
        match result {
            Ok(()) => removed = true,
            Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests;
