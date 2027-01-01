//! The lane of the changes of one Account: a task beside the mail loop (`account.rs`) that sends
//! the queue while that loop reads the server, for a source where the two can run together
//! ([`Worker::two_lanes`]). For any other source it does nothing, and the mail loop sends the queue
//! between its pages.
//!
//! Each lane does one thing at a time: this one a slice of the queue under `Signals::changes`, the
//! other one a read under `Signals::reads`. What keeps an answer of the one from undoing the other
//! is in `finished.rs`, and docs/adr/0033 goes through each case.
//!
//! It has its own back-off, as the Outbox (`outbox_lane.rs`). Only what a person must help with
//! stops both lanes ([`Worker::person_must_help`]).

use std::sync::atomic::Ordering;

use hyperbox_core::contract::{Error, Result};
use tokio::time::Instant;

use crate::account::{Batch, MAX_SLEEP, Worker};
use crate::clock::Backoff;
use crate::{AccountState, Service};

impl Worker {
    /// Sends the queue until the task is stopped.
    pub(crate) async fn run_changes(&self) {
        let mut source = self.capabilities.subscribe();
        let mut backoff = Backoff::default();
        let mut failed = false;
        let mut batch = Batch::default();
        loop {
            while !self.two_lanes() {
                if source.changed().await.is_err() {
                    return;
                }
            }
            while self.person_must_help() {
                self.signals.kick_changes.notified().await;
            }
            self.jobs_wait_for_sync.store(false, Ordering::SeqCst);
            let sent = self.slice_of_changes(&mut batch).await;
            self.signals
                .changing
                .store(matches!(sent, Ok(true)), Ordering::SeqCst);
            if let Ok(true) = sent {
                backoff.reset();
                failed = false;
                self.report_changes(None);
                continue;
            }
            batch = Batch::default();
            let deadline = match sent {
                Ok(_) => {
                    backoff.reset();
                    failed = false;
                    self.report_changes(None);
                    if self.jobs_ask_for_sync.swap(false, Ordering::SeqCst) {
                        self.signals.wake.notify_one();
                    }
                    self.next_send_of_changes().await
                }
                Err(e @ Error::Blocked { .. }) => {
                    self.block(Service::Mail, &e);
                    self.report_changes(None);
                    // The mail loop says it, and waits too.
                    self.signals.wake.notify_one();
                    continue;
                }
                Err(Error::Auth(reason)) => {
                    log::info!("account {}: sign-in needed: {reason}", self.account.0);
                    self.report_changes(Some(AccountState::SignInNeeded));
                    self.signals.wake.notify_one();
                    continue;
                }
                Err(e) => {
                    log::warn!("account {}: actions: {e}", self.account.0);
                    let first = !std::mem::replace(&mut failed, true);
                    self.wait_after_error(e, first, &mut backoff).await;
                    continue;
                }
            };
            tokio::select! {
                () = tokio::time::sleep_until(deadline) => {}
                () = self.signals.kick_changes.notified() => {}
            }
        }
    }

    /// Waits for the next try. The person sees the error, unless it does not count
    /// (`Worker::end_group`): then the last sync failed, and the mail loop says why. A good sync
    /// after a failure ends the wait, and so does a new change. `first`: the last try worked.
    async fn wait_after_error(&self, error: Error, first: bool, backoff: &mut Backoff) {
        // A change that came while this try failed is no reason for the next one.
        let kicked = self.signals.kick_changes.notified();
        tokio::pin!(kicked);
        if kicked.as_mut().enable() {
            kicked.set(self.signals.kick_changes.notified());
        }
        // The mail looks once now, not at its next poll.
        let look = || {
            if self.state() == Some(AccountState::Idle) {
                self.signals.wake.notify_one();
            }
        };
        if !error.is_transient() {
            // Perhaps the keyring is locked: only the mail loop asks for it, once in a round, and a
            // good sync says that it is open.
            self.jobs_wait_for_keyring.store(true, Ordering::SeqCst);
            self.report_changes(Some(AccountState::Failed(error)));
            if first {
                look();
            }
            while tokio::time::timeout(self.poll, kicked.as_mut())
                .await
                .is_err()
            {
                look();
            }
            return;
        }
        if !self.jobs_wait_for_sync.load(Ordering::SeqCst) {
            self.report_changes(Some(AccountState::Offline(error.clone())));
        }
        if first && matches!(error, Error::Offline(_)) {
            look();
        }
        let retry_after = match error {
            Error::Server { retry_after, .. } => retry_after,
            _ => None,
        };
        let _ = tokio::time::timeout(backoff.next(retry_after), kicked).await;
    }

    async fn next_send_of_changes(&self) -> Instant {
        let latest = Instant::now() + MAX_SLEEP;
        let next: Result<Option<i64>> = self.next_change().await;
        match next {
            Ok(Some(ms)) => latest.min(self.clock.instant(ms)),
            Ok(None) => latest,
            Err(e) => {
                log::warn!("account {}: the next actions: {e}", self.account.0);
                latest
            }
        }
    }
}
