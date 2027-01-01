//! Popups in a hidden window: they come and leave at once, with no motion.

#[cxx_qt::bridge]
mod ffi {
    unsafe extern "C++" {
        include!("hidden_popups.h");
        fn hyperbox_app_end_hidden_popups();
    }
}

/// Ends the transition of each popup whose window hides or is hidden: it would never end, and keep
/// the app drawing. Call after the QGuiApplication exists, from the GUI thread.
pub fn end_transitions() {
    ffi::hyperbox_app_end_hidden_popups();
}
