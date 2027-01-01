//! `set_folders` and `folders()`: the Folder that each one is in, and what the server says
//! about it.
use std::collections::HashMap;

use hyperbox_core::contract::model::Folder;
use hyperbox_core::contract::source::FolderRights;

use super::*;

/// A Folder in the one with the id `parent`.
fn inside(parent: &str, remote_id: &str, name: &str) -> RemoteFolder {
    RemoteFolder {
        parent: Some(parent.into()),
        ..folder(remote_id, name, None)
    }
}

fn store() -> (SqliteStore, AccountId) {
    let mut store = SqliteStore::in_memory().unwrap();
    let account = store.add_account(&imap_account(1)).unwrap();
    (store, account)
}

/// The server's id of each Folder and of its parent, in the order of the list.
fn tree(folders: &[Folder]) -> Vec<(&str, Option<&str>)> {
    let ids: HashMap<FolderId, &str> = folders.iter().map(|f| (f.id, &*f.remote_id)).collect();
    folders
        .iter()
        .map(|f| (&*f.remote_id, f.parent.map(|p| ids[&p])))
        .collect()
}

#[test]
fn a_folder_keeps_its_parent_and_what_the_server_says() {
    let (mut store, account) = store();
    let list = [
        // Before its parent.
        inside("work", "clients", "Clients"),
        RemoteFolder {
            holds_mail: false,
            order: Some(7),
            ..folder("work", "Work", None)
        },
        RemoteFolder {
            hidden: true,
            rights: FolderRights {
                add_mail: false,
                delete: false,
                ..FolderRights::all()
            },
            ..folder("INBOX", "Inbox", Some(FolderRole::Inbox))
        },
    ];

    let saved = store.set_folders(account, &list).unwrap();

    assert_eq!(
        tree(&saved),
        [("clients", Some("work")), ("work", None), ("INBOX", None)]
    );
    for (folder, remote) in saved.iter().zip(&list) {
        assert_eq!(folder.name, remote.name);
        assert_eq!(folder.role, remote.role);
        assert_eq!(folder.holds_mail, remote.holds_mail);
        assert_eq!(folder.hidden, remote.hidden);
        assert_eq!(folder.order, remote.order);
        assert_eq!(folder.rights, remote.rights);
    }
    assert_eq!(store.folders(account).unwrap(), saved);
    assert_eq!(
        store.set_folders(account, &list).unwrap(),
        saved,
        "the same list again: the same rows"
    );

    // Each value also changes in a row that is there, and back.
    let plain = list
        .clone()
        .map(|f| RemoteFolder::new(f.remote_id, f.name, f.role));
    let changed = store.set_folders(account, &plain).unwrap();
    let expected: Vec<Folder> = saved
        .iter()
        .map(|f| Folder {
            parent: None,
            holds_mail: true,
            hidden: false,
            order: None,
            rights: FolderRights::all(),
            ..f.clone()
        })
        .collect();
    assert_eq!(changed, expected);
    assert_eq!(store.folders(account).unwrap(), expected);
    store.set_folders(account, &list).unwrap();
    assert_eq!(store.folders(account).unwrap(), saved);
}

#[test]
fn a_parent_can_change_and_go() {
    let (mut store, account) = store();
    let mut set = |list: &[RemoteFolder]| {
        let saved = store.set_folders(account, list).unwrap();
        assert_eq!(store.folders(account).unwrap().len(), saved.len());
        let mut listed = store.folders(account).unwrap();
        listed.sort_by_key(|f| saved.iter().position(|s| s.id == f.id));
        assert_eq!(listed, saved);
        saved
    };
    let (work, home) = (folder("work", "Work", None), folder("home", "Home", None));
    let first = set(&[work.clone(), home.clone(), inside("work", "2026", "2026")]);
    let moved = set(&[work, home.clone(), inside("home", "2026", "2026")]);
    assert_eq!(moved[2].id, first[2].id);
    assert_eq!(moved[2].parent, Some(first[1].id));

    // The server took "Home" away and still names it as the parent.
    let alone = set(&[inside("home", "2026", "2026")]);
    assert_eq!(alone[0].id, first[2].id);
    assert_eq!(alone[0].parent, None);

    let again = set(&[home.clone(), inside("home", "2026", "2026")]);
    assert_eq!(again[1].parent, Some(again[0].id));
    let top = set(&[home, folder("2026", "2026", None)]);
    assert_eq!(top[1].parent, None);
}

#[test]
fn a_circle_has_no_parents() {
    let (mut store, account) = store();
    let list = [
        inside("a", "below", "Below"),
        inside("c", "a", "A"),
        inside("a", "b", "B"),
        inside("b", "c", "C"),
        inside("self", "self", "Self"),
        inside("below", "deep", "Deep"),
    ];
    let saved = store.set_folders(account, &list).unwrap();
    assert_eq!(
        tree(&saved),
        [
            ("below", Some("a")),
            ("a", None),
            ("b", None),
            ("c", None),
            ("self", None),
            ("deep", Some("below")),
        ]
    );
    assert_eq!(store.folders(account).unwrap(), saved);
}

#[test]
fn a_folder_that_the_list_has_twice_keeps_its_parent() {
    let (mut store, account) = store();
    let list = [
        folder("work", "Work", None),
        inside("work", "clients", "Clients"),
        inside("clients", "north", "North"),
        inside("clients", "north", "North"),
        inside("work", "clients", "Clients"),
    ];
    store.set_folders(account, &list).unwrap();
    assert_eq!(
        tree(&store.folders(account).unwrap()),
        [
            ("work", None),
            ("clients", Some("work")),
            ("north", Some("clients")),
        ]
    );
}

/// The server can send any list. Each Folder keeps the parent it names, except when that is not
/// in the list or when the Folder is in a circle.
#[test]
fn any_list_of_parents_ends_at_the_top() {
    let (mut store, account) = store();
    let mut seed: u64 = 11;
    let mut random = |below: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % below
    };
    let mut circles = 0;
    for _ in 0..200 {
        let size = 1 + random(12);
        // One name in twelve is of no Folder in the list.
        let above: Vec<usize> = (0..size).map(|_| random(size + 1)).collect();
        let list: Vec<RemoteFolder> = above
            .iter()
            .enumerate()
            .map(|(i, above)| inside(&above.to_string(), &i.to_string(), "Folder"))
            .collect();
        let saved = store.set_folders(account, &list).unwrap();
        for (i, folder) in saved.iter().enumerate() {
            let mut at = i;
            let in_circle = (0..size).any(|_| {
                at = above.get(at).copied().unwrap_or(size);
                at == i
            });
            let expected = saved.get(above[i]).filter(|_| !in_circle).map(|f| f.id);
            assert_eq!(folder.parent, expected, "folder {i} of {above:?}");
            circles += usize::from(in_circle);
        }
        assert_eq!(store.folders(account).unwrap().len(), size);
    }
    assert!(circles > 100, "only {circles} folders in a circle");
}

#[test]
fn an_account_goes_with_its_folders_in_folders() {
    let (mut store, account) = store();
    let list = [
        inside("work", "clients", "Clients"),
        folder("work", "Work", None),
        inside("clients", "north", "North"),
    ];
    store.set_folders(account, &list).unwrap();
    store.remove_account(account).unwrap();
    let left: i64 = store
        .conn
        .query_row("SELECT count(*) FROM folders", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}
