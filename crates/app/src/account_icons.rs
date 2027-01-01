//! An account's icon (AccountMark README): one icon from the Lucide library (ISC, its license in
//! `data/lucide/LICENSE`), saved in the account's settings with its path data, so the rail, the
//! sidebar and the list draw it with no library at hand. The library itself is read only when the
//! picker searches it. No icon chosen: the account's first letter.

use std::sync::OnceLock;

use hyperbox_core::contract::model::Account;
use serde_json::{Value, json};

/// The library as `tools/lucide_icons.py` writes it: `[name, tags, path]` per icon.
const LIBRARY: &str = include_str!("../data/lucide/icons.json");

/// The icons the picker suggests before a search, in its order (AccountIconPicker README).
pub const SUGGESTED: [&str; 23] = [
    "house",
    "briefcase",
    "heart",
    "user",
    "users",
    "building-2",
    "graduation-cap",
    "code",
    "globe",
    "shopping-bag",
    "plane",
    "book-open",
    "landmark",
    "rocket",
    "camera",
    "music",
    "gamepad-2",
    "coffee",
    "leaf",
    "dumbbell",
    "star",
    "mail",
    "calendar",
];

/// The most icons one search answers with: six rows of the picker's grid.
const MOST: usize = 48;

struct Icon {
    name: String,
    tags: String,
    path: String,
}

fn library() -> &'static [Icon] {
    static ICONS: OnceLock<Vec<Icon>> = OnceLock::new();
    ICONS.get_or_init(|| {
        let rows: Vec<(String, String, String)> =
            serde_json::from_str(LIBRARY).expect("the bundled icon library is valid JSON");
        rows.into_iter()
            .map(|(name, tags, path)| Icon { name, tags, path })
            .collect()
    })
}

/// The path data of the icon `name`, if the library has it.
pub fn path(name: &str) -> Option<&'static str> {
    library()
        .iter()
        .find(|i| i.name == name)
        .map(|i| i.path.as_str())
}

/// The name people read: "graduation-cap" is "Graduation cap"; a version suffix goes
/// ("gamepad-2" is "Gamepad").
pub fn label(name: &str) -> String {
    let words: Vec<&str> = name
        .split('-')
        .filter(|w| !w.chars().all(|c| c.is_ascii_digit()))
        .collect();
    let mut text = words.join(" ");
    if let Some(first) = text.get(..1) {
        text = first.to_uppercase() + &text[1..];
    }
    text
}

fn entry(icon: &Icon) -> Value {
    json!({ "name": icon.name, "label": label(&icon.name), "path": icon.path })
}

/// `[{name, label, path}]`: the suggested icons for an empty query, else the icons whose name or
/// tags hold every word of it, best first (the name starts with the query, then the name holds
/// it, then a tag), at most [`MOST`].
pub fn search(query: &str) -> Value {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Value::Array(
            SUGGESTED
                .iter()
                .filter_map(|n| library().iter().find(|i| i.name == *n))
                .map(entry)
                .collect(),
        );
    }
    let words: Vec<&str> = query.split_whitespace().collect();
    let joined = words.join("-");
    let mut found: Vec<(u8, &Icon)> = library()
        .iter()
        .filter_map(|icon| {
            let text = format!("{} {}", icon.name.replace('-', " "), icon.tags);
            if !words.iter().all(|w| text.contains(w)) {
                return None;
            }
            let rank = if icon.name.starts_with(&joined) {
                0
            } else if icon.name.contains(&joined) {
                1
            } else {
                2
            };
            Some((rank, icon))
        })
        .collect();
    found.sort_by_key(|(rank, icon)| (*rank, icon.name.len()));
    Value::Array(
        found
            .into_iter()
            .take(MOST)
            .map(|(_, i)| entry(i))
            .collect(),
    )
}

/// The first letter of the account's name in upper case, else of its address: the mark when no
/// icon is chosen.
pub fn letter(account: &Account) -> String {
    let first = |text: &str| text.chars().find(|c| c.is_alphanumeric());
    first(&account.name)
        .or_else(|| first(&account.address))
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default()
}

/// `{icon, iconPath, letter}` of the account, for QML: the chosen icon's name and path data
/// (empty with none) and the letter.
pub fn mark(account: &Account) -> (String, String, String) {
    let icon = &account.settings["icon"];
    let name = icon["name"].as_str().unwrap_or_default().to_string();
    let saved = icon["path"].as_str().unwrap_or_default().to_string();
    (name, saved, letter(account))
}

/// The account's settings with `name` as its icon, or with no icon when `name` is empty. `None`
/// when the library has no icon of that name.
pub fn with_icon(settings: &Value, name: &str) -> Option<Value> {
    let mut settings = settings.clone();
    if !settings.is_object() {
        settings = json!({});
    }
    if name.is_empty() {
        settings.as_object_mut()?.remove("icon");
    } else {
        settings["icon"] = json!({ "name": name, "path": path(name)? });
    }
    Some(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_library_holds_every_suggested_icon() {
        assert!(library().len() > 1500);
        for name in SUGGESTED {
            assert!(path(name).is_some(), "{name}");
        }
        assert_eq!(search("").as_array().unwrap().len(), SUGGESTED.len());
    }

    #[test]
    fn a_path_never_starts_a_part_with_a_relative_move() {
        // Joined parts: a leading `m` would be relative to the previous part's end.
        for icon in library() {
            assert!(
                !icon.path.starts_with('m') && !icon.path.contains(" m"),
                "{}",
                icon.name
            );
        }
    }

    #[test]
    fn search_finds_names_first_then_tags() {
        let found = search("book");
        let names: Vec<&str> = found
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names[0], "book");
        assert!(names.contains(&"book-open"));
        assert!(names.len() <= MOST);
        // "home" is a tag of house.
        let home = search("Home");
        assert!(
            home.as_array()
                .unwrap()
                .iter()
                .any(|e| e["name"] == "house")
        );
        assert!(search("zzzz qq").as_array().unwrap().is_empty());
    }

    #[test]
    fn labels_read_as_words() {
        assert_eq!(label("graduation-cap"), "Graduation cap");
        assert_eq!(label("gamepad-2"), "Gamepad");
        assert_eq!(label("house"), "House");
    }

    #[test]
    fn an_icon_is_saved_with_its_path_and_removed_with_an_empty_name() {
        let settings = json!({ "sync_days": 30 });
        let with = with_icon(&settings, "house").unwrap();
        assert_eq!(with["sync_days"], 30);
        assert_eq!(with["icon"]["name"], "house");
        assert_eq!(with["icon"]["path"], path("house").unwrap());
        let without = with_icon(&with, "").unwrap();
        assert_eq!(without, settings);
        assert!(with_icon(&settings, "no-such-icon").is_none());
    }
}
