//! The changes of whole folders that run, for the line of progress in the footer: what QML reads,
//! and the one message when a provider refused a part of a change.

use std::collections::{BTreeMap, HashMap, HashSet};

use hyperbox_core::contract::Error;
use hyperbox_core::contract::model::AccountId;
use hyperbox_sync::{FolderChange, LargeChange};
use serde_json::{Value, json};

/// The changes that a server has not finished, by their number: the oldest first.
#[derive(Default)]
pub struct LargeChanges {
    running: BTreeMap<i64, LargeChange>,
    /// The ones of before the start of Hyperbox.
    before_start: HashSet<i64>,
    /// Deletes that a provider refused while it empties a folder of the account. The end of that
    /// change says it, or [`LargeChanges::untold`] gives it back.
    refused: HashMap<AccountId, Error>,
    /// A change that failed while the mail of a folder is marked or moved: the same for it.
    failed: HashMap<AccountId, Error>,
    read: bool,
}

impl LargeChanges {
    /// All of them as the engine has them now.
    pub fn read(&mut self, changes: Vec<LargeChange>) {
        changes.iter().for_each(|c| self.explain(c));
        self.running = changes.into_iter().map(|c| (c.id.id, c)).collect();
        if !self.read {
            self.before_start = self.running.keys().copied().collect();
            self.read = true;
        }
    }

    /// The news of one.
    pub fn set(&mut self, change: LargeChange) {
        self.explain(&change);
        if change.ended {
            self.running.remove(&change.id.id);
        } else {
            self.running.insert(change.id.id, change);
        }
    }

    /// More emails of a folder did not change: that is the change that failed.
    fn explain(&mut self, change: &LargeChange) {
        let before = self.running.get(&change.id.id).map_or(0, |c| c.refused);
        if !deletes(change) && change.refused > before {
            self.failed.remove(&change.id.account);
        }
    }

    /// The provider refused to delete mail. `None`: the end of a change says it.
    pub fn refused(&mut self, account: AccountId, error: Error) -> Option<Error> {
        if !self.runs(account, deletes) {
            return Some(error);
        }
        self.refused.entry(account).or_insert(error);
        None
    }

    /// A change of mail failed. `None`: it can be of a folder that is marked or moved, and the end
    /// of that change says it, or [`LargeChanges::untold`] gives it back.
    pub fn failed(&mut self, account: AccountId, error: Error) -> Option<Error> {
        if !self.runs(account, |c| !deletes(c)) {
            return Some(error);
        }
        self.failed.entry(account).or_insert(error);
        None
    }

    /// The person heard of the failed change in another way.
    pub fn told(&mut self, account: AccountId) {
        self.failed.remove(&account);
    }

    /// After the end of `change`: the refusal that its own message does not say, for another
    /// change of the account had it.
    pub fn untold(&mut self, change: &LargeChange) -> Option<Error> {
        let (account, delete) = (change.id.account, deletes(change));
        if delete && change.refused > 0 {
            self.refused.remove(&account);
        }
        if self.runs(account, |c| deletes(c) == delete) {
            return None;
        }
        let hidden = if delete {
            &mut self.refused
        } else {
            &mut self.failed
        };
        hidden.remove(&account)
    }

    fn runs(&self, account: AccountId, which: impl Fn(&LargeChange) -> bool) -> bool {
        (self.running.values()).any(|c| c.id.account == account && which(c))
    }

    pub fn json(&self) -> String {
        let rows = self.running.values().map(|c| {
            let mut row = facts(c);
            row["beforeStart"] = self.before_start.contains(&c.id.id).into();
            row
        });
        Value::Array(rows.collect()).to_string()
    }
}

fn deletes(change: &LargeChange) -> bool {
    change.change == FolderChange::DeleteForever
}

/// One change as QML reads it. `to`: the folder that the mail goes to, else -1.
pub fn facts(change: &LargeChange) -> Value {
    let (kind, to) = match change.change {
        FolderChange::Read => ("read", -1),
        FolderChange::Unread => ("unread", -1),
        FolderChange::Star => ("star", -1),
        FolderChange::Unstar => ("unstar", -1),
        FolderChange::Move(to) => ("move", to.0),
        FolderChange::Archive => ("archive", -1),
        FolderChange::Trash | FolderChange::Empty => ("trash", -1),
        FolderChange::DeleteForever => ("delete", -1),
    };
    json!({
        "id": change.id.id,
        "account": change.id.account,
        "folder": change.folder,
        "kind": kind,
        "to": to,
        "emails": change.emails,
        "done": change.done,
        "refused": change.refused,
    })
}

/// Why the emails of a folder were not counted or deleted: `offline`, `signIn`, `gone` (the
/// folder), `later` (the same can work again) or `refused` with the reason.
pub fn why_not(error: Error) -> (&'static str, String) {
    match error {
        Error::Offline(_) => ("offline", String::new()),
        Error::Auth(_) => ("signIn", String::new()),
        Error::NotFound(_) => ("gone", String::new()),
        Error::Rejected(reason) | Error::Invalid(reason) => ("refused", reason),
        _ => ("later", String::new()),
    }
}

#[cfg(test)]
mod tests {
    use hyperbox_core::contract::model::FolderId;
    use hyperbox_sync::FolderChangeId;

    use super::*;

    fn delete(account: i64, id: i64) -> LargeChange {
        LargeChange {
            id: FolderChangeId {
                account: AccountId(account),
                id,
            },
            folder: FolderId(7),
            change: FolderChange::DeleteForever,
            emails: 40,
            done: 10,
            refused: 0,
            since: 1_900_000_000,
            ended: false,
        }
    }

    fn refusal() -> Error {
        Error::Rejected("The email is locked.".into())
    }

    #[test]
    fn a_refused_part_of_a_folder_has_one_message() {
        let mut all = LargeChanges::default();
        all.set(delete(1, 5));
        assert_eq!(all.refused(AccountId(1), refusal()), None);
        let end = LargeChange {
            refused: 3,
            ended: true,
            ..delete(1, 5)
        };
        all.set(end);
        assert_eq!(all.untold(&end), None);
        // The next one is not about the folder any more.
        assert_eq!(all.refused(AccountId(1), refusal()), Some(refusal()));
    }

    #[test]
    fn the_end_of_a_folder_hides_no_later_refusal() {
        let mut all = LargeChanges::default();
        // The provider refused a part before the start of Hyperbox.
        let waits = LargeChange {
            refused: 3,
            ..delete(1, 5)
        };
        all.read(vec![waits]);
        let end = LargeChange {
            ended: true,
            ..waits
        };
        all.set(end);
        assert_eq!(all.untold(&end), None);
        // One more email, without its folder.
        assert_eq!(all.refused(AccountId(1), refusal()), Some(refusal()));
    }

    #[test]
    fn the_end_of_the_next_folder_does_not_say_it_again() {
        let mut all = LargeChanges::default();
        all.set(delete(1, 5));
        all.set(delete(1, 6));
        assert_eq!(all.refused(AccountId(1), refusal()), None);
        let end = |id, refused| LargeChange {
            refused,
            ended: true,
            ..delete(1, id)
        };
        all.set(end(5, 3));
        assert_eq!(all.untold(&end(5, 3)), None);
        all.set(end(6, 0));
        assert_eq!(all.untold(&end(6, 0)), None);
    }

    #[test]
    fn a_refusal_that_is_not_of_the_folder_is_not_lost() {
        let mut all = LargeChanges::default();
        all.set(delete(1, 5));
        all.set(delete(1, 6));
        // Another account has its own message at once.
        assert_eq!(all.refused(AccountId(2), refusal()), Some(refusal()));
        assert_eq!(all.refused(AccountId(1), refusal()), None);
        let end = |id| LargeChange {
            ended: true,
            ..delete(1, id)
        };
        all.set(end(5));
        assert_eq!(all.untold(&end(5)), None);
        all.set(end(6));
        assert_eq!(all.untold(&end(6)), Some(refusal()));
    }

    fn read(account: i64, id: i64, refused: usize, ended: bool) -> LargeChange {
        LargeChange {
            change: FolderChange::Read,
            refused,
            ended,
            ..delete(account, id)
        }
    }

    #[test]
    fn emails_that_stay_unread_have_one_message() {
        let mut all = LargeChanges::default();
        all.set(read(1, 5, 0, false));
        all.set(read(1, 6, 0, false));
        // The engine says that a change failed, and then the numbers.
        assert_eq!(all.failed(AccountId(1), refusal()), None);
        all.set(read(1, 5, 3, false));
        assert_eq!(all.failed(AccountId(1), refusal()), None);
        for end in [read(1, 5, 4, true), read(1, 6, 0, true)] {
            all.set(end);
            assert_eq!(all.untold(&end), None);
        }
        assert_eq!(all.failed(AccountId(1), refusal()), Some(refusal()));
    }

    #[test]
    fn another_change_that_fails_while_a_folder_becomes_read_is_not_lost() {
        let mut all = LargeChanges::default();
        all.set(read(1, 5, 0, false));
        assert_eq!(all.failed(AccountId(2), refusal()), Some(refusal()));
        assert_eq!(all.failed(AccountId(1), refusal()), None);
        let end = read(1, 5, 0, true);
        all.set(end);
        assert_eq!(all.untold(&end), Some(refusal()));

        all.set(read(1, 6, 0, false));
        assert_eq!(all.failed(AccountId(1), refusal()), None);
        all.told(AccountId(1));
        let end = read(1, 6, 0, true);
        all.set(end);
        assert_eq!(all.untold(&end), None);
    }

    #[test]
    fn the_changes_of_a_folder_share_one_message() {
        let star = |refused, ended| LargeChange {
            change: FolderChange::Star,
            ..read(1, 5, refused, ended)
        };
        let moved = |refused, ended| LargeChange {
            change: FolderChange::Move(FolderId(8)),
            ..read(1, 6, refused, ended)
        };
        let mut all = LargeChanges::default();
        all.set(star(0, false));
        assert_eq!(all.failed(AccountId(1), refusal()), None);
        all.set(moved(0, false));
        // A delete for good has its own message.
        assert_eq!(all.refused(AccountId(1), refusal()), Some(refusal()));
        all.set(star(2, true));
        assert_eq!(all.untold(&star(2, true)), None);
        assert_eq!(all.failed(AccountId(1), refusal()), None);
        // The move refused nothing: the failure was of another change.
        all.set(moved(0, true));
        assert_eq!(all.untold(&moved(0, true)), Some(refusal()));
    }

    #[test]
    fn only_the_first_read_is_from_before_the_start() {
        let before = |all: &LargeChanges| {
            let rows: Value = serde_json::from_str(&all.json()).unwrap();
            let rows = rows.as_array().unwrap().iter();
            rows.map(|r| (r["id"].as_i64().unwrap(), r["beforeStart"] == true))
                .collect::<Vec<_>>()
        };
        let mut all = LargeChanges::default();
        all.read(vec![delete(1, 5)]);
        all.set(delete(2, 6));
        assert_eq!(before(&all), [(5, true), (6, false)]);
        all.read(vec![delete(1, 5), delete(2, 6)]);
        assert_eq!(before(&all), [(5, true), (6, false)]);
        // The account went, with its change.
        all.read(vec![delete(2, 6)]);
        assert_eq!(before(&all), [(6, false)]);
    }
}
