//! A provider's per-account quota, kept on our side so a sync stays under it.
//!
//! A token bucket per account starts at [`Budget::rate`], halves its rate on every quota answer
//! (down to [`Budget::min_rate`]), and adds 10 % after each minute without one (up to the
//! rate), so an account with a lower quota than we planned for still converges. A request that
//! finds too few units waits for them, so parallel requests cannot pass the limit together. The
//! caller gives each request's cost in units from its provider's table.
//!
//! Four lanes share the bucket. A [`Lane::Now`] request (a body the reader waits for) spends at
//! once and waits only for units that are already spent; a [`Lane::Sync`] request spends only
//! when the units are there, so it yields to every `Now` request that comes while it waits (a
//! download ahead of need asks with [`Limiter::try_take`] and never waits); a [`Lane::Bulk`]
//! request (a part of a large change) does the same and leaves a quarter of the burst, so the person's
//! next request does not wait; a [`Lane::Background`] request (an attachment downloaded ahead)
//! spends only when no `Sync` or `Bulk` request waits and half the burst stays in the bucket
//! after it, so it never delays the sync or a person.
//!
//! When `Sync` and `Bulk` requests both wait, the lane that spent less goes first. That counts
//! units, not requests, so each lane gets half of the rate, however large its requests are. A
//! lane that waits alone gets all of it.
//!
//! [`Limiter::throttle`] holds every lane until a time the server named (`Retry-After`): the
//! quota is the account's, so every request of the account waits, not only the one refused.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::{Mutex, Notify};
use tokio::time::Instant;

/// A minute without a quota answer raises the rate again.
const RECOVERY: Duration = Duration::from_secs(60);
const MIN_WAIT: Duration = Duration::from_millis(1);

/// One provider's quota for one account, in the units of its cost table.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    /// Units per second at most.
    pub rate: f64,
    /// Units per second after repeated quota answers.
    pub min_rate: f64,
    /// Units that can be spent at once after a quiet time.
    pub burst: f64,
}

/// Who waits for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// A person: goes before every `Sync` request that waits.
    Now,
    /// The sync, in the background.
    Sync,
    /// A part of a large change: takes turns with the sync.
    Bulk,
    /// Below the sync and large changes: files downloaded ahead so they preview offline (attachments.md).
    Background,
}

pub struct Limiter {
    budget: Budget,
    bucket: Mutex<Bucket>,
    sync: Waiters,
    bulk: Waiters,
    /// A request that waits for its turn looks again: a lane spent units, or a waiter left.
    turn: Notify,
}

/// How many requests of a lane wait.
#[derive(Default)]
struct Waiters(AtomicUsize);

impl Waiters {
    fn any(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }
}

struct Bucket {
    /// Units per second now.
    rate: f64,
    /// Units left; below zero while requests wait for units they already reserved.
    units: f64,
    /// The units that `Sync` spent more than `Bulk`; negative when `Bulk` spent more. At most a
    /// burst, or one larger request, so a lane that was alone for long does not wait long after.
    sync_ahead: f64,
    at: Instant,
    /// The last change of `rate`.
    changed: Instant,
    /// No lane spends before this time.
    held_until: Instant,
}

/// What a request waits for.
enum Wait {
    Time(Duration),
    /// Requests of another lane go first.
    Turn,
}

/// Counts a waiting request while it lives, also when its future is dropped mid-wait.
struct Waiting<'a> {
    waiters: &'a Waiters,
    turn: &'a Notify,
}

impl<'a> Waiting<'a> {
    fn new(waiters: &'a Waiters, turn: &'a Notify) -> Self {
        waiters.0.fetch_add(1, Ordering::SeqCst);
        Self { waiters, turn }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.waiters.0.fetch_sub(1, Ordering::SeqCst);
        self.turn.notify_waiters();
    }
}

impl Limiter {
    pub fn new(budget: Budget) -> Self {
        let now = Instant::now();
        Self {
            budget,
            bucket: Mutex::new(Bucket {
                rate: budget.rate,
                units: budget.burst,
                sync_ahead: 0.0,
                at: now,
                changed: now,
                held_until: now,
            }),
            sync: Waiters::default(),
            bulk: Waiters::default(),
            turn: Notify::new(),
        }
    }

    /// Waits until `units` are free in the lane's rule, then spends them.
    pub async fn take(&self, units: u32, lane: Lane) {
        let cost = f64::from(units);
        let mut waiting = None;
        loop {
            // Before the look, so no change after it is missed.
            let turn = self.turn.notified();
            let wait = {
                let mut bucket = self.bucket.lock().await;
                self.refill(&mut bucket);
                let wait = match held(&bucket) {
                    Some(wait) => Wait::Time(wait),
                    // Spends now, into debt: waits only for the units spent before it.
                    None if lane == Lane::Now => {
                        bucket.units -= cost;
                        if bucket.units >= 0.0 {
                            return;
                        }
                        let wait = Duration::from_secs_f64(-bucket.units / bucket.rate);
                        drop(bucket);
                        tokio::time::sleep(wait).await;
                        // The units are paid. A response from another request may have
                        // installed or extended a hold while this reservation slept.
                        return self.wait_for_hold().await;
                    }
                    None => match self.spend_if_there(&mut bucket, cost, lane) {
                        None => return,
                        Some(wait) => wait,
                    },
                };
                if let Some(waiters) = self.waiters(lane) {
                    waiting.get_or_insert_with(|| Waiting::new(waiters, &self.turn));
                }
                wait
            };
            match wait {
                Wait::Time(wait) => tokio::time::sleep(wait).await,
                Wait::Turn => turn.await,
            }
        }
    }

    /// The waiters of a lane that other lanes wait for.
    fn waiters(&self, lane: Lane) -> Option<&Waiters> {
        match lane {
            Lane::Sync => Some(&self.sync),
            Lane::Bulk => Some(&self.bulk),
            Lane::Now | Lane::Background => None,
        }
    }

    /// Spends `units` of a lane below `Now` only if its rule lets it spend them
    /// now; never waits. A download ahead of need asks this way, so it never holds a body that
    /// a person may open while it waits for units.
    pub async fn try_take(&self, units: u32, lane: Lane) -> bool {
        let mut bucket = self.bucket.lock().await;
        self.refill(&mut bucket);
        held(&bucket).is_none()
            && self
                .spend_if_there(&mut bucket, f64::from(units), lane)
                .is_none()
    }

    /// Spends `units` now, also into debt, and never waits: for a cost known only after the
    /// request went out (the bytes of an IMAP answer). Later requests in every lane wait for
    /// the debt; a `take` of 0 units waits only for it.
    pub async fn spend(&self, units: u32) {
        let mut bucket = self.bucket.lock().await;
        self.refill(&mut bucket);
        bucket.units -= f64::from(units);
    }

    /// The provider answered "quota exceeded": halve the rate and spend nothing that is saved
    /// up.
    pub async fn slow_down(&self) {
        let mut bucket = self.bucket.lock().await;
        bucket.rate = (bucket.rate / 2.0).max(self.budget.min_rate);
        bucket.units = bucket.units.min(0.0);
        bucket.changed = Instant::now();
    }

    /// Waits for the end of a hold. For a request that has its units and waited for something else
    /// since: a hold that came meanwhile counts for it too.
    pub async fn wait_for_hold(&self) {
        while let Some(wait) = {
            let bucket = self.bucket.lock().await;
            held(&bucket)
        } {
            tokio::time::sleep(wait).await;
        }
    }

    /// Holds every lane until `until`. A hold that ends later already stays.
    pub async fn throttle(&self, until: Instant) {
        let mut bucket = self.bucket.lock().await;
        bucket.held_until = bucket.held_until.max(until);
    }

    /// Spends the units if the lane's rule allows it now (None), or says what to wait for.
    fn spend_if_there(&self, bucket: &mut Bucket, cost: f64, lane: Lane) -> Option<Wait> {
        let behind = match lane {
            Lane::Now => false,
            Lane::Sync => self.bulk.any() && bucket.sync_ahead > 0.0,
            Lane::Bulk => self.sync.any() && bucket.sync_ahead <= 0.0,
            Lane::Background => self.sync.any() || self.bulk.any(),
        };
        if behind {
            return Some(Wait::Turn);
        }
        let burst = self.budget.burst;
        let need = match lane {
            // Spends only when the units are there; a cost above the burst needs a full bucket.
            Lane::Sync | Lane::Now => cost.min(burst),
            // Leaves a quarter of the burst for the person's next request. With more, each part of
            // the change waits longer from the start, and the queue then learns its size slowly.
            Lane::Bulk => cost.min(burst * 0.75) + burst / 4.0,
            // Leaves half the burst.
            Lane::Background => cost.min(burst / 2.0) + burst / 2.0,
        };
        if bucket.units < need {
            // At least 1 ms: a wait that rounds to zero would never let time pass.
            let wait = Duration::from_secs_f64((need - bucket.units) / bucket.rate);
            return Some(Wait::Time(wait.max(MIN_WAIT)));
        }
        bucket.units -= cost;
        let most = burst.max(cost);
        match lane {
            Lane::Sync => bucket.sync_ahead = (bucket.sync_ahead + cost).min(most),
            Lane::Bulk => bucket.sync_ahead = (bucket.sync_ahead - cost).max(-most),
            Lane::Now | Lane::Background => return None,
        }
        self.turn.notify_waiters();
        None
    }

    /// Adds the units of the time since the last look, and raises the rate after a quiet
    /// minute.
    fn refill(&self, bucket: &mut Bucket) {
        let now = Instant::now();
        if bucket.rate < self.budget.rate && now.duration_since(bucket.changed) >= RECOVERY {
            bucket.rate = (bucket.rate * 1.1).min(self.budget.rate);
            bucket.changed = now;
        }
        let refill = now.duration_since(bucket.at).as_secs_f64() * bucket.rate;
        bucket.units = (bucket.units + refill).min(self.budget.burst);
        bucket.at = now;
    }

    #[cfg(test)]
    async fn rate(&self) -> f64 {
        self.bucket.lock().await.rate
    }
}

/// The time left in a throttle.
fn held(bucket: &Bucket) -> Option<Duration> {
    let now = Instant::now();
    (bucket.held_until > now).then(|| bucket.held_until - now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    /// Gmail's budget (`hyperbox-gmail` `quota.rs`): 80 % of 6,000 units a minute.
    const RATE: f64 = 80.0;
    const MIN_RATE: f64 = 20.0;
    const BURST: f64 = 100.0;

    fn limiter() -> Limiter {
        Limiter::new(Budget {
            rate: RATE,
            min_rate: MIN_RATE,
            burst: BURST,
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_reserved_now_request_observes_a_later_hold() {
        let limiter = limiter();
        let start = Instant::now();
        let install_hold = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            limiter.throttle(start + Duration::from_secs(30)).await;
        };
        tokio::join!(limiter.take(180, Lane::Now), install_hold);
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn a_hold_that_grows_is_waited_for_to_its_end() {
        let limiter = limiter();
        let start = Instant::now();
        limiter.wait_for_hold().await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        limiter.throttle(start + Duration::from_secs(10)).await;
        let longer = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            limiter.throttle(start + Duration::from_secs(30)).await;
        };
        tokio::join!(limiter.wait_for_hold(), longer);
        assert_eq!(start.elapsed(), Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn a_first_sync_never_spends_more_than_the_rate() {
        let limiter = limiter();
        let start = Instant::now();
        // Full message gets at full speed, 8 at a time as the first sync asks for them.
        let gets = 400;
        futures_util::stream::iter(0..gets)
            .for_each_concurrent(8, |_| limiter.take(60, Lane::Sync))
            .await;
        let spent = f64::from(gets * 60);
        let seconds = start.elapsed().as_secs_f64();
        // 15,000 units need (15,000 - burst) / rate seconds; Gmail allows 250 units per second.
        assert!(seconds >= (spent - BURST) / RATE - 0.01, "{seconds} s");
        assert!(
            spent / seconds <= 250.0,
            "{} units per second",
            spent / seconds
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_goes_at_once_after_a_quiet_time() {
        let limiter = limiter();
        let start = Instant::now();
        for _ in 0..20 {
            limiter.take(5, Lane::Sync).await;
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_for_a_person_goes_before_the_sync_that_waits() {
        let limiter = limiter();
        let start = Instant::now();
        // The burst is spent: eight metadata gets wait for 160 units (2 s at the full rate).
        limiter.take(100, Lane::Sync).await;
        let sync = futures_util::stream::iter(0..8)
            .for_each_concurrent(8, |_| limiter.take(20, Lane::Sync));
        let body = async {
            // The reader opens a thread while the sync waits.
            tokio::time::sleep(Duration::from_millis(10)).await;
            limiter.take(60, Lane::Now).await;
            start.elapsed()
        };
        let (_, waited) = tokio::join!(sync, body);
        // 60 units at 80 per second after the 10 ms: not behind the 160 units of the sync.
        assert!(waited <= Duration::from_millis(760), "{waited:?}");
        // And the sync still keeps the rate.
        let spent = 100.0 + 8.0 * 20.0 + 60.0;
        let seconds = start.elapsed().as_secs_f64();
        assert!(seconds >= (spent - BURST) / RATE - 0.01, "{seconds} s");
    }

    #[tokio::test(start_paused = true)]
    async fn a_background_download_waits_behind_the_sync() {
        let limiter = limiter();
        let start = Instant::now();
        // The burst is spent; eight sync gets wait for their units.
        limiter.take(100, Lane::Sync).await;
        let sync = async {
            futures_util::stream::iter(0..8)
                .for_each_concurrent(8, |_| limiter.take(20, Lane::Sync))
                .await;
            start.elapsed()
        };
        let background = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            limiter.take(20, Lane::Background).await;
            start.elapsed()
        };
        let (synced, fetched) = tokio::join!(sync, background);
        assert!(fetched > synced, "background {fetched:?}, sync {synced:?}");
        // And it waited until half the burst was there again.
        assert!(
            fetched >= synced + Duration::from_millis(600),
            "{fetched:?}"
        );
    }

    /// Requests of `cost` units in `lane`, four at a time, as long as this is polled.
    async fn keep_asking(limiter: &Limiter, lane: Lane, cost: u32, spent: &AtomicUsize) {
        futures_util::stream::repeat(())
            .for_each_concurrent(4, |()| async {
                limiter.take(cost, lane).await;
                spent.fetch_add(cost as usize, Ordering::SeqCst);
                // The request itself.
                tokio::time::sleep(Duration::from_millis(100)).await;
            })
            .await;
    }

    /// The units per second that a sync and a large change get in ten minutes.
    async fn share(sync: Option<u32>, bulk: Option<u32>) -> (f64, f64) {
        let limiter = limiter();
        let spent = [AtomicUsize::new(0), AtomicUsize::new(0)];
        let time = Duration::from_secs(600);
        let ask = |lane, cost: Option<u32>, spent| {
            let limiter = &limiter;
            async move {
                match cost {
                    Some(cost) => keep_asking(limiter, lane, cost, spent).await,
                    None => std::future::pending().await,
                }
            }
        };
        let both = async {
            tokio::join!(
                ask(Lane::Sync, sync, &spent[0]),
                ask(Lane::Bulk, bulk, &spent[1])
            )
        };
        let _ = tokio::time::timeout(time, both).await;
        let [sync, bulk] = spent.map(|units| units.into_inner() as f64 / time.as_secs_f64());
        (sync, bulk)
    }

    #[tokio::test(start_paused = true)]
    async fn a_sync_and_a_large_change_each_get_half_of_the_units() {
        // Equal requests, large against small in both ways, and one above the burst.
        for (sync, bulk) in [(50, 50), (5, 50), (60, 5), (20, 180), (180, 20)] {
            let (synced, changed) = share(Some(sync), Some(bulk)).await;
            for rate in [synced, changed] {
                assert!(
                    (rate - RATE / 2.0).abs() <= RATE * 0.03,
                    "{sync} and {bulk} units a request: {synced} and {changed} units a second"
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_sync_or_a_large_change_alone_gets_the_full_rate() {
        for cost in [5, 50] {
            let (synced, _) = share(Some(cost), None).await;
            let (_, changed) = share(None, Some(cost)).await;
            for rate in [synced, changed] {
                assert!(rate >= RATE * 0.97, "{cost} units a request: {rate}");
            }
        }
    }

    /// Hours of a large change alone do not give the sync hours alone after it.
    #[tokio::test(start_paused = true)]
    async fn a_lane_that_was_alone_waits_for_one_burst_at_most() {
        let limiter = limiter();
        for _ in 0..100 {
            limiter.take(50, Lane::Bulk).await;
        }
        let spent = AtomicUsize::new(0);
        let start = Instant::now();
        let change = async {
            limiter.take(50, Lane::Bulk).await;
            start.elapsed()
        };
        let waited = tokio::select! {
            () = keep_asking(&limiter, Lane::Sync, 20, &spent) => unreachable!(),
            waited = change => waited,
        };
        assert!(spent.into_inner() >= 80, "the sync goes first");
        assert!(waited <= Duration::from_secs(4), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_for_a_person_does_not_wait_during_and_after_a_large_change() {
        let limiter = limiter();
        let spent = AtomicUsize::new(0);
        let click = async {
            let mut longest = Duration::ZERO;
            for _ in 0..20 {
                tokio::time::sleep(Duration::from_millis(1730)).await;
                let asked = Instant::now();
                limiter.take(20, Lane::Now).await;
                longest = longest.max(asked.elapsed());
            }
            longest
        };
        let waited = tokio::select! {
            () = keep_asking(&limiter, Lane::Bulk, 50, &spent) => unreachable!(),
            waited = click => waited,
        };
        assert_eq!(waited, Duration::ZERO);
    }

    /// A request that is dropped while it has its turn lets the other lane go.
    #[tokio::test(start_paused = true)]
    async fn a_dropped_request_gives_its_turn_back() {
        let limiter = limiter();
        limiter.take(100, Lane::Bulk).await;
        let start = Instant::now();
        let sync = tokio::time::timeout(Duration::from_millis(100), limiter.take(100, Lane::Sync));
        let change = tokio::time::timeout(Duration::from_secs(10), limiter.take(5, Lane::Bulk));
        let (dropped, changed) = tokio::join!(sync, change);
        assert!(dropped.is_err());
        assert!(changed.is_ok(), "the large change waits for nobody");
        assert!(start.elapsed() <= Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_background_download_waits_behind_a_large_change() {
        let limiter = limiter();
        let spent = AtomicUsize::new(0);
        let change = keep_asking(&limiter, Lane::Bulk, 5, &spent);
        let download = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            limiter.take(5, Lane::Background).await;
        };
        tokio::select! {
            () = change => unreachable!(),
            () = download => panic!("the large change still waits"),
            () = tokio::time::sleep(Duration::from_secs(60)) => {}
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_quota_answer_halves_the_rate_and_a_quiet_minute_raises_it() {
        let limiter = limiter();
        limiter.slow_down().await;
        assert_eq!(limiter.rate().await, RATE / 2.0);
        for _ in 0..4 {
            limiter.slow_down().await;
        }
        assert_eq!(limiter.rate().await, MIN_RATE);
        tokio::time::advance(RECOVERY).await;
        limiter.take(1, Lane::Sync).await;
        assert!((limiter.rate().await - MIN_RATE * 1.1).abs() < 1e-9);
    }

    #[tokio::test(start_paused = true)]
    async fn a_try_never_waits_and_gives_way_to_the_sync() {
        let limiter = limiter();
        // A first sync: 8 metadata gets at a time keep the bucket near empty for about 25 s.
        let sync = futures_util::stream::iter(0..100)
            .for_each_concurrent(8, |_| limiter.take(20, Lane::Sync));
        let ahead = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let asked = Instant::now();
            let got = limiter.try_take(60, Lane::Sync).await;
            (got, asked.elapsed())
        };
        let ((), (got, waited)) = tokio::join!(sync, ahead);
        assert!(
            !got,
            "60 units are not there while the sync spends every 20"
        );
        assert_eq!(waited, Duration::ZERO);
        // After the sync the units are there again.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(limiter.try_take(60, Lane::Sync).await);
    }

    /// Bytes counted after the answer: the next request of every lane waits until the debt
    /// is paid at the rate.
    #[tokio::test(start_paused = true)]
    async fn a_spent_debt_holds_the_next_request_of_every_lane() {
        let limiter = limiter();
        let start = Instant::now();
        limiter.spend(BURST as u32 + 160).await;
        assert_eq!(start.elapsed(), Duration::ZERO, "spend never waits");
        assert!(!limiter.try_take(0, Lane::Sync).await);
        limiter.take(0, Lane::Now).await;
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        limiter.spend(80).await;
        limiter.take(0, Lane::Sync).await;
        assert_eq!(start.elapsed(), Duration::from_secs(3));
    }

    /// A 429 with `Retry-After: 30` on one request: the account's next requests in every lane
    /// wait those 30 s, with a full bucket, and a download ahead of need is refused meanwhile.
    #[tokio::test(start_paused = true)]
    async fn a_429_with_retry_after_holds_every_lane_for_that_long() {
        let limiter = limiter();
        let start = Instant::now();
        let retry_after = Duration::from_secs(30);
        limiter.throttle(start + retry_after).await;
        // A shorter hold that comes later does not end the first one early.
        limiter.throttle(start + Duration::from_secs(5)).await;
        assert!(!limiter.try_take(1, Lane::Sync).await);
        let limiter = &limiter;
        let lane = |lane| async move {
            limiter.take(1, lane).await;
            start.elapsed()
        };
        let (now, sync, bulk, background) = tokio::join!(
            lane(Lane::Now),
            lane(Lane::Sync),
            lane(Lane::Bulk),
            lane(Lane::Background)
        );
        for (name, waited) in [
            ("now", now),
            ("sync", sync),
            ("bulk", bulk),
            ("background", background),
        ] {
            assert!(waited >= retry_after, "{name} went after {waited:?}");
            assert!(
                waited < retry_after + Duration::from_secs(1),
                "{name}: {waited:?}"
            );
        }
        assert!(limiter.try_take(1, Lane::Sync).await);
    }
}
