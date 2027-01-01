//! A run that the system ends: it asks the process to stop (a shutdown, a logout, `kill`), or
//! the desktop's display server is gone. The app does not get to its quit then, and it did not
//! crash: the run ends here as a clean one, or the usage report would count a crash at the next
//! start (docs/adr/0026).

/// The system ends this run now: `why` is for the log. It may be called on any thread, and
/// waits for the disk only (at most half a second). A window that does not answer is a real
/// fault, also when the system ends it: its mark and its stack stay for the next start.
pub fn ended(why: &str) {
    if crate::diagnostics::hanging() {
        log::warn!("{why}, and the window does not answer");
        return;
    }
    log::info!("{why}: Hyperbox ends");
    crate::analytics::ended_by_system();
    crate::diagnostics::ended();
}

/// Windows ends the session (`cpp/taskbar.cpp`, on the GUI thread); the process may end as soon
/// as this returns.
#[cfg(windows)]
#[unsafe(no_mangle)]
extern "C" fn hyperbox_session_ended() {
    ended("the Windows session ends");
}

#[cfg(unix)]
pub use unix::{lost_display, watch_signals};

#[cfg(unix)]
mod unix {
    use std::io::{self, Read};
    use std::os::fd::IntoRawFd;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::sync::atomic::{AtomicI32, Ordering};

    use libc::c_int;

    /// The signals that ask a process to end, with their names for the log.
    const ASKS: [(c_int, &str); 3] = [
        (libc::SIGTERM, "SIGTERM"),
        (libc::SIGHUP, "SIGHUP"),
        (libc::SIGINT, "SIGINT"),
    ];

    /// Where the handler writes the signal's number.
    static ASKED: AtomicI32 = AtomicI32::new(-1);

    /// Ends the run as a clean one when a signal asks for it; the process then ends by that
    /// signal, as it did without this. Call once in `main`.
    pub fn watch_signals() {
        if let Err(e) = watch() {
            log::warn!("a signal that ends Hyperbox counts as a crash: {e}");
        }
    }

    fn watch() -> io::Result<()> {
        let (mut asked, handler) = UnixStream::pair()?;
        // A full socket must not hold a handler.
        handler.set_nonblocking(true)?;
        std::thread::Builder::new()
            .name("signals".into())
            .spawn(move || {
                let mut signal = [0];
                if asked.read_exact(&mut signal).is_ok() {
                    end(c_int::from(signal[0]));
                }
            })?;
        ASKED.store(handler.into_raw_fd(), Ordering::Relaxed);
        for (signal, _) in ASKS {
            // SAFETY: the handler makes one signal-safe call. A signal that is ignored (`nohup`)
            // stays ignored.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut action) != 0
                    || action.sa_sigaction == libc::SIG_IGN
                {
                    continue;
                }
                action.sa_sigaction = on_signal as *const () as libc::sighandler_t;
                action.sa_flags = libc::SA_RESTART;
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
        Ok(())
    }

    extern "C" fn on_signal(signal: c_int) {
        let number = signal as u8;
        // SAFETY: `write` is signal-safe; the socket stays open as long as the process.
        unsafe {
            libc::write(
                ASKED.load(Ordering::Relaxed),
                std::ptr::from_ref(&number).cast(),
                1,
            )
        };
    }

    fn end(signal: c_int) {
        let name = ASKS.iter().find(|(s, _)| *s == signal).map_or("", |a| a.1);
        super::ended(name);
        // SAFETY: the default action of these signals ends the process.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }

    /// Qt's last message before it ends the process because the display server is gone (its
    /// Wayland and X11 plugins call `exit`). A Wayland compositor that still runs closed only
    /// Hyperbox's connection: that is a fault of the app, and stays a crash.
    pub fn lost_display(message: &str) {
        let wayland = message.starts_with("The Wayland connection broke");
        if (wayland && !compositor_runs()) || message.starts_with("The X11 connection broke") {
            super::ended("the display server is gone");
        }
    }

    fn compositor_runs() -> bool {
        let name = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
        let folder = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default();
        // An absolute name replaces the folder.
        UnixStream::connect(Path::new(&folder).join(name)).is_ok()
    }
}
