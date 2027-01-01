//! A tree of labels on the fake Gmail API, for the tests that change the paths in it.

use std::collections::BTreeMap;

use super::FakeMailbox;

/// The id of a label in these tests is its first path, with points.
pub fn add(fake: &FakeMailbox, path: &str) {
    let (id, mut mailbox) = (path.replace('/', "."), fake.mailbox());
    let name = [("name".to_owned(), path.into())];
    mailbox
        .label_settings
        .insert(id.clone(), name.into_iter().collect());
    mailbox.labels.insert(id);
}

/// "Work" with `inside` labels in it, and labels that look almost the same.
pub fn fake(inside: usize) -> FakeMailbox {
    let fake = FakeMailbox::start();
    (1..=inside).for_each(|n| add(&fake, &path("Work", n)));
    for other in ["Work", "Workshop", "Workshop/1", "Clients"] {
        add(&fake, other);
    }
    fake
}

/// Each third label is one level deeper.
pub fn path(root: &str, n: usize) -> String {
    let inside = if n.is_multiple_of(3) { "01/" } else { "" };
    format!("{root}/{inside}{n:02}")
}

/// The names on the server, by id.
pub fn names(fake: &FakeMailbox) -> BTreeMap<String, String> {
    let mailbox = fake.mailbox();
    let name = |id: &String| (id.clone(), mailbox.label_name(id).to_owned());
    mailbox.labels.iter().map(name).collect()
}

/// Checks that "Work" and all labels inside have the path `root`, and that the others have theirs.
#[track_caller]
pub fn check(fake: &FakeMailbox, root: &str) {
    check_names(names(fake), root);
}

/// [`check`] for the names from another place.
#[track_caller]
pub fn check_names(names: BTreeMap<String, String>, root: &str) {
    for (id, name) in names {
        let id = id.replace('.', "/");
        let inside = id == "Work" || id.starts_with("Work/");
        let want = if inside {
            id.replacen("Work", root, 1)
        } else {
            id
        };
        assert_eq!(name, want);
    }
}

/// How many labels inside have the new path.
pub fn moved(fake: &FakeMailbox, root: &str) -> usize {
    let root = format!("{root}/");
    names(fake)
        .values()
        .filter(|name| name.starts_with(&root))
        .count()
}

/// The changes that the server was asked for.
pub fn patches(fake: &FakeMailbox) -> usize {
    fake.mailbox().count("PATCH labels/*")
}
