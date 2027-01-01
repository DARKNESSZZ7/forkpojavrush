//! How many equal changes go to the server in one call (`MailSource::apply_all`). The queue does
//! not know if a source sends one request for a group or one for each Message: 1,000 single
//! requests would hold up a Folder that opens for minutes. So it learns from each group.

use std::time::Duration;

/// The most in the second group. The first one is a single change: an IMAP move can need a second.
const SECOND: usize = 5;
pub(crate) const LARGEST: usize = 1000;
/// A full group in less than this time makes the next one larger ([`GROWTH`]).
const FAST: Duration = Duration::from_millis(500);
/// A group that takes longer than this makes the next one half as large, unless a smaller group
/// saves no time.
const SLOW: Duration = Duration::from_secs(1);
const GROWTH: usize = 4;
/// After so many full groups that are neither fast nor slow, the size grows too: this shows if the
/// time is for each change. Once only, because a stop in the middle of a large group of single
/// requests repeats more of them.
const STEADY: u32 = 8;
/// A group that takes so many times longer shows that something changed.
const JUMP: u32 = 4;

/// The size of the next group of an Account, in memory only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pace {
    size: usize,
    /// No group told anything yet.
    new: bool,
    /// The time that one change of the last full group needed, with its place in the queue file.
    each: Duration,
    /// The changes and the server's time of the last full group that the slice did not cut short.
    last: Option<(usize, Duration)>,
    /// The server's time is for the request, not for each change: a wait for a quota, for example.
    /// A smaller group saves no time then.
    fixed: bool,
    /// The full groups that were neither fast nor slow.
    steady: u32,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            size: 1,
            new: true,
            each: Duration::ZERO,
            last: None,
            fixed: false,
            steady: 0,
        }
    }
}

impl Pace {
    /// The most changes for a group that has this time.
    pub fn limit(&self, left: Duration) -> usize {
        if self.each.is_zero() || self.fixed {
            return self.size;
        }
        let fit = left.as_nanos().div_ceil(self.each.as_nanos());
        usize::try_from(fit).unwrap_or(LARGEST).clamp(1, self.size)
    }

    /// A group of `sent` changes, of the `limit` that it could have, ended well after `server` at
    /// the server and `whole` with its end in the queue file. A group with room left, or one that
    /// `failed`, says little, unless it was slow: no connection is a fast answer too.
    pub fn learn(
        &mut self,
        limit: usize,
        sent: usize,
        failed: bool,
        server: Duration,
        whole: Duration,
    ) {
        let slow = server > SLOW;
        if (sent < limit || failed) && !slow {
            return;
        }
        self.fixed = self.is_fixed(sent, server);
        // The rest of a slice can be too short for a group that shows the wait.
        if sent * 2 >= self.size {
            self.last = Some((sent, server));
        }
        self.each = whole / u32::try_from(sent).unwrap_or(1).max(1);
        if std::mem::take(&mut self.new) {
            let fit = FAST.as_nanos() / server.as_nanos().max(1);
            self.size = usize::try_from(fit).unwrap_or(SECOND).clamp(1, SECOND);
        } else if slow && !self.fixed {
            self.size = (self.size / 2).max(1);
        } else if (self.fixed || server < FAST) && sent >= self.size {
            self.size = (self.size * GROWTH).min(LARGEST);
        } else if sent >= self.size {
            self.steady = self.steady.saturating_add(1);
            if self.steady == STEADY {
                self.size = (self.size * GROWTH).min(LARGEST);
            }
        }
    }

    /// Two groups show it, when one has at least twice as many changes and takes about as long. The
    /// time that is left in a slice makes groups of different sizes, so this shows soon.
    fn is_fixed(&self, sent: usize, server: Duration) -> bool {
        let Some((last, time)) = self.last else {
            return false;
        };
        if last >= 2 * sent {
            server * 4 >= time * 3
        } else if sent >= 2 * last {
            time * 4 >= server * 3
        } else {
            self.fixed && server <= time * JUMP
        }
    }

    /// The server failed a group of `sent` changes as a whole.
    pub fn halve(&mut self, sent: usize) {
        self.size = (sent / 2).max(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLICE: Duration = Duration::from_secs(2);

    /// The groups of `slices` slices, when the server needs `request` for each request and
    /// `change` for each change.
    fn groups(request: Duration, change: Duration, slices: usize) -> Vec<Vec<usize>> {
        let mut pace = Pace::default();
        let slice = |_| {
            let mut sizes = Vec::new();
            let mut spent = Duration::ZERO;
            while spent < SLICE && sizes.len() < 20 {
                let limit = pace.limit(SLICE - spent);
                let took = request + change * limit as u32;
                pace.learn(limit, limit, false, took, took);
                spent += took;
                sizes.push(limit);
            }
            sizes
        };
        (0..slices).map(slice).collect()
    }

    #[test]
    fn a_source_with_group_requests_gets_large_groups() {
        let sizes = groups(Duration::from_millis(200), Duration::ZERO, 2).concat();
        assert_eq!(sizes[..6], [1, 2, 8, 32, 128, 512]);
        assert!(sizes[6..].iter().all(|size| *size >= 500), "{sizes:?}");
    }

    #[test]
    fn single_requests_never_fill_more_than_a_slice() {
        for ms in [1, 3, 10, 50, 100, 200, 400, 900, 3000] {
            let change = Duration::from_millis(ms);
            for sizes in groups(Duration::ZERO, change, 20) {
                let took = change * sizes.iter().sum::<usize>() as u32;
                // A change that started ends.
                assert!(took < SLICE + change, "{ms} ms: {sizes:?}");
            }
        }
    }

    /// Like Gmail: some single requests at the same time, or one that waits for `wait`.
    fn quota(changes: usize, wait: Duration) -> Duration {
        let line = Duration::from_millis(150);
        if changes > 10 { line + wait } else { line }
    }

    /// Runs slices, and gives the size and the time of each group.
    fn run(pace: &mut Pace, slices: usize, time: impl Fn(usize) -> Duration) -> Vec<usize> {
        let mut sizes = Vec::new();
        for _ in 0..slices {
            let mut spent = Duration::ZERO;
            while spent < SLICE {
                let limit = pace.limit(SLICE - spent);
                let took = time(limit);
                pace.learn(limit, limit, false, took, took);
                spent += took;
                sizes.push(limit);
            }
        }
        sizes
    }

    #[test]
    fn a_wait_for_the_quota_does_not_keep_groups_small() {
        for ms in [100, 500, 600, 800] {
            let wait = Duration::from_millis(ms);
            let mut pace = Pace::default();
            run(&mut pace, 10, |changes| quota(changes, wait));
            let sizes = run(&mut pace, 10, |changes| quota(changes, wait));
            assert!(
                sizes.iter().all(|size| *size == LARGEST),
                "{ms} ms: {sizes:?}"
            );
        }
    }

    /// After a 429 the source waits twice as long for each request.
    #[test]
    fn groups_stay_large_after_a_quota_error() {
        let mut pace = Pace::default();
        run(&mut pace, 5, |changes| {
            quota(changes, Duration::from_millis(500))
        });
        for ms in [1100, 2300] {
            let wait = Duration::from_millis(ms);
            let sizes = run(&mut pace, 10, |changes| quota(changes, wait));
            assert!(
                sizes.iter().all(|size| *size == LARGEST),
                "{ms} ms: {sizes:?}"
            );
        }
        // The first groups after a start can meet it too.
        let mut pace = Pace::default();
        let wait = Duration::from_millis(1100);
        run(&mut pace, 10, |changes| quota(changes, wait));
        let sizes = run(&mut pace, 10, |changes| quota(changes, wait));
        assert!(sizes.iter().all(|size| *size == LARGEST), "{sizes:?}");
    }

    /// The source stops to send group requests: one long group, and then a slice holds again.
    #[test]
    fn single_requests_after_group_requests_make_small_groups() {
        let mut pace = Pace::default();
        run(&mut pace, 5, |changes| {
            quota(changes, Duration::from_millis(500))
        });
        let change = Duration::from_millis(250);
        let each = |changes: usize| change * changes as u32;
        assert_eq!(run(&mut pace, 1, each), [LARGEST]);
        let sizes = run(&mut pace, 10, each);
        assert!(sizes.iter().all(|size| *size <= 8), "{sizes:?}");
    }

    /// One slow answer looks like a fixed cost. The next group shows that it is none.
    #[test]
    fn one_slow_answer_makes_one_larger_group_at_most() {
        let ms = Duration::from_millis;
        let each = |changes: usize| ms(200) * changes as u32;
        let mut pace = Pace::default();
        run(&mut pace, 5, each);
        pace.learn(4, 4, false, ms(800), ms(800));
        pace.learn(2, 2, false, ms(800), ms(800));
        let sizes = run(&mut pace, 10, each);
        let large = sizes.iter().filter(|size| each(**size) > SLICE).count();
        assert!(
            large <= 1 && sizes.iter().all(|size| *size <= 5 * GROWTH),
            "{sizes:?}"
        );
    }

    #[test]
    fn a_small_group_teaches_nothing_and_a_failed_one_halves() {
        let mut pace = Pace::default();
        let ms = Duration::from_millis;
        pace.learn(1, 1, true, ms(1), ms(1));
        assert_eq!(pace, Pace::default());
        pace.learn(1, 1, false, ms(10), ms(10));
        assert_eq!(pace.limit(SLICE), 5);
        let before = pace;
        pace.learn(5, 1, false, ms(300), ms(300));
        pace.learn(5, 5, true, ms(1), ms(1));
        assert_eq!(pace, before);
        pace.halve(5);
        assert_eq!(pace.limit(SLICE), 2);
        pace.halve(1);
        assert_eq!(pace.limit(SLICE), 1);
    }
}
