//! Translation packs. The QML says every text with `qsTr("…")` in English; a pack (a Qt `.qm`
//! file, built into the app) replaces the texts it translates, and every other text stays
//! English. English is the source: it loads nothing.
//!
//! The language is chosen once, before the engine loads any QML, and a change applies at the next
//! start: `retranslate()` would run every translation binding again at once, and it cannot reach
//! texts that a JavaScript function already made.

use cxx_qt_lib::QString;

#[cxx_qt::bridge]
mod ffi {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;

        include!("i18n.h");
        /// Installs a pack from bytes that live as long as the app, and makes its language the
        /// one of dates and numbers.
        fn hyperbox_app_install_translation(data: &[u8], name: &QString) -> bool;
        /// The `language` key of the settings file's `[appearance]` group, or an empty string.
        fn hyperbox_app_language_setting(settings_file: &QString) -> String;
    }
}

// `PACKS`: the name and the bytes of each `i18n/hyperbox_<name>.ts` (build.rs). Empty when a
// development build had no `lrelease`: the app is then English only.
include!(concat!(env!("OUT_DIR"), "/translations.rs"));

/// Shows the app in its language: `HYPERBOX_LANG`, else the `language` setting, else English.
/// Call it after the QGuiApplication exists and before the engine loads.
pub fn install() {
    let language = requested().unwrap_or_else(|| {
        let file = hyperbox_core::profile::settings_file();
        ffi::hyperbox_app_language_setting(&QString::from(file.to_string_lossy().as_ref()))
    });
    install_pack(&language);
}

/// For captures, QML tests and benchmarks, the same on every machine: `HYPERBOX_LANG` only.
pub fn install_requested() {
    install_pack(&requested().unwrap_or_default());
}

fn requested() -> Option<String> {
    std::env::var("HYPERBOX_LANG").ok()
}

fn install_pack(language: &str) {
    if language.is_empty() || language == "en" {
        return;
    }
    let Some((name, bytes)) = PACKS.iter().find(|(name, _)| *name == language) else {
        log::warn!("this build has no translation pack {language:?}: the app is in English");
        return;
    };
    if ffi::hyperbox_app_install_translation(bytes, &QString::from(*name)) {
        log::info!("language {name}");
    } else {
        log::error!("Qt does not read the translation pack {name}: the app is in English");
    }
}

#[cfg(test)]
mod tests {
    use super::PACKS;

    /// Every pack is in every download, so together they stay small.
    #[test]
    fn the_packs_stay_small() {
        let total: usize = PACKS.iter().map(|(_, bytes)| bytes.len()).sum();
        assert!(total <= 5 << 20, "the translation packs take {total} bytes");
    }
}
