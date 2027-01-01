# 0032: Translations

Date: 2026-12-30. Status: accepted.

## Context
People ask for Hyperbox in their language. Hyperbox must stay as fast and as small as it is, and a new text in the app must not wait for a translation.

## Decision
- **English is the source.** The QML says every text with `qsTr("…")`. English loads nothing.
- **One Qt pack for each language**, `crates/app/i18n/hyperbox_<name>.ts`. The build makes a `.qm` of it with Qt's `lrelease` and puts it in the binary: no download, no server, and the pack always fits the version. Qt reads the pack in place and does not copy it.
- **All packs together take at most 5 MB** (a test checks it).
- **A text with no finished translation shows in English**, so a pull request adds only the English text. Translations follow later.
- **The language is chosen once, before the engine loads the QML**: `HYPERBOX_LANG`, else `language` under `[appearance]` in the settings file, else English. A change needs a restart: a change in the running app runs every text binding again at once, and does not reach a text that a function already made.
- **Only the exact name loads a pack.** A name has its script when the language is written in more than one (`zh_Hant`), so a reader of Traditional Chinese never gets Simplified Chinese.
- **Dates and numbers follow the language**, except when the system has the same language: a person in Mexico keeps Mexican dates in the Spanish pack.
- **A release build stops when `lrelease` is missing.** A development build is then in English, with a warning.
- **`tools/i18n.py check` runs in CI**, also for pull requests from forks: a translation keeps the placeholders (`%1`) and the tags of its text.

## Consequences
- Hyperbox does not follow the system language yet. That comes with the choice in Settings.
- Texts that Rust makes (some errors and notifications) stay English.
- The packs need no font that Hyperbox does not have today: Latin and Cyrillic only. Chinese, Japanese, Korean and Arabic need a decision about fonts first.
