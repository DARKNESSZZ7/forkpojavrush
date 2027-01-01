//! The app follows each appearance change that the desktop's portal reports: the second one too,
//! and with a new read of the settings in the callback, as the app does it. A fake portal on a
//! private bus. Its own test binary: the portal is found through the environment.
#![cfg(target_os = "linux")]

mod support;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use hyperbox_desktop::linux::portal;
use support::Bus;
use zbus::blocking::connection::Builder;
use zbus::zvariant::{OwnedValue, Value};

const PATH: &str = "/org/freedesktop/portal/desktop";
const DARK: u32 = 1;
const LIGHT: u32 = 2;

struct Portal(Arc<AtomicU32>);

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl Portal {
    fn read_one(&self, _namespace: &str, key: &str) -> zbus::fdo::Result<OwnedValue> {
        match key {
            "color-scheme" => Ok(self.0.load(Ordering::SeqCst).into()),
            _ => Err(zbus::fdo::Error::Failed("no such setting".into())),
        }
    }
}

#[test]
fn each_change_is_read_again() {
    let bus = Bus::start();
    // SAFETY: set before any thread starts; this binary has no other test.
    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &bus.address) };
    let scheme = Arc::new(AtomicU32::new(0));
    let desktop = Builder::address(bus.address.as_str())
        .unwrap()
        .serve_at(PATH, Portal(scheme.clone()))
        .unwrap()
        .name("org.freedesktop.portal.Desktop")
        .unwrap()
        .build()
        .unwrap();
    let change = |to: u32| {
        scheme.store(to, Ordering::SeqCst);
        desktop
            .emit_signal(
                None::<&str>,
                PATH,
                "org.freedesktop.portal.Settings",
                "SettingChanged",
                &(
                    "org.freedesktop.appearance",
                    "color-scheme",
                    Value::from(to),
                ),
            )
            .unwrap();
    };

    let (seen, reads) = mpsc::channel();
    let watch = std::thread::spawn(move || {
        portal::watch(|| {
            let scheme = portal::read()
                .expect("the fake portal answers")
                .color_scheme;
            seen.send(scheme).is_ok() && scheme != Some(LIGHT)
        })
    });
    // The watch subscribes on its own thread: send the first change until it hears one.
    let first = (0..50).find_map(|_| {
        change(DARK);
        reads.recv_timeout(Duration::from_millis(100)).ok()
    });
    assert_eq!(first, Some(Some(DARK)), "the first change is read");
    change(LIGHT);
    let deadline = Duration::from_secs(5);
    while reads.recv_timeout(deadline).expect("the watch still runs") != Some(LIGHT) {}
    watch.join().expect("the watch ends").unwrap();
}
