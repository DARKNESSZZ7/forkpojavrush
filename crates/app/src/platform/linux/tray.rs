//! The tray icon on Linux: a StatusNotifierItem over D-Bus (`hyperbox_desktop::linux::tray`), on the
//! service runtime. The item registers with the desktop's watcher off the GUI thread, so it
//! shows later than `start`; a glyph asked for while it started shows then. `available`
//! follows the watcher: false until one holds the item (a bar that starts after Hyperbox at
//! login), and false again while the bar restarts.

use std::sync::{Arc, Mutex};

use cxx_qt::CxxQtThread;
use hyperbox_desktop::linux::tray::{self as sni, TrayAction, TrayIcon, TrayText};

use crate::service::service;
use crate::tray::qobject::Tray;
use crate::tray::{Action, Icon, TrayBackend, Words};

const LOCK: &str = "tray item lock";

/// The item once the desktop shows it, and the glyph it shows, or the one asked for while it
/// starts.
#[derive(Default)]
struct Item {
    tray: Option<sni::Tray>,
    icon: TrayIcon,
}

#[derive(Default)]
pub struct StatusNotifier {
    item: Arc<Mutex<Item>>,
}

impl TrayBackend for StatusNotifier {
    fn start(&mut self, tray: CxxQtThread<Tray>, words: Words, icon: Icon) -> bool {
        let text = TrayText {
            title: words.title,
            open: words.open,
            compose: words.compose,
            quit: words.quit,
        };
        let icon_at_start = sni_icon(icon);
        self.item.lock().expect(LOCK).icon = icon_at_start;
        let item = self.item.clone();
        let choices = tray.clone();
        let shown = tray.clone();
        service().spawn(async move {
            let on_action = move |action: TrayAction| {
                let action = match action {
                    TrayAction::Toggle => Action::Toggle,
                    TrayAction::Open => Action::Open,
                    TrayAction::Compose => Action::Compose,
                    TrayAction::Quit => Action::Quit,
                };
                let _ = choices.queue(move |tray| tray.chose(action));
            };
            let on_shown = move |available: bool| {
                let _ = shown.queue(move |tray| tray.set_available(available));
            };
            let started = match sni::start(text, icon_at_start, on_action, on_shown).await {
                Ok(started) => started,
                Err(e) => {
                    log::warn!("no tray icon: {e}");
                    return;
                }
            };
            let wanted = {
                let mut item = item.lock().expect(LOCK);
                item.tray = Some(started.clone());
                item.icon
            };
            // A change while the icon was starting.
            if wanted != icon_at_start {
                started.show(wanted).await;
            }
        });
        false
    }

    fn set_icon(&mut self, icon: Icon) {
        let icon = sni_icon(icon);
        let mut item = self.item.lock().expect(LOCK);
        item.icon = icon;
        if let Some(tray) = &item.tray {
            service().spawn(tray.show(icon));
        }
    }
}

fn sni_icon(icon: Icon) -> TrayIcon {
    TrayIcon {
        mail_waits: icon.mail_waits,
        dark: icon.dark,
    }
}
