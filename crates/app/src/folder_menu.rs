//! What a person can do with an own Folder of an Account. This is the one place that says it: the
//! menu in the sidebar and the command palette show what [`commands`] gives, in its order, and
//! nothing for a Folder without a command.

use hyperbox_core::contract::model::{Account, Folder, FolderId, MailBackend};
use serde::Serialize;

use crate::mailbox::{self, Parent, Row};

/// A command on a Folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Command {
    /// `create`, `rename`, `move`, `hide`, `show`, `delete`, `deleteForever` or `empty`;
    /// `FolderCommands.qml` has the words and the icon.
    pub id: &'static str,
    /// The Folders that the command changes, or the one that a new Folder goes in. The undo of the
    /// command changes the same ones. Empty when the person may only read the Folder: the menu then
    /// shows the command and says why it is off.
    pub folders: Vec<FolderId>,
}

/// The commands for the row at `at`. `renames`, `moves`, `hides` and `deletes`: Hyperbox can do that
/// for this Account. A delete needs a Trash.
pub fn commands(
    rows: &[Row],
    at: usize,
    renames: bool,
    moves: bool,
    hides: bool,
    deletes: bool,
) -> Vec<Command> {
    create(rows, at)
        .into_iter()
        .chain(own(&rows[at], "rename", renames))
        .chain(own(&rows[at], "move", moves))
        .chain(visibility(rows, at, hides))
        .chain(delete(rows, at, deletes))
        .collect()
}

/// A new Folder inside this one. Not in a hidden one, where the new row would not show, and not in
/// Trash or Spam. A Folder without mail at the top is hidden only while nothing inside it shows, and
/// the new one does: `Folders` of Proton takes each new Folder.
fn create(rows: &[Row], at: usize) -> Option<Command> {
    let row = &rows[at];
    let folder = row.folder.filter(|f| !mailbox::is_category(f))?;
    let top = rows[..=at].iter().rfind(|r| r.depth == 0);
    let thrown = top.is_some_and(|r| ["trash", "spam"].contains(&r.key));
    let shows = !row.hidden || !folder.holds_mail && folder.parent.is_none();
    (folder.rights.add_folder && shows && !thrown).then(|| Command {
        id: "create",
        folders: vec![folder.id],
    })
}

/// The Folder that another one can move into here: an own one where a new one can be made, or the
/// Inbox.
pub fn place(rows: &[Row], at: usize, folders: &[Folder]) -> Option<FolderId> {
    let inbox = Some(&rows[at])
        .filter(|row| row.key == "inbox")
        .and_then(|row| mailbox::folder_of(row, folders))
        .filter(|f| f.rights.add_folder)
        .map(|f| f.id);
    create(rows, at).map(|c| c.folders[0]).or(inbox)
}

/// A new name or another place for an own Folder, also for a hidden one. One right is for the two.
fn own(row: &Row, id: &'static str, can: bool) -> Option<Command> {
    let own = |f: &&Folder| !mailbox::is_category(f) && f.role.is_none() && f.rights.rename;
    row.folder.filter(own).filter(|_| can).map(|f| Command {
        id,
        folders: vec![f.id],
    })
}

/// A hidden Folder is out of the list with the Folders inside it, and a shown one can be reached:
/// "hide" takes all those inside that still show, and "show" brings the ones inside and the
/// hidden ones around it. A Folder without mail has no state of its own, so it is never a part.
fn visibility(rows: &[Row], at: usize, hides: bool) -> Option<Command> {
    let row = &rows[at];
    if !hides || row.folder.is_none_or(mailbox::is_category) {
        return None;
    }
    let block = at..=at + mailbox::inside(rows, at).len();
    let mut parts: Vec<&Row> = block.map(|i| &rows[i]).collect();
    if row.hidden {
        let mut above = row.parent;
        while let Some(Parent::Folder(id)) = above {
            let parent = rows[..at]
                .iter()
                .rfind(|r| r.folder.is_some_and(|f| f.id == id));
            above = parent.and_then(|r| r.parent);
            parts.extend(parent);
        }
    }
    let folders: Vec<_> = parts
        .into_iter()
        .filter_map(|r| r.folder)
        .filter(|f| f.holds_mail && f.hidden == row.hidden)
        .map(|f| f.id)
        .collect();
    let id = if row.hidden { "show" } else { "hide" };
    (!folders.is_empty()).then_some(Command { id, folders })
}

/// Moves an own Folder into Trash, or deletes the label. Not for a Folder that is in Trash already.
fn delete(rows: &[Row], at: usize, deletes: bool) -> Option<Command> {
    let own = |f: &&Folder| !mailbox::is_category(f) && f.role.is_none();
    let folder = rows[at].folder.filter(own)?;
    let top = rows[..=at].iter().rfind(|r| r.depth == 0);
    let thrown = top.is_some_and(|r| r.key == "trash");
    if !deletes || thrown {
        return None;
    }
    let rights = &folder.rights;
    let read_only = !(rights.delete || rights.add_mail || rights.remove_mail);
    (rights.delete || read_only).then(|| Command {
        id: "delete",
        folders: rights.delete.then_some(folder.id).into_iter().collect(),
    })
}

/// Whether Hyperbox can delete a Folder for good for this Account.
pub fn deletes_forever(account: &Account) -> bool {
    // Gmail has no Folder in Trash, over IMAP too. The demo, a Gmail account, can have one.
    let client = match account.mail.backend {
        MailBackend::Graph | MailBackend::Jmap { .. } => true,
        MailBackend::Imap(_) => !account.semantics.no_folder,
        _ => false,
    };
    client || account.settings["demo"] == true
}

/// Deletes an own Folder inside Trash for good, with its mail and the Folders in it: not where one
/// of them has to stay. `can`: [`deletes_forever`].
pub fn delete_forever(rows: &[Row], at: usize, can: bool) -> Option<Command> {
    let folder = rows[at].folder?;
    let top = rows[..=at].iter().rfind(|r| r.depth == 0)?;
    let mut branch = std::iter::once(&rows[at]).chain(mailbox::inside(rows, at));
    let goes = |r: &Row| {
        r.folder
            .is_some_and(|f| f.role.is_none() && f.rights.delete)
    };
    (can && top.key == "trash" && branch.all(goes)).then(|| Command {
        id: "deleteForever",
        folders: vec![folder.id],
    })
}

/// Marks all the mail of a Folder as read, where the row shows one: not in Starred, which has mail
/// of every Folder, and not in Drafts. `archive`: what Archive lists (`mailbox::archive_folder`).
pub fn read(row: &Row, folders: &[Folder], archive: Option<&Folder>) -> Option<Command> {
    let folder = match row.key {
        "starred" | "drafts" => None,
        "archive" => archive,
        _ => mailbox::folder_of(row, folders),
    };
    folder.filter(|f| f.holds_mail).map(|f| Command {
        id: "read",
        folders: vec![f.id],
    })
}

/// Deletes all the mail of Trash or Spam forever. Not where the server keeps it: another person
/// shares the Folder and did not allow that.
pub fn empty(row: &Row, folders: &[Folder]) -> Option<Command> {
    let folder = mailbox::folder_of(row, folders).filter(|f| f.rights.remove_mail)?;
    ["trash", "spam"].contains(&row.key).then(|| Command {
        id: "empty",
        folders: vec![folder.id],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperbox_core::contract::model::{AccountId, FolderRole, MailSemantics};
    use hyperbox_core::contract::source::FolderRights;

    fn folder(id: i64, parent: Option<i64>, name: &str) -> Folder {
        Folder {
            id: FolderId(id),
            account: AccountId(1),
            remote_id: name.into(),
            name: name.into(),
            role: None,
            parent: parent.map(FolderId),
            holds_mail: true,
            hidden: false,
            order: None,
            rights: FolderRights::all(),
        }
    }

    /// Work (1) with Clients (2) with Acme (3) and Zen (4), then Receipts (5) by itself.
    fn folders(hidden: &[i64], without_mail: &[i64]) -> Vec<Folder> {
        let mut folders = vec![
            folder(1, None, "Work"),
            folder(2, Some(1), "Clients"),
            folder(3, Some(2), "Acme"),
            folder(4, Some(2), "Zen"),
            folder(5, None, "Receipts"),
        ];
        for f in &mut folders {
            f.hidden = hidden.contains(&f.id.0);
            f.holds_mail = !without_mail.contains(&f.id.0);
        }
        folders
    }

    fn of(folders: &[Folder], id: i64, hides: bool) -> Option<(&'static str, Vec<i64>)> {
        let rows = mailbox::rows(folders);
        let is = |r: &Row| r.folder.is_some_and(|f| f.id.0 == id);
        let commands = commands(
            &rows,
            rows.iter().position(is).unwrap(),
            true,
            true,
            hides,
            false,
        );
        let mut others = commands
            .into_iter()
            .filter(|c| !["create", "rename", "move"].contains(&c.id));
        let command = others.next()?;
        assert_eq!(others.next(), None);
        let mut ids: Vec<i64> = command.folders.iter().map(|f| f.0).collect();
        ids.sort_unstable();
        Some((command.id, ids))
    }

    #[test]
    fn a_hide_takes_the_folders_inside_that_still_show() {
        assert_eq!(of(&folders(&[], &[]), 5, true), Some(("hide", vec![5])));
        assert_eq!(
            of(&folders(&[], &[]), 2, true),
            Some(("hide", vec![2, 3, 4]))
        );
        assert_eq!(
            of(&folders(&[4], &[]), 1, true),
            Some(("hide", vec![1, 2, 3]))
        );
        // A folder without mail is only the way to the ones inside it.
        assert_eq!(of(&folders(&[], &[2]), 2, true), Some(("hide", vec![3, 4])));
    }

    #[test]
    fn a_show_brings_what_is_inside_and_what_is_around() {
        let all = [1, 2, 3, 4];
        assert_eq!(
            of(&folders(&all, &[]), 3, true),
            Some(("show", vec![1, 2, 3]))
        );
        assert_eq!(
            of(&folders(&all, &[]), 2, true),
            Some(("show", vec![1, 2, 3, 4]))
        );
        assert_eq!(of(&folders(&[3, 4], &[]), 3, true), Some(("show", vec![3])));
        // Clients has no mail and nothing in it shows, so it is hidden too.
        assert_eq!(
            of(&folders(&[3, 4], &[2]), 2, true),
            Some(("show", vec![3, 4]))
        );
    }

    #[test]
    fn a_new_folder_goes_in_a_folder_that_shows_and_takes_one() {
        let mut all = folders(&[4], &[2]);
        all[4].rights.add_folder = false;
        let rows = mailbox::rows(&all);
        // Also in Clients, which has no mail, and where the provider cannot hide. Not in the
        // hidden Zen, and not in Receipts, which takes none.
        let places: Vec<_> = (0..rows.len())
            .filter_map(|at| {
                commands(&rows, at, false, false, false, false)
                    .into_iter()
                    .next()
            })
            .map(|c| (c.id, c.folders[0].0))
            .collect();
        assert_eq!(places, [("create", 1), ("create", 2), ("create", 3)]);
    }

    /// Each folder in Proton's "Folders" is hidden.
    #[test]
    fn a_new_folder_goes_in_a_top_folder_without_mail_that_shows_nothing() {
        let all = folders(&[2, 3, 4], &[1]);
        let rows = mailbox::rows(&all);
        assert!(rows.iter().any(|r| r.label == "Work" && r.hidden));
        let places: Vec<_> = (0..rows.len())
            .filter_map(|at| create(&rows, at))
            .map(|c| c.folders[0].0)
            .collect();
        assert_eq!(places, [5, 1]);
    }

    #[test]
    fn no_new_folder_in_trash_or_spam() {
        for (role, name) in [(FolderRole::Trash, "Trash"), (FolderRole::Spam, "Spam")] {
            let mut top = folder(1, None, name);
            top.role = Some(role);
            let all = [top, folder(2, Some(1), "Old"), folder(3, Some(2), "Older")];
            let rows = mailbox::rows(&all);
            assert!(rows.iter().any(|row| row.label == "Older"));
            for at in 0..rows.len() {
                assert_eq!(
                    commands(&rows, at, false, false, false, false),
                    [],
                    "{}",
                    rows[at].label
                );
            }
        }
    }

    #[test]
    fn a_folder_with_the_right_can_get_a_new_name_and_another_place() {
        let mut all = folders(&[4], &[2]);
        all[4].rights.rename = false;
        let rows = mailbox::rows(&all);
        let with = |id, renames, moves| -> Vec<i64> {
            (0..rows.len())
                .flat_map(|at| commands(&rows, at, renames, moves, true, true))
                .filter(|c| c.id == id)
                .map(|c| c.folders[0].0)
                .collect()
        };
        // Also Clients, which has no mail, and the hidden Zen. Not Receipts, which has not the right.
        assert_eq!(with("rename", true, false), [1, 2, 3, 4]);
        assert_eq!(with("move", false, true), [1, 2, 3, 4]);
        assert!(with("rename", false, true).is_empty());
        assert!(with("move", true, false).is_empty());
    }

    #[test]
    fn a_folder_can_move_into_the_inbox_and_into_a_folder_that_takes_one() {
        let special = |id, name, role| Folder {
            role: Some(role),
            ..folder(id, None, name)
        };
        let mut all = folders(&[4], &[2]);
        all[4].rights.add_folder = false;
        all.push(special(7, "INBOX", FolderRole::Inbox));
        all.push(special(8, "Sent", FolderRole::Sent));
        let places = |all: &[Folder]| -> Vec<i64> {
            let rows = mailbox::rows(all);
            (0..rows.len())
                .filter_map(|at| place(&rows, at, all))
                .map(|id| id.0)
                .collect()
        };
        assert_eq!(places(&all), [7, 1, 2, 3]);
        all[5].rights.add_folder = false;
        assert_eq!(places(&all), [1, 2, 3]);
    }

    #[test]
    fn a_folder_with_the_right_can_be_deleted_once() {
        let special = |id, name, role| Folder {
            role: Some(role),
            ..folder(id, None, name)
        };
        let of = |all: &[Folder], deletes| -> Vec<(i64, Vec<i64>)> {
            let rows = mailbox::rows(all);
            (0..rows.len())
                .flat_map(|at| {
                    let id = rows[at].folder.map_or(-1, |f| f.id.0);
                    let commands = commands(&rows, at, false, false, false, deletes).into_iter();
                    commands.map(move |c| (id, c))
                })
                .filter(|(_, c)| c.id == "delete")
                .map(|(id, c)| (id, c.folders.iter().map(|f| f.0).collect()))
                .collect()
        };
        let mut all = folders(&[4], &[2]);
        all.push(special(7, "INBOX", FolderRole::Inbox));
        all.push(special(8, "Trash", FolderRole::Trash));
        all.push(folder(9, Some(8), "Old"));
        // Also Clients, which has no mail, and the hidden Zen. Nothing in Trash, and no system folder.
        let whole = |ids: &[i64]| ids.iter().map(|id| (*id, vec![*id])).collect::<Vec<_>>();
        assert_eq!(of(&all, true), whole(&[5, 1, 2, 3, 4]));
        assert!(of(&all, false).is_empty());

        // Work can only be read, so the menu says it. Receipts takes mail, but cannot be deleted.
        all[0].rights = FolderRights {
            add_mail: false,
            remove_mail: false,
            add_folder: false,
            rename: false,
            delete: false,
        };
        all[4].rights.delete = false;
        let mut found = whole(&[1, 2, 3, 4]);
        found[0].1.clear();
        assert_eq!(of(&all, true), found);
    }

    #[test]
    fn a_folder_in_trash_can_go_for_good_with_all_that_is_in_it() {
        let special = |id, name, role| Folder {
            role: Some(role),
            ..folder(id, None, name)
        };
        let mut all = folders(&[], &[]);
        all.push(special(7, "INBOX", FolderRole::Inbox));
        all.push(special(8, "Trash", FolderRole::Trash));
        all.push(special(9, "Spam", FolderRole::Spam));
        all.push(folder(10, Some(8), "Old"));
        all.push(folder(11, Some(10), "June"));
        all.push(folder(12, Some(8), "More"));
        all.push(folder(13, Some(9), "In spam"));
        let of = |all: &[Folder], can| -> Vec<i64> {
            let rows = mailbox::rows(all);
            let commands = (0..rows.len()).filter_map(|at| delete_forever(&rows, at, can));
            let mut ids: Vec<i64> = commands.map(|c| c.folders[0].0).collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!(of(&all, true), [10, 11, 12]);
        assert!(of(&all, false).is_empty());
        // June has to stay, and Old with it.
        all[9].rights.delete = false;
        assert_eq!(of(&all, true), [12]);
    }

    #[test]
    fn hyperbox_deletes_a_folder_for_good_where_the_client_can() {
        let account = |backend| {
            let mut account =
                crate::service::google_account("me@example.com".into(), "Work".into(), 1);
            if let Some(backend) = backend {
                account.mail.backend = backend;
            }
            account
        };
        assert!(deletes_forever(&account(Some(MailBackend::Graph))));
        assert!(!deletes_forever(&account(Some(MailBackend::GmailRest))));
        let mut imap = account(None);
        assert!(!deletes_forever(&imap), "Gmail over IMAP");
        imap.semantics = MailSemantics::folders();
        assert!(deletes_forever(&imap));
        let mut demo = account(Some(MailBackend::GmailRest));
        demo.settings = serde_json::json!({ "demo": true });
        assert!(deletes_forever(&demo));
    }

    #[test]
    fn no_command_where_nothing_is_possible() {
        assert_eq!(of(&folders(&[], &[]), 5, false), None);
        // Without mail, and nothing inside.
        assert_eq!(of(&folders(&[], &[5]), 5, true), None);
        let mut inbox = folder(1, None, "INBOX");
        inbox.role = Some(FolderRole::Inbox);
        let promotions = Folder {
            remote_id: "CATEGORY_PROMOTIONS".into(),
            ..folder(2, None, "Promotions")
        };
        let folders = [inbox, promotions];
        let rows = mailbox::rows(&folders);
        for at in 0..rows.len() {
            assert_eq!(
                commands(&rows, at, true, true, true, true),
                [],
                "{}",
                rows[at].label
            );
        }
    }

    #[test]
    fn a_row_with_the_mail_of_one_folder_can_become_read() {
        let roles = [
            (1, FolderRole::Inbox),
            (2, FolderRole::Sent),
            (3, FolderRole::Drafts),
            (4, FolderRole::Archive),
            (5, FolderRole::Spam),
            (6, FolderRole::Trash),
            (7, FolderRole::Starred),
        ];
        let mut folders: Vec<Folder> = roles
            .into_iter()
            .map(|(id, role)| Folder {
                role: Some(role),
                ..folder(id, None, "x")
            })
            .collect();
        folders.push(Folder {
            remote_id: "CATEGORY_PROMOTIONS".into(),
            ..folder(8, None, "Promotions")
        });
        folders.push(folder(9, None, "Receipts"));
        folders.push(Folder {
            holds_mail: false,
            ..folder(10, None, "Work")
        });
        let of = |archive: Option<&Folder>| {
            let rows = mailbox::rows(&folders);
            let commands = rows.iter().filter_map(|row| read(row, &folders, archive));
            commands.map(|c| c.folders[0].0).collect::<Vec<_>>()
        };
        assert_eq!(of(Some(&folders[3])), [1, 2, 4, 5, 6, 8, 9]);
        // Archive lists the folder that the person chose, or mail of many folders (Gmail).
        assert_eq!(of(Some(&folders[8])), [1, 2, 9, 5, 6, 8, 9]);
        assert_eq!(of(None), [1, 2, 5, 6, 8, 9]);
    }

    #[test]
    fn only_trash_and_spam_can_be_emptied() {
        let mut folders = vec![
            Folder {
                role: Some(FolderRole::Trash),
                ..folder(1, None, "Deleted")
            },
            Folder {
                role: Some(FolderRole::Spam),
                ..folder(2, None, "Junk")
            },
            folder(3, Some(1), "Old"),
            folder(4, None, "Receipts"),
        ];
        let of = |folders: &[Folder]| {
            let rows = mailbox::rows(folders);
            let commands = rows.iter().filter_map(|row| empty(row, folders));
            commands.map(|c| (c.id, c.folders[0].0)).collect::<Vec<_>>()
        };
        let mut found = of(&folders);
        found.sort_unstable();
        assert_eq!(found, [("empty", 1), ("empty", 2)]);

        folders[0].rights.remove_mail = false;
        assert_eq!(of(&folders), [("empty", 2)]);
    }
}
