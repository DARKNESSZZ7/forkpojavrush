//! The Outbox lane of one Account: a task beside the mail loop (`account.rs`) that sends the
//! Messages that are due, oldest first, one at a time (`sending.rs`). It takes no
//! gate of the mail, so a send waits for no sync page, no queued job and no draft, and it goes on
//! while the mail service fails or is blocked. It has its own back-off: neither loop waits for
//! the other's errors.
//!
//! This task is the only caller of [`Worker::send_due`], and an Account has one of it: that is
//! what keeps a Message from leaving two times, without a lock. A new lane waits until the one
//! before it is gone (`Engine::start`).
//!
//! What must follow a send (the Sent copy, the answered flag, the end of the draft) are jobs of
//! the mail loop: the send queues them and wakes that loop. A Message that may leave only after
//! a sync asks the mail loop for one, whose end wakes the lane.

use hyperbox_core::contract::{Error, Result};
use tokio::time::Instant;

use crate::account::{MAX_SLEEP, Worker};
use crate::clock::Backoff;
use crate::{AccountState, Service};

impl Worker {
    /// Sends the Outbox until the task is stopped. Between two looks it sleeps until the next
    /// send time, or until `Signals::outbox`.
    pub(crate) async fn run_outbox(&self) {
        let mut backoff = Backoff::default();
        let mut offline = false;
        loop {
            let deadline = match self.send_due().await {
                Ok(()) => {
                    backoff.reset();
                    offline = false;
                    self.report_send(None);
                    Some(self.next_send().await)
                }
                // The Message stays queued. Only the person can help, so no timed try: a server
                // can lock an account after some refused passwords.
                Err(Error::Auth(reason)) => {
                    log::info!("account {}: sign-in needed: {reason}", self.account.0);
                    self.report_send(Some(AccountState::SignInNeeded));
                    None
                }
                Err(e) => {
                    log::warn!("account {}: outbox: {e}", self.account.0);
                    self.report_send(Some(if e.is_transient() {
                        AccountState::Offline(e.clone())
                    } else {
                        AccountState::Failed(e.clone())
                    }));
                    // The mail looks once now, not at its next poll: when it finds the network
                    // down too, its first sync that works wakes this lane.
                    if matches!(e, Error::Offline(_))
                        && !std::mem::replace(&mut offline, true)
                        && self.state() == Some(AccountState::Idle)
                    {
                        self.signals.wake.notify_one();
                    }
                    let retry_after = match e {
                        Error::Server { retry_after, .. } => retry_after,
                        _ => None,
                    };
                    Some(Instant::now() + backoff.next(retry_after))
                }
            };
            let sleep = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = sleep => {}
                () = self.signals.outbox.notified() => {}
            }
        }
    }

    /// The next send time, at most [`MAX_SLEEP`] away.
    async fn next_send(&self) -> Instant {
        let latest = Instant::now() + MAX_SLEEP;
        match self.next_send_ms().await {
            Ok(Some(ms)) => latest.min(self.clock.instant(ms)),
            Ok(None) => latest,
            Err(e) => {
                log::warn!("account {}: the next send: {e}", self.account.0);
                latest
            }
        }
    }

    /// The send time (ms) of the next Message that may leave; `None` while the submission is
    /// blocked.
    async fn next_send_ms(&self) -> Result<Option<i64>> {
        if self.is_blocked(Service::Submit) {
            return Ok(None);
        }
        let account = self.account;
        let (now, synced) = (self.clock.now_ms(), self.synced.get(account));
        self.db
            .call(move |s| s.queue.next_due_synced(account, now, synced))
            .await
    }
}
