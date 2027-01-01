#pragma once

#include <cstddef>
#include <cstdint>

#include <QtCore/QString>

#include "rust/cxx.h"

// A thumbnail of a file on this computer as PNG bytes (attachments.md "Thumbnails"): an image
// scaled to cover 400 × 280 px, or the first page of a PDF 320 px wide. Empty when the file does
// not read. Blocking: call it off the GUI thread.
rust::Vec<std::uint8_t> hyperbox_app_thumbnail(const QString &path, bool pdf);

// The text of a PDF on this computer, page after page, at most `max_chars` characters (it stops
// at the page that reaches them). Empty when the file does not read or has no text (a scan, a
// locked file). Blocking: call it off the GUI thread.
rust::String hyperbox_app_pdf_text(const QString &path, std::size_t max_chars);

// The person's Downloads folder; empty when the system has none.
QString hyperbox_app_download_dir();

// Records the time of the person's last key, click, wheel or touch in the app, for the
// background download (it pauses for 5 s after input). Call on the GUI thread once the
// QGuiApplication exists.
void hyperbox_app_watch_input();

// Milliseconds since the last input or the start of the watch; 0 without a watch (tools and
// tests), so nothing downloads ahead there.
std::uint64_t hyperbox_app_quiet_ms();
