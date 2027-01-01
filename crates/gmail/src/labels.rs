//! Gmail labels as Hyperbox Folders and Flags.
//!
//! - System labels with a role are Folders: INBOX, SENT, DRAFT, TRASH, SPAM, STARRED, IMPORTANT.
//! - Promotions, Social, Updates and Forums are Folders with no role.
//! - User labels are Folders. "Work/Clients" is the Folder "Clients" in "Work"; without a label
//!   above it, a label keeps its complete name.
//! - UNREAD and STARRED and DRAFT are also Flags. CHAT, UNREAD and other system
//!   labels are not Folders.
//!
//! Gmail has no "answered" state, so `Flags::answered` is always false from Gmail.

use hyperbox_core::contract::model::{Flags, FolderRole};
use hyperbox_core::contract::source::{FolderRights, RemoteFolder};
use hyperbox_core::folder_path;

use crate::wire::Label;

pub const INBOX: &str = "INBOX";
pub const UNREAD: &str = "UNREAD";
pub const STARRED: &str = "STARRED";
pub const DRAFT: &str = "DRAFT";
pub const TRASH: &str = "TRASH";
pub const SPAM: &str = "SPAM";

/// Gmail makes its own labels: nobody can change them.
const SYSTEM_RIGHTS: FolderRights = FolderRights {
    add_folder: false,
    rename: false,
    delete: false,
    ..FolderRights::all()
};

/// The role and the name people see, for the system labels that are Folders.
const SYSTEM_FOLDERS: &[(&str, FolderRole, &str)] = &[
    (INBOX, FolderRole::Inbox, "Inbox"),
    ("SENT", FolderRole::Sent, "Sent"),
    (DRAFT, FolderRole::Drafts, "Drafts"),
    ("TRASH", FolderRole::Trash, "Trash"),
    ("SPAM", FolderRole::Spam, "Spam"),
    (STARRED, FolderRole::Starred, "Starred"),
    ("IMPORTANT", FolderRole::Important, "Important"),
];

fn system_folder(id: &str) -> Option<(FolderRole, &'static str)> {
    SYSTEM_FOLDERS
        .iter()
        .find(|(label, ..)| *label == id)
        .map(|&(_, role, name)| (role, name))
}

fn category(id: &str) -> Option<&'static str> {
    match id {
        "CATEGORY_PROMOTIONS" => Some("Promotions"),
        "CATEGORY_SOCIAL" => Some("Social"),
        "CATEGORY_UPDATES" => Some("Updates"),
        "CATEGORY_FORUMS" => Some("Forums"),
        _ => None,
    }
}

/// System label ids are upper case (`INBOX`, `CATEGORY_SOCIAL`); user label ids are not
/// (`Label_12`).
pub fn is_system_id(id: &str) -> bool {
    id.bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// The label is a Folder. Message label lists have ids only, so this works on the id; it
/// agrees with [`folder`] for every label Gmail lists.
pub fn is_folder(id: &str) -> bool {
    system_folder(id).is_some() || category(id).is_some() || !is_system_id(id)
}

/// The labels from `labels.list` that are Folders, each user label in its parent.
pub fn listed(labels: &[Label]) -> Vec<RemoteFolder> {
    let mut folders: Vec<RemoteFolder> = labels.iter().filter_map(folder).collect();
    folder_path::nest(
        folders
            .iter_mut()
            .filter(|f| f.role.is_none() && category(&f.remote_id).is_none()),
    );
    folders
}

/// One label as a Folder with its complete name, or `None` when it is not one.
pub fn folder(label: &Label) -> Option<RemoteFolder> {
    if let Some((role, name)) = system_folder(&label.id) {
        return Some(RemoteFolder {
            rights: FolderRights {
                // Gmail puts mail in these when it sends and when it saves a draft.
                add_mail: !matches!(role, FolderRole::Sent | FolderRole::Drafts),
                ..SYSTEM_RIGHTS
            },
            ..RemoteFolder::new(&label.id, name, Some(role))
        });
    }
    if let Some(name) = category(&label.id) {
        return Some(RemoteFolder {
            rights: SYSTEM_RIGHTS,
            ..RemoteFolder::new(&label.id, name, None)
        });
    }
    let user = match label.kind.as_deref() {
        Some(kind) => kind == "user",
        None => !is_system_id(&label.id),
    };
    user.then(|| RemoteFolder {
        // Only here: Gmail also hides some of its own labels, which nobody asked for.
        hidden: label.list_visibility.as_deref() == Some("labelHide"),
        ..RemoteFolder::new(&label.id, &label.name, None)
    })
}

/// The Folders among a Message's labels, in Gmail's order.
pub fn folders(label_ids: &[String]) -> Vec<String> {
    label_ids
        .iter()
        .filter(|id| is_folder(id))
        .cloned()
        .collect()
}

/// Only such a Message may be deleted for good.
pub fn in_trash_or_spam(label_ids: &[String]) -> bool {
    label_ids.iter().any(|id| {
        matches!(
            system_folder(id),
            Some((FolderRole::Trash | FolderRole::Spam, _))
        )
    })
}

pub fn flags(label_ids: &[String]) -> Flags {
    let has = |label: &str| label_ids.iter().any(|id| id == label);
    Flags {
        seen: !has(UNREAD),
        starred: has(STARRED),
        answered: false,
        draft: has(DRAFT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(id: &str, name: &str, kind: &str) -> Label {
        Label {
            id: id.into(),
            name: name.into(),
            kind: Some(kind.into()),
            list_visibility: None,
        }
    }

    /// The name and the parent of each user label with one of these names. The id of a label is
    /// its place in the list.
    fn nested(names: &[&str]) -> Vec<(String, Option<String>)> {
        let labels: Vec<Label> = names
            .iter()
            .enumerate()
            .map(|(i, name)| label(&format!("Label_{i}"), name, "user"))
            .collect();
        listed(&labels)
            .into_iter()
            .map(|f| (f.name, f.parent))
            .collect()
    }

    #[test]
    fn system_labels_with_roles_are_folders() {
        let f = folder(&label("DRAFT", "DRAFT", "system")).unwrap();
        assert_eq!(f.name, "Drafts");
        assert_eq!(f.role, Some(FolderRole::Drafts));
        for id in ["UNREAD", "CHAT", "CATEGORY_PERSONAL"] {
            assert_eq!(folder(&label(id, id, "system")), None, "{id}");
            assert!(!is_folder(id), "{id}");
        }
    }

    #[test]
    fn user_labels_are_plain_folders() {
        let f = folder(&label("Label_7", "Travel", "user")).unwrap();
        assert_eq!(f, RemoteFolder::new("Label_7", "Travel", None));
        assert!(is_folder("Label_7"));
    }

    #[test]
    fn a_user_label_is_in_the_longest_label_above_it() {
        let own = |name: &str, parent: Option<&str>| (name.to_owned(), parent.map(String::from));
        assert_eq!(
            nested(&["Work/Clients", "Work", "Home/2026", "Work/2026"]),
            [
                own("Clients", Some("Label_1")),
                own("Work", None),
                own("Home/2026", None),
                own("2026", Some("Label_1")),
            ],
            "with a parent, without one, and two with the same last part"
        );
        assert_eq!(
            nested(&["A", "A/B/C"]),
            [own("A", None), own("B/C", Some("Label_0"))],
            "two levels up"
        );
        assert_eq!(
            nested(&["Work", "/Work", "Work/"]),
            [own("Work", None), own("/Work", None), own("Work/", None)],
            "a slash that separates nothing"
        );
    }

    #[test]
    fn a_label_of_gmail_is_not_a_parent() {
        let folders = listed(&[
            label("CATEGORY_SOCIAL", "CATEGORY_SOCIAL", "system"),
            label("INBOX", "INBOX", "system"),
            label("Label_1", "Inbox/2026", "user"),
            label("Label_2", "Social/2026", "user"),
        ]);
        let of_user: Vec<_> = folders[2..]
            .iter()
            .map(|f| (f.name.as_str(), f.parent.as_deref()))
            .collect();
        assert_eq!(of_user, [("Inbox/2026", None), ("Social/2026", None)]);
    }

    #[test]
    fn only_a_label_of_the_user_can_be_hidden() {
        let hidden = |id: &str, kind: &str, visibility: Option<&str>| {
            let label = Label {
                list_visibility: visibility.map(String::from),
                ..label(id, "Travel", kind)
            };
            folder(&label).unwrap().hidden
        };
        assert!(hidden("Label_1", "user", Some("labelHide")));
        for shown in [None, Some("labelShow"), Some("labelShowIfUnread")] {
            assert!(!hidden("Label_1", "user", shown), "{shown:?}");
        }
        for id in ["TRASH", "CATEGORY_SOCIAL"] {
            assert!(!hidden(id, "system", Some("labelHide")), "{id}");
        }
    }

    #[test]
    fn the_user_can_only_put_mail_in_the_labels_of_gmail() {
        let rights = |id: &str| folder(&label(id, id, "system")).unwrap().rights;
        let only_mail = |add_mail| FolderRights {
            add_mail,
            remove_mail: true,
            add_folder: false,
            rename: false,
            delete: false,
        };
        for id in ["SENT", "DRAFT"] {
            assert_eq!(rights(id), only_mail(false), "{id}");
        }
        for id in [
            "INBOX",
            "TRASH",
            "SPAM",
            "STARRED",
            "IMPORTANT",
            "CATEGORY_PROMOTIONS",
            "CATEGORY_SOCIAL",
            "CATEGORY_UPDATES",
            "CATEGORY_FORUMS",
        ] {
            assert_eq!(rights(id), only_mail(true), "{id}");
        }
    }

    #[test]
    fn flags_and_folders_from_labels() {
        let ids: Vec<String> = ["UNREAD", "INBOX", "STARRED", "CATEGORY_UPDATES", "Label_3"]
            .map(String::from)
            .into();
        assert_eq!(
            folders(&ids),
            ["INBOX", "STARRED", "CATEGORY_UPDATES", "Label_3"]
        );
        assert_eq!(
            flags(&ids),
            Flags {
                seen: false,
                starred: true,
                answered: false,
                draft: false
            }
        );
        assert!(flags(&["DRAFT".to_string()]).draft);
        assert!(flags(&[]).seen);
    }
}
