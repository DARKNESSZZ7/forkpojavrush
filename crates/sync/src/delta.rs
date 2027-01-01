//! Actions as changes to a Message's state: merged in the queue, and put on top of the server
//! state that a sync brings while they are not sent yet.

use std::collections::HashMap;

use hyperbox_core::bins::Bins;
use hyperbox_core::contract::model::{FlagChanges, Flags, Folder, FolderId, FolderRole};
use hyperbox_core::contract::source::Action;

use crate::new_folders::as_remote;

/// `flags` with `changes` done.
pub fn with_changes(mut flags: Flags, changes: FlagChanges) -> Flags {
    for (flag, change) in [
        (&mut flags.seen, changes.seen),
        (&mut flags.starred, changes.starred),
        (&mut flags.answered, changes.answered),
    ] {
        if let Some(on) = change {
            *flag = on;
        }
    }
    flags
}

/// Two flag changes as one: the later one wins for each flag it sets.
pub fn merge_changes(first: FlagChanges, then: FlagChanges) -> FlagChanges {
    FlagChanges {
        seen: then.seen.or(first.seen),
        starred: then.starred.or(first.starred),
        answered: then.answered.or(first.answered),
    }
}

/// Two moves as one. A Folder added and then removed (or the other way) cancels out: a move
/// only adds a Folder the Message is not in, and only removes one it is in.
pub fn merge_moves(
    (mut add, mut remove): (Vec<String>, Vec<String>),
    (then_add, then_remove): (Vec<String>, Vec<String>),
) -> (Vec<String>, Vec<String>) {
    for f in then_remove {
        match add.iter().position(|a| *a == f) {
            Some(i) => drop(add.remove(i)),
            None if !remove.contains(&f) => remove.push(f),
            None => {}
        }
    }
    for f in then_add {
        match remove.iter().position(|r| *r == f) {
            Some(i) => drop(remove.remove(i)),
            None if !add.contains(&f) => add.push(f),
            None => {}
        }
    }
    (add, remove)
}

/// The flags after the actions, in order.
pub fn flags_after(flags: Flags, actions: &[Action]) -> Flags {
    actions.iter().fold(flags, |flags, action| match action {
        Action::SetFlags { changes, .. } => with_changes(flags, *changes),
        _ => flags,
    })
}

/// The Folders of an Account as the actions name them.
pub struct Places {
    /// By remote id.
    pub ids: HashMap<String, FolderId>,
    trash: Option<FolderId>,
    /// The Folders are labels (Gmail), and the trash takes only these from a Message.
    labels: Option<Vec<FolderId>>,
    /// A permanent delete works only there.
    bins: Bins,
}

/// The Folders of an Account that [`crate::Engine::delete_forever`] takes Messages out of, by remote
/// id.
pub fn bins(folders: &[Folder]) -> Bins {
    Bins::of(&as_remote(folders))
}

impl Places {
    /// `labels`: the Account has labels (`MailSemantics::no_folder`).
    pub fn new(folders: &[Folder], labels: bool) -> Self {
        let with = |role| {
            let folders = folders.iter().filter(move |f| f.role == Some(role));
            folders.map(|f| f.id)
        };
        Self {
            ids: folders
                .iter()
                .map(|f| (f.remote_id.clone(), f.id))
                .collect(),
            trash: with(FolderRole::Trash).next(),
            labels: labels.then(|| with(FolderRole::Inbox).collect()),
            bins: bins(folders),
        }
    }

    /// The remote id of a Folder.
    pub fn name(&self, folder: FolderId) -> Option<&str> {
        let mut ids = self.ids.iter();
        ids.find(|(_, id)| **id == folder)
            .map(|(name, _)| name.as_str())
    }

    /// `folders` without the ones that the Account no longer has.
    pub fn known(&self, mut folders: Vec<FolderId>) -> Vec<FolderId> {
        folders.retain(|f| self.ids.values().any(|id| id == f));
        folders
    }

    /// Whether a permanent delete works in this Folder.
    pub fn is_bin(&self, folder: &Folder) -> bool {
        self.bins.is_special(&folder.remote_id) || self.bins.is_in_trash(&folder.remote_id)
    }

    /// The Folders of `folders` that a permanent delete takes the Message out of, the trash first.
    fn leaves(&self, folders: &[FolderId]) -> Vec<&str> {
        let bins = self.bins.special.iter().chain(&self.bins.in_trash);
        let there = bins.filter(|bin| self.ids.get(*bin).is_some_and(|id| folders.contains(id)));
        self.bins.leaves(there.map(String::as_str))
    }

    /// Whether a permanent delete takes a Message in `folders` out of this one.
    pub fn deletes_from(&self, folders: &[FolderId], from: &Folder) -> bool {
        self.leaves(folders).contains(&&*from.remote_id)
    }

    /// The remote id of the Folder where a permanent delete finds the Message.
    pub fn bin_of(&self, folders: &[FolderId]) -> Option<&str> {
        self.leaves(folders).first().copied()
    }

    /// `folders` after a permanent delete.
    pub fn outside_bins(&self, mut folders: Vec<FolderId>) -> Vec<FolderId> {
        let leaves: Vec<FolderId> = (self.leaves(&folders).iter())
            .filter_map(|bin| self.ids.get(*bin).copied())
            .collect();
        folders.retain(|f| !leaves.contains(f));
        folders
    }
}

/// The Folders after the actions, in order. Trash puts the Message in the Trash Folder only (in
/// none when there is none). Where Folders are labels, it keeps the others, as the server does: an
/// Undo of the trash then finds them.
pub fn folders_after(folders: Vec<FolderId>, actions: &[Action], places: &Places) -> Vec<FolderId> {
    actions
        .iter()
        .fold(folders, |mut folders, action| match action {
            Action::Move { add, remove, .. } => {
                let local = |names: &[String]| -> Vec<FolderId> {
                    names
                        .iter()
                        .filter_map(|n| places.ids.get(n).copied())
                        .collect()
                };
                let remove = local(remove);
                folders.retain(|f| !remove.contains(f));
                for f in local(add) {
                    if !folders.contains(&f) {
                        folders.push(f);
                    }
                }
                folders
            }
            Action::Trash { .. } => {
                match &places.labels {
                    Some(inbox) => folders.retain(|f| !inbox.contains(f)),
                    None => folders.clear(),
                }
                folders.extend(places.trash.filter(|trash| !folders.contains(trash)));
                folders
            }
            Action::Delete { .. } => places.outside_bins(folders),
            Action::SetFlags { .. } => folders,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn moves_merge_to_the_net_change() {
        let archive = (v(&[]), v(&["INBOX"]));
        assert_eq!(
            merge_moves(archive.clone(), (v(&["Travel"]), v(&[]))),
            (v(&["Travel"]), v(&["INBOX"]))
        );
        assert_eq!(
            merge_moves(archive, (v(&["INBOX"]), v(&[]))),
            (v(&[]), v(&[])),
            "archive, then back to the Inbox: nothing to send"
        );
        assert_eq!(
            merge_moves(
                (v(&["Archive"]), v(&["INBOX"])),
                (v(&["Travel"]), v(&["Archive"]))
            ),
            (v(&["Travel"]), v(&["INBOX"]))
        );
    }

    #[test]
    fn the_later_flag_change_wins() {
        let a = FlagChanges {
            seen: Some(true),
            starred: Some(true),
            answered: None,
        };
        let b = FlagChanges {
            starred: Some(false),
            ..FlagChanges::default()
        };
        assert_eq!(
            merge_changes(a, b),
            FlagChanges {
                seen: Some(true),
                starred: Some(false),
                answered: None
            }
        );
    }
}
