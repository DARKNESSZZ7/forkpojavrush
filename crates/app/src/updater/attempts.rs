//! How often this version tried to install the next one. An install that fails leaves this
//! version in place, and the next quit or start tries again: without a count, a package that
//! never installs would make each start slow for ever.

use std::path::Path;

/// After this many tries the package is downloaded again: the one on disk can be broken.
const FRESH: u32 = 2;
/// After this many, only "Restart to update" tries.
const LAST: u32 = 5;

#[derive(Debug, PartialEq)]
pub enum Step {
    Install,
    /// Remove the package; the next check downloads it again.
    DownloadAgain,
    /// Leave the package where it is.
    Leave,
}

/// The tries from `running` to `next` so far. The file holds "<running> <next> <tries>".
fn tries(file: &Path, running: &str, next: &str) -> u32 {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let mut words = text.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some(from), Some(to), Some(tries)) if from == running && to == next => {
            tries.parse().unwrap_or(0)
        }
        _ => 0,
    }
}

/// `next` does not install by itself any more.
pub fn exhausted(file: &Path, running: &str, next: &str) -> bool {
    tries(file, running, next) >= LAST
}

/// Before an install: counts it, and says what to do. `asked`: the person pressed "Restart to
/// update", which always tries.
pub fn count(file: &Path, running: &str, next: &str, asked: bool) -> Step {
    let before = tries(file, running, next);
    if before >= LAST && !asked {
        return Step::Leave;
    }
    let now = (before + 1).min(LAST);
    // No room for this line: no room for a new version either.
    if let Err(e) = std::fs::write(file, format!("{running} {next} {now}\n")) {
        log::error!("cannot write the update record: {e}");
        return Step::Leave;
    }
    if before == FRESH && !asked {
        return Step::DownloadAgain;
    }
    Step::Install
}

/// At the start: the record of another version than the running one is about an install that worked.
pub fn clear(file: &Path, running: &str) {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    if !text.is_empty() && text.split_whitespace().next() != Some(running) {
        let _ = std::fs::remove_file(file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_that_never_installs_stops_after_five_tries() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update-attempt");
        let next = || count(&file, "0.1.84", "0.1.85", false);
        assert_eq!(next(), Step::Install);
        assert_eq!(next(), Step::Install);
        assert_eq!(next(), Step::DownloadAgain);
        assert_eq!(next(), Step::Install);
        assert!(!exhausted(&file, "0.1.84", "0.1.85"));
        assert_eq!(count(&file, "0.1.84", "0.1.85", false), Step::Install);
        assert_eq!(count(&file, "0.1.84", "0.1.85", false), Step::Leave);
        assert!(exhausted(&file, "0.1.84", "0.1.85"));
        // The person can always try, and the next version starts from zero.
        assert_eq!(count(&file, "0.1.84", "0.1.85", true), Step::Install);
        assert!(!exhausted(&file, "0.1.84", "0.1.86"));
        assert_eq!(count(&file, "0.1.84", "0.1.86", false), Step::Install);
    }

    #[test]
    fn the_new_version_removes_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update-attempt");
        count(&file, "0.1.84", "0.1.85", false);
        clear(&file, "0.1.84");
        assert!(file.exists());
        clear(&file, "0.1.85");
        assert!(!file.exists());
    }

    #[test]
    fn a_record_that_cannot_be_written_installs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("missing/update-attempt");
        assert_eq!(count(&file, "0.1.84", "0.1.85", false), Step::Leave);
        assert_eq!(count(&file, "0.1.84", "0.1.85", true), Step::Leave);
    }

    #[test]
    fn a_damaged_record_counts_from_zero() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update-attempt");
        for text in ["", "0.1.84", "0.1.84 0.1.85 many", "\0\0\0"] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(count(&file, "0.1.84", "0.1.85", false), Step::Install);
        }
    }
}
