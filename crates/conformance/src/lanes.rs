//! Two lanes of one Account, reads and changes: [`Watched`] shows which of them asked the server
//! at the same time, and [`History`] makes the scripted server answer a sync as Gmail, Outlook and
//! JMAP do, with answers that are old when they arrive.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyperbox_core::contract::model::Flags;
use hyperbox_core::contract::source::{
    Action, Applied, Change, Changes, DraftMirror, MailCapabilities, MailSource, Priority,
    Progress, RemoteFolder, SearchPage, StoredMessages, SyncCursor,
};
use hyperbox_core::contract::{BoxFuture, Error, Result};
use tokio::time::Instant;

use crate::mail::Remote;

/// Who asked: [`Lane::Read`] pages and lists, [`Lane::Change`] what alters the mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Read,
    Change,
}

/// One call, until its answer came or nobody waited for it any more.
#[derive(Debug, Clone, Copy)]
pub struct Span {
    pub lane: Lane,
    pub from: Instant,
    pub to: Option<Instant>,
}

/// A source that notes when its calls begin and end.
pub struct Watched {
    source: Arc<dyn MailSource>,
    spans: Mutex<Vec<Span>>,
}

struct Running<'a>(&'a Watched, usize);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.spans.lock().unwrap()[self.1].to = Some(Instant::now());
    }
}

impl Watched {
    pub fn new(source: Arc<dyn MailSource>) -> Arc<Self> {
        Arc::new(Self {
            source,
            spans: Mutex::default(),
        })
    }

    fn start(&self, lane: Lane) -> Running<'_> {
        let mut spans = self.spans.lock().unwrap();
        spans.push(Span {
            lane,
            from: Instant::now(),
            to: None,
        });
        Running(self, spans.len() - 1)
    }

    pub fn spans(&self) -> Vec<Span> {
        self.spans.lock().unwrap().clone()
    }

    /// The most calls of `lane` at the same time.
    pub fn most(&self, lane: Lane) -> usize {
        let spans = self.spans();
        let spans: Vec<_> = spans.iter().filter(|s| s.lane == lane).collect();
        let at = |t: Instant| spans.iter().filter(|s| is_on(s, t)).count();
        spans.iter().map(|s| at(s.from)).max().unwrap_or(0)
    }

    /// How long a read and a change were at the server together.
    pub fn together(&self) -> Duration {
        let now = Instant::now();
        let spans = self.spans();
        let of = |lane| spans.iter().filter(move |s: &&Span| s.lane == lane);
        let both = of(Lane::Read).flat_map(|r| {
            of(Lane::Change).map(move |c| {
                let end = r.to.unwrap_or(now).min(c.to.unwrap_or(now));
                end.saturating_duration_since(r.from.max(c.from))
            })
        });
        both.sum()
    }
}

fn is_on(span: &Span, t: Instant) -> bool {
    span.from <= t && span.to.is_none_or(|to| t < to)
}

impl MailSource for Watched {
    fn connect(&self) -> BoxFuture<'_, Result<MailCapabilities>> {
        self.source.connect()
    }

    fn folders(&self) -> BoxFuture<'_, Result<Vec<RemoteFolder>>> {
        self.source.folders()
    }

    fn sync<'a>(
        &'a self,
        since: Option<&'a SyncCursor>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Changes>> {
        Box::pin(async move {
            let _running = self.start(Lane::Read);
            self.source.sync(since, limit).await
        })
    }

    fn search<'a>(
        &'a self,
        query: &'a hyperbox_core::contract::query::Query,
        limit: usize,
        account_cursor: Option<&'a SyncCursor>,
        stored: &'a dyn StoredMessages,
    ) -> BoxFuture<'a, Result<SearchPage>> {
        self.source.search(query, limit, account_cursor, stored)
    }

    fn folder_page<'a>(
        &'a self,
        folder: &'a str,
        from: Option<&'a SyncCursor>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Changes>> {
        Box::pin(async move {
            let _running = self.start(Lane::Read);
            self.source.folder_page(folder, from, limit).await
        })
    }

    fn folder_page_with_state<'a>(
        &'a self,
        folder: &'a str,
        from: Option<&'a SyncCursor>,
        limit: usize,
        account_cursor: Option<&'a SyncCursor>,
    ) -> BoxFuture<'a, Result<(Changes, Option<SyncCursor>)>> {
        Box::pin(async move {
            let _running = self.start(Lane::Read);
            let page = self
                .source
                .folder_page_with_state(folder, from, limit, account_cursor);
            page.await
        })
    }

    fn folder_page_cached<'a>(
        &'a self,
        folder: &'a str,
        from: Option<&'a SyncCursor>,
        limit: usize,
        account_cursor: Option<&'a SyncCursor>,
        stored: &'a dyn StoredMessages,
    ) -> BoxFuture<'a, Result<(Changes, Option<SyncCursor>)>> {
        Box::pin(async move {
            let _running = self.start(Lane::Read);
            let page = self
                .source
                .folder_page_cached(folder, from, limit, account_cursor, stored);
            page.await
        })
    }

    fn recheck_members<'a>(&'a self, ids: &'a [String]) -> BoxFuture<'a, Result<Vec<Change>>> {
        Box::pin(async move {
            let _running = self.start(Lane::Read);
            self.source.recheck_members(ids).await
        })
    }

    fn recheck_actions<'a>(&'a self, ids: &'a [String]) -> BoxFuture<'a, Result<Vec<Change>>> {
        Box::pin(async move {
            let _running = self.start(Lane::Read);
            self.source.recheck_actions(ids).await
        })
    }

    fn watch<'a>(
        &'a self,
        folders: &'a [String],
        changed: &'a (dyn Fn(&str) + Send + Sync),
    ) -> BoxFuture<'a, Result<()>> {
        self.source.watch(folders, changed)
    }

    fn refresh(&self) {
        self.source.refresh();
    }

    fn attachment<'a>(
        &'a self,
        remote_id: &'a str,
        part: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        self.source.attachment(remote_id, part)
    }

    fn fetch_attachment<'a>(
        &'a self,
        remote_id: &'a str,
        part: &'a str,
        priority: Priority,
        progress: &'a Progress,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        self.source
            .fetch_attachment(remote_id, part, priority, progress)
    }

    fn body<'a>(&'a self, remote_id: &'a str) -> BoxFuture<'a, Result<Vec<u8>>> {
        self.source.body(remote_id)
    }

    fn prefetch_body<'a>(&'a self, remote_id: &'a str) -> BoxFuture<'a, Result<Vec<u8>>> {
        self.source.prefetch_body(remote_id)
    }

    fn try_prefetch_body<'a>(
        &'a self,
        remote_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>>> {
        self.source.try_prefetch_body(remote_id)
    }

    fn sync_total(&self) -> BoxFuture<'_, Result<Option<u64>>> {
        self.source.sync_total()
    }

    fn sync_window(&self) -> Option<u32> {
        self.source.sync_window()
    }

    fn older<'a>(
        &'a self,
        from: Option<&'a SyncCursor>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Changes>> {
        Box::pin(async move {
            let _running = self.start(Lane::Read);
            self.source.older(from, limit).await
        })
    }

    fn folder_ids<'a>(
        &'a self,
        folder: &'a str,
        unread_only: bool,
    ) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            let _running = self.start(Lane::Read);
            self.source.folder_ids(folder, unread_only).await
        })
    }

    fn set_hidden<'a>(&'a self, folder: &'a str, hidden: bool) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let _running = self.start(Lane::Change);
            self.source.set_hidden(folder, hidden).await
        })
    }

    fn create_folder<'a>(
        &'a self,
        parent: Option<&'a str>,
        name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteFolder>> {
        self.source.create_folder(parent, name)
    }

    fn rename_folder<'a>(
        &'a self,
        folder: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteFolder>> {
        self.source.rename_folder(folder, name)
    }

    fn move_folder<'a>(
        &'a self,
        folder: &'a str,
        parent: Option<&'a str>,
    ) -> BoxFuture<'a, Result<RemoteFolder>> {
        Box::pin(async move {
            let _running = self.start(Lane::Change);
            self.source.move_folder(folder, parent).await
        })
    }

    fn apply<'a>(&'a self, action: &'a Action) -> BoxFuture<'a, Result<Applied>> {
        Box::pin(async move {
            let _running = self.start(Lane::Change);
            self.source.apply(action).await
        })
    }

    fn apply_all<'a>(
        &'a self,
        actions: &'a [Action],
        priority: Priority,
    ) -> BoxFuture<'a, Vec<Result<Applied>>> {
        Box::pin(async move {
            let _running = self.start(Lane::Change);
            self.source.apply_all(actions, priority).await
        })
    }

    fn append<'a>(
        &'a self,
        folder: &'a str,
        raw: &'a [u8],
        flags: Flags,
    ) -> BoxFuture<'a, Result<()>> {
        self.source.append(folder, raw, flags)
    }

    fn mirror_draft<'a>(
        &'a self,
        draft: &'a DraftMirror,
        raw: Option<&'a [u8]>,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        self.source.mirror_draft(draft, raw)
    }
}

/// The changes of a scripted server in order: a sync gets the ones after its cursor, in pages. A
/// sync without a cursor, or after an expired one, reads the whole mailbox by id.
pub struct History {
    /// The Message, and if it was new.
    log: Vec<(String, bool)>,
    /// The mailbox at the end of `log`.
    seen: BTreeMap<String, Remote>,
    page: usize,
    /// The next sync with a cursor fails with `CursorExpired`.
    pub expired: bool,
    /// The milliseconds of a request to the server, and of its answer back.
    way: Range<u64>,
    rng: fastrand::Rng,
}

impl History {
    /// What is at the server now is no change: every cursor of another kind is from now.
    pub fn new(server: &BTreeMap<String, Remote>, page: usize, way: Range<u64>, seed: u64) -> Self {
        Self {
            log: Vec::new(),
            seen: server.clone(),
            page,
            expired: false,
            way,
            rng: fastrand::Rng::with_seed(seed),
        }
    }

    pub(crate) fn way(&mut self) -> Duration {
        Duration::from_millis(self.rng.u64(self.way.clone()))
    }

    /// What changed at the server since the last note. Called before each change too: a real server
    /// logs one that a later one takes back.
    pub(crate) fn note(&mut self, server: &BTreeMap<String, Remote>) {
        let ids: BTreeSet<&String> = self.seen.keys().chain(server.keys()).collect();
        let changed = ids.into_iter().filter_map(|id| {
            let (old, now) = (self.seen.get(id), server.get(id));
            (old != now).then(|| (id.clone(), old.is_none()))
        });
        self.log.extend(changed.collect::<Vec<_>>());
        self.seen.clone_from(server);
    }

    /// The page after `since`, with each Message as it is now.
    pub(crate) fn answer(
        &mut self,
        server: &BTreeMap<String, Remote>,
        since: Option<&SyncCursor>,
    ) -> Result<Changes> {
        self.note(server);
        let parts: Vec<&str> = since.map_or(Vec::new(), |c| c.0.splitn(3, '/').collect());
        let page = |changes, cursor, more| Changes {
            changes,
            cursor: SyncCursor(cursor),
            more,
            unopened: Vec::new(),
        };
        if let Some(("scan", rest)) = parts.split_first().map(|(kind, rest)| (*kind, rest)) {
            return Ok(self.scan(server, rest[0], rest[1]));
        }
        if since.is_none() {
            let start = self.log.len().to_string();
            return Ok(self.scan(server, &start, ""));
        }
        if std::mem::take(&mut self.expired) {
            return Err(Error::CursorExpired("too old".into()));
        }
        let from: usize = match parts[..] {
            ["history", at] => at.parse().unwrap(),
            _ => 0,
        };
        let to = self.log.len().min(from + self.page);
        let mut changes = Vec::new();
        let mut done = BTreeSet::new();
        for (id, _) in &self.log[from..to] {
            if !done.insert(id) {
                continue;
            }
            let new = self.log[from..to].iter().any(|(i, new)| i == id && *new);
            match server.get(id) {
                None => changes.push(Change::Deleted {
                    remote_id: id.clone(),
                }),
                Some(m) if new => changes.push(m.as_new(id)),
                Some(m) => changes.extend([
                    Change::Folders {
                        remote_id: id.clone(),
                        folders: m.folders.clone(),
                    },
                    Change::Flags {
                        remote_id: id.clone(),
                        flags: m.flags,
                    },
                ]),
            }
        }
        let more = to < self.log.len();
        Ok(page(changes, format!("history/{to}"), more))
    }

    fn scan(&self, server: &BTreeMap<String, Remote>, start: &str, after: &str) -> Changes {
        let left: Vec<_> = (server.iter())
            .filter(|(id, _)| id.as_str() > after)
            .collect();
        let part = &left[..left.len().min(self.page)];
        let more = part.len() < left.len();
        let cursor = match part.last() {
            Some((last, _)) if more => format!("scan/{start}/{last}"),
            _ => format!("history/{start}"),
        };
        Changes {
            changes: part.iter().map(|(id, m)| m.as_new(id)).collect(),
            cursor: SyncCursor(cursor),
            more,
            unopened: Vec::new(),
        }
    }
}
