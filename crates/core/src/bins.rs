//! The Folders whose Messages [`Action::Delete`](crate::contract::source::Action::Delete) takes
//! out for good. A source uses it on the Folders of the server, and the sync engine on its own.

use std::collections::{HashMap, HashSet};

use crate::contract::model::FolderRole;
use crate::contract::source::RemoteFolder;

/// The `remote_id`s, Trash first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bins {
    /// The Folders with the role Trash or Spam.
    pub special: Vec<String>,
    /// The Folders without a role inside Trash, on each level.
    pub in_trash: Vec<String>,
}

impl Bins {
    pub fn of(folders: &[RemoteFolder]) -> Self {
        let with = |role| folders.iter().filter(move |f| f.role == Some(role));
        let id = |f: &RemoteFolder| f.remote_id.clone();
        let mut inside: HashMap<&str, Vec<&RemoteFolder>> = HashMap::new();
        for folder in folders.iter().filter(|f| f.role.is_none()) {
            if let Some(parent) = &folder.parent {
                inside.entry(parent).or_default().push(folder);
            }
        }
        let mut in_trash = Vec::new();
        // A list from a server can have a ring.
        let mut seen = HashSet::new();
        let mut open: Vec<&str> = with(FolderRole::Trash).map(|f| &*f.remote_id).collect();
        while let Some(parent) = open.pop() {
            for folder in inside.get(parent).into_iter().flatten() {
                if seen.insert(&*folder.remote_id) {
                    in_trash.push(id(folder));
                    open.push(&folder.remote_id);
                }
            }
        }
        let special = with(FolderRole::Trash).chain(with(FolderRole::Spam));
        Self {
            special: special.map(id).collect(),
            in_trash,
        }
    }

    pub fn is_special(&self, folder: &str) -> bool {
        self.special.iter().any(|f| f == folder)
    }

    pub fn is_in_trash(&self, folder: &str) -> bool {
        self.in_trash.iter().any(|f| f == folder)
    }

    /// The Folders of `places` that a delete takes a Message out of. Trash and Spam go before a
    /// Folder inside Trash: "Empty Trash" does not touch what the person keeps there. Which one of
    /// two Folders inside Trash the person deletes, nobody can tell here: the Message stays.
    pub fn leaves<'a>(&self, places: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
        let places: Vec<&str> = places.into_iter().collect();
        let of = |is: &dyn Fn(&str) -> bool| -> Vec<&'a str> {
            places.iter().copied().filter(|place| is(place)).collect()
        };
        let special = of(&|place| self.is_special(place));
        if !special.is_empty() {
            return special;
        }
        let mut in_trash = of(&|place| self.is_in_trash(place));
        if in_trash.len() > 1 {
            in_trash.clear();
        }
        in_trash
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(id: &str, parent: Option<&str>, role: Option<FolderRole>) -> RemoteFolder {
        RemoteFolder {
            parent: parent.map(str::to_owned),
            ..RemoteFolder::new(id, id, role)
        }
    }

    fn bins() -> Bins {
        Bins::of(&[
            folder("inbox", None, Some(FolderRole::Inbox)),
            folder("spam", None, Some(FolderRole::Spam)),
            folder("june", Some("old"), None),
            folder("old", Some("trash"), None),
            folder("more", Some("trash"), None),
            folder("trash", None, Some(FolderRole::Trash)),
            folder("in-spam", Some("spam"), None),
            folder("work", None, None),
            // Hyperbox archives to it, so its mail is not in Trash.
            folder("archive", Some("trash"), Some(FolderRole::Archive)),
            folder("2026", Some("archive"), None),
            folder("ring", Some("ring"), None),
        ])
    }

    #[test]
    fn the_folders_on_each_level_of_trash_are_bins() {
        let mut bins = bins();
        bins.in_trash.sort_unstable();
        assert_eq!(bins.special, ["trash", "spam"]);
        assert_eq!(bins.in_trash, ["june", "more", "old"]);
    }

    #[test]
    fn a_delete_takes_a_message_out_of_one_kind_of_folder() {
        let bins = bins();
        assert_eq!(bins.leaves(["trash", "old", "work"]), ["trash"]);
        assert_eq!(bins.leaves(["spam", "trash"]), ["spam", "trash"]);
        assert_eq!(bins.leaves(["june", "inbox"]), ["june"]);
        let none: [&str; 0] = [];
        assert_eq!(bins.leaves(["june", "old"]), none);
        assert_eq!(bins.leaves(["inbox", "in-spam", "2026"]), none);
    }
}
