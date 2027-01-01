#pragma once

#include <QtCore/QString>

#include <cstdint>

#include "rust/cxx.h"

// Translation packs (`crate::i18n`). GUI thread, after the QGuiApplication exists and before the
// engine loads any QML.

// Shows the app in the language of a Qt pack: `name` is the language ("es", "pt_BR"). `data` lives
// as long as the app: QTranslator keeps a pointer to it. False when `data` is no pack.
bool hyperbox_app_install_translation(rust::Slice<const std::uint8_t> data, const QString &name);

// The `language` key of the `[appearance]` group in the INI settings file, or an empty string.
rust::String hyperbox_app_language_setting(const QString &settingsFile);
