//! A `MailSource` that wraps another one passes `apply_all` on. With the default of the contract
//! it would cut each group into single calls, and nothing else would show that.

use std::path::Path;

/// Each `impl MailSource for …` block of the crates: its name and its text.
fn sources(dir: &Path, found: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                sources(&path, found);
            }
        } else if path.extension().is_some_and(|end| end == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            for block in text.split("\nimpl MailSource for ").skip(1) {
                let block = block.split("\n}\n").next().unwrap_or(block);
                let name = block.split_whitespace().next().unwrap_or_default();
                found.push((name.to_owned(), block.to_owned()));
            }
        }
    }
}

#[test]
fn a_wrapper_passes_groups_on() {
    let mut found = Vec::new();
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    sources(crates, &mut found);
    let wraps = |(_, block): &&(String, String)| block.contains(".apply(action)");
    let wrappers: Vec<_> = found.iter().filter(wraps).collect();
    let mut names: Vec<&str> = wrappers.iter().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Appends", "Held", "Staged", "Watched"]);
    for (name, block) in wrappers {
        assert!(
            block.contains(".apply_all(actions, priority)"),
            "{name} cuts each group into single calls"
        );
    }
}
