//! The path of a Folder: its own name after the names of the Folders above it, joined with `/`
//! ("Work/Clients"). People read, type and choose a path; the store and the sources know a
//! Folder by its id. On Gmail the path is exactly the name of the label.

use std::collections::{HashMap, HashSet};

use crate::contract::model::{Folder, FolderId};
use crate::contract::source::RemoteFolder;

/// The Folders of one Account or of several, and the path of each.
pub struct Paths<'a> {
    all: &'a [Folder],
    by_id: HashMap<FolderId, &'a Folder>,
}

impl<'a> Paths<'a> {
    pub fn new(all: &'a [Folder]) -> Self {
        Paths {
            all,
            by_id: all.iter().map(|f| (f.id, f)).collect(),
        }
    }

    pub fn of(&self, folder: &Folder) -> String {
        self.names(folder).join("/")
    }

    /// The names in the path of the Folder, its own as the last. A name can contain a `/`.
    pub fn names<'f>(&self, folder: &'f Folder) -> Vec<&'f str>
    where
        'a: 'f,
    {
        let mut names = vec![folder.name.as_str()];
        let mut parent = folder.parent;
        // The contract has no circle. The count only makes sure that this always ends.
        while let Some(above) = parent.and_then(|id| self.by_id.get(&id))
            && names.len() < self.all.len()
        {
            names.push(&above.name);
            parent = above.parent;
        }
        names.reverse();
        names
    }

    /// The Folders that a person means with `typed`. In each Account these are the ones with
    /// this path, or, when it has none, the ones with this own name: "Clients" finds the
    /// "Clients" in "Work" when there is no other at the top level. `A` to `Z` equal `a` to `z`.
    pub fn named(&self, typed: &str) -> Vec<&'a Folder> {
        let mut found: Vec<&Folder> = self
            .all
            .iter()
            .filter(|f| self.of(f).eq_ignore_ascii_case(typed))
            .collect();
        let accounts: HashSet<_> = found.iter().map(|f| f.account).collect();
        found.extend(
            self.all
                .iter()
                .filter(|f| f.name.eq_ignore_ascii_case(typed) && !accounts.contains(&f.account)),
        );
        found
    }
}

/// The path of a Folder called `name` inside `parent`.
pub fn path_in(folders: &[RemoteFolder], parent: Option<&str>, name: &str) -> String {
    let mut names = vec![name];
    let mut above = parent;
    // A list from a server can have a circle.
    while let Some(folder) = above.and_then(|id| folders.iter().find(|f| f.remote_id == id))
        && names.len() <= folders.len()
    {
        names.push(&folder.name);
        above = folder.parent.as_deref();
    }
    names.reverse();
    names.join("/")
}

/// Gives the parents to labels, whose names are complete paths: the parent is the longest label
/// above one that exists ("A" for "A/B/C" without "A/B"), and its own name is the rest ("B/C").
/// Without such a label the name stays complete. So [`Paths::of`] always gives the first name
/// again.
pub fn nest<'a>(labels: impl IntoIterator<Item = &'a mut RemoteFolder>) {
    let labels: Vec<&mut RemoteFolder> = labels.into_iter().collect();
    let ids: HashMap<String, String> = labels
        .iter()
        .map(|label| (label.name.clone(), label.remote_id.clone()))
        .collect();
    for label in labels {
        let above = label.name.rmatch_indices('/').find_map(|(at, _)| {
            let (above, rest) = (&label.name[..at], &label.name[at + 1..]);
            // "Work/" is a label of its own, not one without a name in "Work".
            let id = ids.get(above).filter(|_| !rest.is_empty())?;
            Some((id.clone(), rest.to_owned()))
        });
        if let Some((parent, name)) = above {
            label.parent = Some(parent);
            label.name = name;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::model::AccountId;
    use crate::contract::source::FolderRights;

    fn folder(id: i64, name: &str, parent: Option<i64>) -> Folder {
        Folder {
            id: FolderId(id),
            account: AccountId(1),
            remote_id: format!("Label_{id}"),
            name: name.into(),
            role: None,
            parent: parent.map(FolderId),
            holds_mail: true,
            hidden: false,
            order: None,
            rights: FolderRights::all(),
        }
    }

    /// Labels as Gmail lists them, with their parents.
    fn nested(names: &[&str]) -> Vec<RemoteFolder> {
        let mut labels: Vec<RemoteFolder> = names
            .iter()
            .enumerate()
            .map(|(i, name)| RemoteFolder::new(format!("Label_{i}"), *name, None))
            .collect();
        nest(&mut labels);
        labels
    }

    /// The own name of each label and the place of its parent in the list.
    fn parts(names: &[&str]) -> Vec<(String, Option<usize>)> {
        let labels = nested(names);
        let place = |id: &String| labels.iter().position(|l| l.remote_id == *id).unwrap();
        labels
            .iter()
            .map(|l| (l.name.clone(), l.parent.as_ref().map(place)))
            .collect()
    }

    /// The Folders as the store keeps them.
    fn stored(labels: &[RemoteFolder]) -> Vec<Folder> {
        let place = |id: &String| labels.iter().position(|l| l.remote_id == *id).unwrap();
        labels
            .iter()
            .enumerate()
            .map(|(i, l)| {
                folder(
                    i as i64,
                    &l.name,
                    l.parent.as_ref().map(|p| place(p) as i64),
                )
            })
            .collect()
    }

    #[test]
    fn a_path_has_every_name_from_the_top() {
        let folders = [
            folder(1, "North", Some(3)),
            folder(2, "Work", None),
            folder(3, "Clients", Some(2)),
            folder(4, "a/b", Some(2)),
            folder(5, "Lost", Some(9)),
        ];
        let paths = Paths::new(&folders);
        let shown: Vec<String> = folders.iter().map(|f| paths.of(f)).collect();
        assert_eq!(
            shown,
            [
                "Work/Clients/North",
                "Work",
                "Work/Clients",
                "Work/a/b",
                "Lost"
            ]
        );
    }

    #[test]
    fn a_circle_still_gives_a_path() {
        let folders = [folder(1, "a", Some(2)), folder(2, "b", Some(1))];
        assert_eq!(Paths::new(&folders).of(&folders[0]), "b/a");
        let own = [folder(1, "a", Some(1))];
        assert_eq!(Paths::new(&own).of(&own[0]), "a");
    }

    #[test]
    fn a_typed_name_is_a_path_first_and_else_an_own_name() {
        let mut folders = vec![
            folder(1, "Work", None),
            folder(2, "Clients", Some(1)),
            folder(3, "2026", Some(1)),
            folder(4, "Home", None),
            folder(5, "2026", Some(4)),
            folder(6, "Home", Some(1)),
        ];
        // Another Account with "Clients" at the top level.
        for (id, name, parent) in [(7, "Clients", None), (8, "Clients", Some(7))] {
            folders.push(Folder {
                account: AccountId(2),
                ..folder(id, name, parent)
            });
        }
        let paths = Paths::new(&folders);
        let found = |typed: &str| {
            let mut ids: Vec<i64> = paths.named(typed).iter().map(|f| f.id.0).collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!(found("work/clients"), [2], "a path, in any case");
        assert_eq!(found("Home"), [4], "the path wins over \"Work/Home\"");
        assert_eq!(
            found("2026"),
            [3, 5],
            "no such path: each one with the name"
        );
        assert_eq!(found("Clients"), [2, 7], "each account by its own rule");
        assert_eq!(found("Work/2027"), [0; 0]);
        assert_eq!(found(""), [0; 0]);
    }

    #[test]
    fn a_label_is_in_the_longest_label_above_it() {
        let own = |name: &str, parent| (name.to_owned(), parent);
        assert_eq!(
            parts(&["Work/Clients", "Work", "Work/Clients/North"]),
            [
                own("Clients", Some(1)),
                own("Work", None),
                own("North", Some(0))
            ]
        );
        assert_eq!(
            parts(&["A/B/C", "A"]),
            [own("B/C", Some(1)), own("A", None)],
            "no \"A/B\""
        );
        assert_eq!(
            parts(&["Home/2026", "Work", "Work/2026"]),
            [
                own("Home/2026", None),
                own("Work", None),
                own("2026", Some(1))
            ],
            "no \"Home\""
        );
        assert_eq!(
            parts(&["work", "Work/Clients"]),
            [own("work", None), own("Work/Clients", None)],
            "\"work/Clients\" is not its name"
        );
    }

    #[test]
    fn a_label_keeps_each_slash_that_separates_nothing() {
        let own = |name: &str, parent| (name.to_owned(), parent);
        assert_eq!(
            parts(&["/Work", "Work", "Work/", "Work//", "Work//Clients"]),
            [
                own("/Work", None),
                own("Work", None),
                own("Work/", None),
                own("/", Some(1)),
                own("Clients", Some(2)),
            ]
        );
        assert_eq!(
            parts(&["Work", "Work//Clients"])[1],
            own("/Clients", Some(0))
        );
    }

    #[test]
    fn the_names_from_the_top_give_the_name_of_the_label() {
        // Few letters and many `/`, so that most labels find one above them.
        const LETTERS: [char; 6] = ['/', '/', 'a', 'A', 'é', ' '];
        let mut seed: u64 = 7;
        let mut random = |below: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % below
        };
        let mut children = 0;
        for _ in 0..300 {
            let names: HashSet<String> = (0..random(40))
                .map(|_| (0..random(7)).map(|_| LETTERS[random(6)]).collect())
                .collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let folders = stored(&nested(&names));
            let paths = Paths::new(&folders);
            for (folder, name) in folders.iter().zip(&names) {
                assert_eq!(paths.of(folder), *name);
                children += usize::from(folder.parent.is_some());
            }
        }
        assert!(children > 1000, "only {children} labels in another one");
    }
}
