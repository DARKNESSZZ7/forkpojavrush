//! Every scrolling view is the kit's `ScrollPage` or `ScrollList`: they carry the wheel and
//! touchpad scrolling, the overlay scroll bar and the stop at the ends. A plain `Flickable` or
//! `ListView` has none of them until someone adds each one, and Settings had no bar that way. This
//! test walks the app's and the kit's QML and fails on a plain view, unless the line
//! above it says why it is plain (`// plain view: <why>`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The QML folders of the product (tests and capture drivers may use plain views).
const FOLDERS: &[&str] = &["app/qml", "ui/qml"];

const PLAIN_TYPES: &[&str] = &["Flickable", "ListView", "GridView", "TableView"];

/// The kit's own two, made from the plain types.
const KIT: &[&str] = &[
    "ui/qml/controls/ScrollList.qml",
    "ui/qml/controls/ScrollPage.qml",
];

/// The views that have not moved to the kit's two yet, with how many each file has. Moving one
/// takes it off this list; nothing new goes on it.
const NOT_MOVED: &[(&str, usize)] = &[
    ("app/qml/AccountIconPicker.qml", 1),
    ("app/qml/BookingList.qml", 2),
    ("app/qml/BookingTextArea.qml", 1),
    ("app/qml/CalendarEventAction.qml", 1),
    ("app/qml/CalendarEventEditor.qml", 1),
    ("app/qml/CalendarMonth.qml", 1),
    ("app/qml/CalendarQuickCreate.qml", 1),
    ("app/qml/CalendarWeekSidebar.qml", 1),
    ("app/qml/EventDetailsCard.qml", 1),
    ("app/qml/SignatureCode.qml", 1),
    ("app/qml/SignatureInspector.qml", 1),
    ("app/qml/SignatureWindow.qml", 2),
    ("app/qml/ThemeEditor.qml", 1),
    ("ui/qml/ai/AiLog.qml", 1),
    ("ui/qml/calendar/CalendarDayPanel.qml", 2),
    ("ui/qml/calendar/CalendarRangeView.qml", 1),
    ("ui/qml/mail/AppRail.qml", 1),
    ("ui/qml/mail/FolderPanel.qml", 1),
    ("ui/qml/mail/Rail.qml", 1),
    ("ui/qml/mail/Sidebar.qml", 1),
    ("ui/qml/mail/SnippetPicker.qml", 1),
    ("ui/qml/mail/SyncActivity.qml", 1),
    ("ui/qml/overlays/Autocomplete.qml", 1),
    ("ui/qml/overlays/ComposeForm.qml", 1),
    ("ui/qml/overlays/Menu.qml", 1),
    ("ui/qml/preview/PreviewImage.qml", 1),
    ("ui/qml/preview/PreviewMail.qml", 1),
    ("ui/qml/preview/PreviewPdf.qml", 1),
    ("ui/qml/preview/PreviewText.qml", 1),
    ("ui/qml/screen/OnboardPage.qml", 1),
];

#[test]
fn scrolling_views_are_the_kits() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = BTreeMap::new();
    for file in qml_files(crates) {
        let name = file.strip_prefix(crates).unwrap();
        let name = name.to_string_lossy().replace('\\', "/");
        let lines = plain_views(&std::fs::read_to_string(&file).unwrap());
        if !lines.is_empty() && !KIT.contains(&name.as_str()) {
            found.insert(name, lines);
        }
    }
    let mut problems = Vec::new();
    for (name, lines) in &found {
        let known = NOT_MOVED.iter().find(|(file, _)| file == name);
        let known = known.map_or(0, |(_, count)| *count);
        if lines.len() > known {
            problems.push(format!(
                "{name}: {} plain views (lines {lines:?}), {known} known: use ScrollPage or \
                 ScrollList, or say why not on the line above (// plain view: <why>)",
                lines.len()
            ));
        }
    }
    for (name, known) in NOT_MOVED {
        let count = found.get(*name).map_or(0, Vec::len);
        if count < *known {
            problems.push(format!(
                "{name}: {count} plain views, {known} in NOT_MOVED: lower the count there"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The lines where a plain scrolling view is made (`ListView {`, `contentItem: Flickable {`) with
/// no reason on the line above.
fn plain_views(text: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut previous = "";
    for (index, line) in text.lines().enumerate() {
        let code = line.split("//").next().unwrap_or_default();
        let plain = code.match_indices('{').any(|(at, _)| {
            let made = code[..at]
                .split_whitespace()
                .next_back()
                .unwrap_or_default();
            // `Q.ListView` is the type of a module imported with a name.
            let made = made.rsplit(['.', ':', '{', ';']).next().unwrap_or_default();
            PLAIN_TYPES.contains(&made)
        });
        let reason = previous.trim().strip_prefix("// plain view:");
        if plain && reason.is_none_or(|why| why.trim().is_empty()) {
            found.push(index + 1);
        }
        previous = line;
    }
    found
}

fn qml_files(crates: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut folders: Vec<PathBuf> = FOLDERS.iter().map(|f| crates.join(f)).collect();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|e| e == "qml") {
                files.push(path);
            }
        }
    }
    files
}

#[test]
fn the_check_sees_a_plain_view() {
    let text = "Flickable {\n\
                    contentItem: ListView {\n\
                    Loader { sourceComponent: Q.GridView { } }\n\
                    ScrollList { boundsBehavior: Flickable.StopAtBounds }\n\
                    // ListView { }\n\
                    width: ListView.view.width\n\
                    // plain view: one row that never scrolls\n\
                    ListView {\n\
                    // plain view:\n\
                    ListView {\n";
    assert_eq!(plain_views(text), [1, 2, 3, 10]);
}
