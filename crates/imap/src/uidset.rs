//! IMAP sequence sets of UIDs (`1:40,45,50:60`), for commands and for the cursor.

use std::fmt;

/// The longest set in one command, in bytes. RFC 7162 §4 asks clients to keep a command line
/// under 8192 bytes; Mailo reads the part of a line after 16384 bytes as a new command.
const MAX_SET: usize = 8000;

/// Splits the text of a set at its commas, so that each part fits in one command.
pub(crate) fn parts(mut set: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if set.is_empty() {
            return None;
        }
        let comma = (set.len() > MAX_SET)
            .then(|| set.as_bytes()[..=MAX_SET].iter().rposition(|&b| b == b','))
            .flatten();
        let (part, rest) = comma.map_or((set, ""), |at| (&set[..at], &set[at + 1..]));
        set = rest;
        Some(part)
    })
}

/// Cuts sorted UIDs so that the set of each part fits in one command.
pub(crate) fn chunks(mut uids: &[u32]) -> impl Iterator<Item = &[u32]> {
    std::iter::from_fn(move || {
        let digits = |uid: u32| uid.checked_ilog10().unwrap_or(0) as usize + 1;
        // The text before the range that is open, and that range.
        let (mut closed, mut range) = (0, (*uids.first()?, *uids.first()?));
        let text = |(a, b): (u32, u32)| match a == b {
            true => digits(a),
            false => digits(a) + 1 + digits(b),
        };
        let mut taken = uids.len();
        for (i, &uid) in uids.iter().enumerate() {
            if uid <= range.1.saturating_add(1) {
                range.1 = uid;
            } else {
                closed += text(range) + 1;
                range = (uid, uid);
            }
            if closed + text(range) > MAX_SET {
                taken = i;
                break;
            }
        }
        let (part, rest) = uids.split_at(taken);
        uids = rest;
        Some(part)
    })
}

/// Sorted, merged, inclusive ranges of UIDs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UidSet(Vec<(u32, u32)>);

impl UidSet {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn contains(&self, uid: u32) -> bool {
        self.0
            .binary_search_by(|&(a, b)| {
                if b < uid {
                    std::cmp::Ordering::Less
                } else if a > uid {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.0.iter().flat_map(|&(a, b)| a..=b)
    }

    /// How many UIDs it has, without a look at each.
    pub(crate) fn count(&self) -> u64 {
        let size = |&(a, b): &(u32, u32)| u64::from(b - a) + 1;
        self.0.iter().map(size).sum()
    }

    /// Parses `1:4,7,9:*`; `*` is not allowed. `None` when the text is not a set.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text.is_empty() {
            return Some(Self::default());
        }
        let mut ranges = Vec::new();
        for item in text.split(',') {
            let (a, b) = match item.split_once(':') {
                Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
                None => {
                    let n = item.parse().ok()?;
                    (n, n)
                }
            };
            ranges.push(if a <= b { (a, b) } else { (b, a) });
        }
        ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
        for (a, b) in ranges {
            match merged.last_mut() {
                Some((_, end)) if a <= end.saturating_add(1) => *end = (*end).max(b),
                _ => merged.push((a, b)),
            }
        }
        Some(Self(merged))
    }
}

impl FromIterator<u32> for UidSet {
    fn from_iter<I: IntoIterator<Item = u32>>(iter: I) -> Self {
        let mut uids: Vec<u32> = iter.into_iter().collect();
        uids.sort_unstable();
        uids.dedup();
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        for uid in uids {
            match ranges.last_mut() {
                Some((_, end)) if *end + 1 == uid => *end = uid,
                _ => ranges.push((uid, uid)),
            }
        }
        Self(ranges)
    }
}

impl fmt::Display for UidSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, &(a, b)) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            if a == b {
                write!(f, "{a}")?;
            } else {
                write!(f, "{a}:{b}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_and_prints_ranges() {
        let set: UidSet = [9, 1, 2, 3, 7, 3, 10, 11].into_iter().collect();
        assert_eq!(set.to_string(), "1:3,7,9:11");
        assert_eq!(set.iter().collect::<Vec<_>>(), [1, 2, 3, 7, 9, 10, 11]);
    }

    #[test]
    fn splits_a_long_set_at_commas() {
        assert_eq!(parts("").count(), 0);
        assert_eq!(parts("1:3,7,9:*").collect::<Vec<_>>(), ["1:3,7,9:*"]);
        let sparse: UidSet = (1..5000).map(|n| n * 2).collect();
        let text = format!("{sparse},10001:*");
        let split: Vec<&str> = parts(&text).collect();
        assert!(split.len() > 1);
        assert!(split.iter().all(|part| part.len() <= MAX_SET));
        assert_eq!(split.join(","), text);
    }

    #[test]
    fn cuts_uids_into_sets_that_fit() {
        assert_eq!(chunks(&[]).count(), 0);
        let row: Vec<u32> = (1..=50_000).collect();
        assert_eq!(chunks(&row).collect::<Vec<_>>(), [&row[..]]);
        let every_second: Vec<u32> = (1..=5_000).map(|n| 4_000_000_000 + n * 2).collect();
        let pairs: Vec<u32> = (1..=9_000).filter(|n| n % 3 > 0).collect();
        for uids in [every_second, pairs, vec![7, 7, 8, u32::MAX, u32::MAX]] {
            let parts: Vec<&[u32]> = chunks(&uids).collect();
            assert_eq!(parts.concat(), uids);
            let text = |uids: &[u32]| uids.iter().copied().collect::<UidSet>().to_string();
            for (i, part) in parts.iter().enumerate() {
                assert!(text(part).len() <= MAX_SET);
                // One more UID does not fit.
                if let Some(next) = parts.get(i + 1) {
                    assert!(text(&[*part, &next[..1]].concat()).len() > MAX_SET);
                }
            }
        }
    }

    #[test]
    fn parses_what_it_prints() {
        let set = UidSet::parse("1:3,7,11:9").unwrap();
        assert_eq!(set.to_string(), "1:3,7,9:11");
        assert_eq!((set.count(), set.iter().count()), (7, 7));
        assert_eq!(UidSet::parse("").unwrap(), UidSet::default());
        assert!(UidSet::parse("1:*").is_none());
        assert!(UidSet::parse("a").is_none());
    }
}
