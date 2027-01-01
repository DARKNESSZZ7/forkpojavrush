//! The store and the queue file behind one mutex, used only from tokio's blocking threads.
//! `Store` is `Send` but not `Sync`: the mutex is the one way in, so no two threads use it at
//! once, and the async threads never wait on SQLite.

use std::sync::{Arc, Mutex, PoisonError};

use hyperbox_core::contract::store::Store;
use hyperbox_core::contract::{Error, Result};
use tokio::sync::{OwnedRwLockReadGuard, RwLock};

use crate::queue::Queue;

pub struct State {
    pub store: Box<dyn Store>,
    pub queue: Queue,
}

/// Keeps [`Db::settle`] and [`Db::close`] waiting ([`Db::hold`]).
pub(crate) type Hold = OwnedRwLockReadGuard<bool>;

type Events = tokio::sync::broadcast::Sender<crate::Event>;

#[derive(Clone)]
pub struct Db {
    state: Arc<Mutex<State>>,
    pub(crate) events: Events,
    /// Each call holds a read guard until its blocking work ends, also when the task that
    /// started it was stopped. A writer therefore waits for every call in flight. `false`
    /// after [`Db::close`].
    open: Arc<RwLock<bool>>,
}

impl Db {
    pub fn new(store: Box<dyn Store>, queue: Queue) -> Self {
        Self {
            events: tokio::sync::broadcast::channel(crate::EVENT_BUFFER).0,
            state: Arc::new(Mutex::new(State { store, queue })),
            open: Arc::new(RwLock::new(true)),
        }
    }

    /// Runs `f` on a blocking thread with the store and the queue.
    pub async fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut State) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        self.call_held(None, f).await
    }

    /// Reads the store. The jobs of a large change can still wait for their slice
    /// ([`Db::publish_edits`]), because the store has the change already.
    pub async fn read<R: Send + 'static>(
        &self,
        f: impl FnOnce(&dyn Store) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        self.run(None, false, move |s| f(s.store.as_ref())).await
    }

    /// [`Db::read`] with the queue, as far as its jobs are published.
    pub async fn read_both<R: Send + 'static>(
        &self,
        f: impl FnOnce(&State) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        self.run(None, false, move |s| f(s)).await
    }

    /// Publishes the jobs of a large change in slices, so that a short call gets the lock between
    /// them. A call that needs the queue publishes the rest first ([`Queue::recover_edit`]).
    pub async fn publish_edits(&self) -> Result<()> {
        const SLICE: usize = 1000;
        while self
            .run(None, false, |s| s.queue.publish_edits(SLICE))
            .await?
        {}
        Ok(())
    }

    /// A place in the line for a [`Db::call_held`] that starts later: whoever waits for the
    /// calls in flight waits for that one too. `None` when someone waits already.
    pub(crate) fn hold(&self) -> Option<Hold> {
        Arc::clone(&self.open).try_read_owned().ok()
    }

    /// [`Db::call`] in the place that `hold` keeps.
    pub(crate) async fn call_held<R: Send + 'static>(
        &self,
        hold: Option<Hold>,
        f: impl FnOnce(&mut State) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        self.run(hold, true, f).await
    }

    /// Runs `f` also when an earlier change cannot be finished now (a full disk). It only notes
    /// something in memory.
    pub(crate) async fn note(&self, f: impl FnOnce(&mut State) + Send + 'static) -> Result<()> {
        self.locked(None, move |state, _| {
            f(state);
            Ok(())
        })
        .await
    }

    /// `queued`: `f` needs every job in the queue.
    async fn run<R: Send + 'static>(
        &self,
        hold: Option<Hold>,
        queued: bool,
        f: impl FnOnce(&mut State) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        self.locked(hold, move |state, events| {
            let State { store, queue } = &mut *state;
            if queued || !queue.store_is_whole() {
                // First: what the next two finish has the new ids.
                for event in queue.recover_renames(store.as_mut())? {
                    let _ = events.send(event);
                }
                let mut changed = queue.recover_edit(store.as_mut())?;
                changed.extend(queue.recover_deletes(store.as_mut())?);
                for account in changed {
                    let _ = events.send(crate::Event::ThreadsChanged { account });
                }
            }
            f(state)
        })
        .await
    }

    async fn locked<R: Send + 'static>(
        &self,
        hold: Option<Hold>,
        f: impl FnOnce(&mut State, &Events) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let open = match hold {
            Some(open) => open,
            None => Arc::clone(&self.open).read_owned().await,
        };
        if !*open {
            return Err(Error::Invalid("The sync engine is shut down.".into()));
        }
        let state = Arc::clone(&self.state);
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let _open = open;
            // A panic in an earlier call rolled its SQLite transaction back: the data is whole.
            let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
            f(&mut state, &events)
        })
        .await
        .map_err(|e| Error::Storage(format!("a store task stopped: {e}")))?
    }

    /// Waits until every call in flight has ended.
    pub async fn settle(&self) {
        drop(self.open.write().await);
    }

    /// Waits until every call in flight has ended, then refuses new calls.
    pub async fn close(&self) {
        *self.open.write().await = false;
    }
}
