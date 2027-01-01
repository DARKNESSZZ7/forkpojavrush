//! `Updates`: a QML singleton with the update state for Settings › About, the rail's More dot,
//! the More menu and the palette (artboard Updates). A worker
//! thread does the checks and downloads: Velopack for a release that updates itself
//! (`updater.rs`), one request to GitHub's latest release for a package install, nothing for a
//! source build (`install.rs`).
//!
//! `state` is one of: "unsupported" (source build), "idle", "checking" (the person asked),
//! "downloading", "available" (found, not installing by itself), "ready" (downloaded, installs at
//! quit), "failed" (a check the person asked for failed), "installed" (a package manager put a
//! newer version on disk: P4). Background failures never change the state; they set
//! `lastCheckFailed`.

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        // "selfUpdating" (the AppImage, the macOS app), "package" or "source".
        #[qproperty(QString, kind, READ, CONSTANT)]
        #[qproperty(QString, state, READ, NOTIFY)]
        // The new version ("0.2.0"); empty when none is known.
        #[qproperty(QString, new_version, READ, NOTIFY, cxx_name = "newVersion")]
        // Its download size in bytes; 0 when unknown.
        #[qproperty(f64, new_size, READ, NOTIFY, cxx_name = "newSize")]
        // Its release date (ISO 8601, a package install only); empty when unknown.
        #[qproperty(QString, released, READ, NOTIFY)]
        // Its release notes: a JSON array of the first bullet lines.
        #[qproperty(QString, new_notes_json, READ, NOTIFY, cxx_name = "newNotesJson")]
        // 0–1 while downloading.
        #[qproperty(f64, progress, READ, NOTIFY)]
        // The last good check, ms since the epoch; 0 for never.
        #[qproperty(f64, last_checked, READ, NOTIFY, cxx_name = "lastChecked")]
        // When the next automatic check runs, ms since the epoch; 0 when none is planned.
        #[qproperty(f64, next_check, READ, NOTIFY, cxx_name = "nextCheck")]
        // The last automatic check did not finish (U9).
        #[qproperty(bool, last_check_failed, READ, NOTIFY, cxx_name = "lastCheckFailed")]
        // A ready update installs when Hyperbox quits (false: only "Restart to update" installs it).
        #[qproperty(bool, installs_on_quit, READ, NOTIFY, cxx_name = "installsOnQuit")]
        // The person left the nightly builds, and the stable release is too old for the mail data:
        // the next one installs. The state is "idle".
        #[qproperty(bool, waits_for_stable, READ, NOTIFY, cxx_name = "waitsForStable")]
        // A package install: the packager's text, the update command, the Version tag, the source.
        #[qproperty(QString, explanation, READ, CONSTANT)]
        #[qproperty(QString, command, READ, CONSTANT)]
        #[qproperty(QString, package_label, READ, CONSTANT, cxx_name = "packageLabel")]
        #[qproperty(QString, package_source, READ, CONSTANT, cxx_name = "packageSource")]
        type Updates = super::UpdatesRust;

        /// "Check for updates": a check now, with the result shown (U3).
        #[qinvokable]
        #[cxx_name = "checkNow"]
        fn check_now(self: &Updates);
        /// "Update now": download the update that was found (U15 → U4).
        #[qinvokable]
        #[cxx_name = "downloadNow"]
        fn download_now(self: &Updates);
        /// The two switches of Settings › About, and the last check that QML kept between runs.
        #[qinvokable]
        #[cxx_name = "setSettings"]
        fn set_settings(self: &Updates, check_automatically: bool, install_automatically: bool);
        /// The person follows the nightly builds, or the stable releases. The first call gives the
        /// choice of the last run; a later one is a new choice, and checks its feed at once.
        #[qinvokable]
        #[cxx_name = "followNightly"]
        fn follow_nightly(self: &Updates, nightly: bool);
        #[qinvokable]
        #[cxx_name = "restoreLastChecked"]
        fn restore_last_checked(self: Pin<&mut Updates>, ms: f64);
        /// "Restart to update": the quit that follows applies the update and starts Hyperbox again.
        #[qinvokable]
        #[cxx_name = "prepareRestart"]
        fn prepare_restart(self: &Updates);
        /// A package install: read the marker again for a version the package manager installed.
        #[qinvokable]
        #[cxx_name = "refreshInstalled"]
        fn refresh_installed(self: &Updates);
    }

    impl cxx_qt::Initialize for Updates {}
    impl cxx_qt::Threading for Updates {}
}

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cxx_qt::{CxxQtThread, CxxQtType, Threading};
use cxx_qt_lib::QString;

use crate::install::{self, Kind, kind};
use crate::platform;

/// The release feed is one request; GitHub allows 60 an hour for each address.
const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// The first automatic check waits for the app to settle.
const FIRST_CHECK: Duration = Duration::from_secs(10);
/// The loop looks at the wall clock at least this often. A wait on `Instant` does not count
/// time asleep (macOS, Linux), so a long wait would move the check out by every sleep.
const LOOK: Duration = Duration::from_secs(10 * 60);
/// A check the person asked for shows its spinner at least this long, so the answer does not flash.
const MIN_BUSY: Duration = Duration::from_millis(600);
/// The latest release of the public repo, for package installs.
const LATEST: &str = "https://api.github.com/repos/daedlock/hyperbox/releases/latest";
/// "What's new" shows at most this many lines.
const NOTE_LINES: usize = 5;

/// Start this program again after the quit: "Restart to update" in a package install (P4), or one
/// that could not start the installer.
static RESTART_SELF: AtomicBool = AtomicBool::new(false);

pub struct UpdatesRust {
    kind: QString,
    state: QString,
    new_version: QString,
    new_size: f64,
    released: QString,
    new_notes_json: QString,
    progress: f64,
    last_checked: f64,
    next_check: f64,
    last_check_failed: bool,
    installs_on_quit: bool,
    waits_for_stable: bool,
    explanation: QString,
    command: QString,
    package_label: QString,
    package_source: QString,
    commands: Mutex<Option<Sender<Command>>>,
}

impl Default for UpdatesRust {
    fn default() -> Self {
        let q = |s: &str| QString::from(s);
        let (kind_name, package) = match kind() {
            Kind::SelfUpdating => ("selfUpdating", None),
            Kind::Package(p) => ("package", Some(p)),
            Kind::Source => ("source", None),
        };
        Self {
            kind: q(kind_name),
            state: q(if kind_name == "source" {
                "unsupported"
            } else {
                "idle"
            }),
            new_version: QString::default(),
            new_size: 0.0,
            released: QString::default(),
            new_notes_json: q("[]"),
            progress: 0.0,
            last_checked: 0.0,
            next_check: 0.0,
            last_check_failed: false,
            installs_on_quit: true,
            waits_for_stable: false,
            explanation: q(package.and_then(|p| p.explanation.as_deref()).unwrap_or("")),
            command: q(package.and_then(|p| p.command.as_deref()).unwrap_or("")),
            package_label: q(package.map(|p| p.label.as_str()).unwrap_or("")),
            package_source: q(package.and_then(|p| p.source.as_deref()).unwrap_or("")),
            commands: Mutex::new(None),
        }
    }
}

enum Command {
    Check {
        asked: bool,
    },
    Download,
    Settings {
        check: bool,
        install: bool,
    },
    Follow {
        nightly: bool,
    },
    RefreshInstalled,
    /// The download thread ended.
    Downloaded {
        ok: bool,
    },
}

/// What the worker tells the object. Each field that is `Some` changes.
#[derive(Default)]
struct Report {
    state: Option<&'static str>,
    new_version: Option<String>,
    new_size: Option<f64>,
    released: Option<String>,
    notes: Option<Vec<String>>,
    progress: Option<f64>,
    last_checked: Option<f64>,
    next_check: Option<f64>,
    last_check_failed: Option<bool>,
    installs_on_quit: Option<bool>,
    waits_for_stable: Option<bool>,
}

/// How long the update loop waits before it looks again: until `due`, at most `LOOK`. A clock
/// set back would put `due` more than one interval away; it comes back to one interval.
fn next_wait(now: f64, due: &mut f64) -> Duration {
    *due = due.min(now + INTERVAL.as_millis() as f64);
    Duration::from_millis((*due - now).max(0.0) as u64).min(LOOK)
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

impl cxx_qt::Initialize for qobject::Updates {
    fn initialize(self: Pin<&mut Self>) {
        if matches!(kind(), Kind::Source) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        *self
            .rust()
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(tx.clone());
        let qt = self.qt_thread();
        let spawned = std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || {
                platform::current().lower_priority();
                Worker::new(qt, tx).run(rx);
            });
        if let Err(e) = spawned {
            log::warn!("no update checks: {e}");
        }
    }
}

impl qobject::Updates {
    fn send(&self, command: Command) {
        if let Some(tx) = self
            .rust()
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = tx.send(command);
        }
    }

    fn check_now(&self) {
        self.send(Command::Check { asked: true });
    }

    fn download_now(&self) {
        self.send(Command::Download);
    }

    fn set_settings(&self, check_automatically: bool, install_automatically: bool) {
        self.send(Command::Settings {
            check: check_automatically,
            install: install_automatically,
        });
    }

    fn follow_nightly(&self, nightly: bool) {
        self.send(Command::Follow { nightly });
    }

    fn restore_last_checked(mut self: Pin<&mut Self>, ms: f64) {
        if ms > self.last_checked {
            self.as_mut().rust_mut().last_checked = ms;
            self.last_checked_changed();
        }
    }

    fn prepare_restart(&self) {
        match kind() {
            #[cfg(feature = "updater")]
            Kind::SelfUpdating => crate::updater::set_on_quit(crate::updater::OnQuit::Restart),
            Kind::Package(_) => start_after_quit(),
            _ => {}
        }
    }

    fn refresh_installed(&self) {
        self.send(Command::RefreshInstalled);
    }

    fn apply(mut self: Pin<&mut Self>, report: Report) {
        macro_rules! set {
            ($field:ident, $value:expr, $signal:ident) => {
                if let Some(value) = $value {
                    self.as_mut().rust_mut().$field = value;
                    self.as_mut().$signal();
                }
            };
        }
        set!(
            new_version,
            report.new_version.map(|v| QString::from(v.as_str())),
            new_version_changed
        );
        set!(new_size, report.new_size, new_size_changed);
        set!(
            released,
            report.released.map(|v| QString::from(v.as_str())),
            released_changed
        );
        set!(
            new_notes_json,
            report
                .notes
                .map(|n| QString::from(serde_json::to_string(&n).unwrap_or_default().as_str())),
            new_notes_json_changed
        );
        set!(progress, report.progress, progress_changed);
        set!(last_checked, report.last_checked, last_checked_changed);
        set!(next_check, report.next_check, next_check_changed);
        set!(
            last_check_failed,
            report.last_check_failed,
            last_check_failed_changed
        );
        set!(
            installs_on_quit,
            report.installs_on_quit,
            installs_on_quit_changed
        );
        set!(
            waits_for_stable,
            report.waits_for_stable,
            waits_for_stable_changed
        );
        // Last: a new state means the facts above are current.
        set!(state, report.state.map(QString::from), state_changed);
    }
}

pub fn start_after_quit() {
    RESTART_SELF.store(true, Ordering::Relaxed);
}

/// After the event loop: starts this program again once this process has ended (the D-Bus name is
/// free by then), if it was asked to.
pub fn after_quit() {
    if !RESTART_SELF.load(Ordering::Relaxed) {
        return;
    }
    let exe = platform::current().executable();
    // Linux says this of a program whose file was replaced, as a package manager does.
    let exe = exe.strip_suffix(" (deleted)").unwrap_or(&exe);
    let mut waiter = waiter(exe);
    let spawned = waiter
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Err(e) = spawned {
        log::error!("cannot start Hyperbox again: {e}");
    }
}

/// A small program that waits for the end of this process and then starts `exe`.
#[cfg(unix)]
fn waiter(exe: &str) -> std::process::Command {
    let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec \"$2\"";
    let mut command = std::process::Command::new("/bin/sh");
    command.args(["-c", script, "sh", &std::process::id().to_string(), exe]);
    command
}
#[cfg(windows)]
fn waiter(exe: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    // The path goes in the environment: PowerShell would read it as code in the command.
    let script = format!(
        "Wait-Process -Id {} -ErrorAction SilentlyContinue; Start-Process -FilePath $env:HYPERBOX_START",
        std::process::id()
    );
    let mut command = std::process::Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .env("HYPERBOX_START", exe)
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    command
}

enum Answer {
    Newest,
    /// `waitsForStable`
    Waits,
    Found(Found),
}

/// The version to install next, from either source.
struct Found {
    version: String,
    size: u64,
    released: String,
    notes: Vec<String>,
}

struct Worker {
    qt: CxxQtThread<qobject::Updates>,
    commands: Sender<Command>,
    check_automatically: bool,
    install_automatically: bool,
    /// The person pressed "Update now": the update installs at quit whatever the switch says.
    asked_install: bool,
    /// The update is on disk (a release that updates itself).
    downloaded: bool,
    /// The version that downloads to take the place of the one on disk.
    next: Option<Found>,
    downloading: Arc<AtomicBool>,
    found: Option<String>,
    /// The feed the person follows; `None` until QML gave the choice of the last run.
    nightly: Option<bool>,
    /// The person changed the feed while a version of the old one was downloading.
    download_is_stale: bool,
}

impl Worker {
    fn new(qt: CxxQtThread<qobject::Updates>, commands: Sender<Command>) -> Self {
        Self {
            qt,
            commands,
            check_automatically: true,
            install_automatically: true,
            asked_install: false,
            downloaded: false,
            next: None,
            downloading: Arc::new(AtomicBool::new(false)),
            found: None,
            nightly: None,
            download_is_stale: false,
        }
    }

    fn report(&self, report: Report) -> bool {
        self.qt.queue(move |u| u.apply(report)).is_ok()
    }

    fn run(mut self, rx: Receiver<Command>) {
        self.start();
        // The next check on the wall clock, in ms since the epoch.
        let mut due = now_ms() + FIRST_CHECK.as_millis() as f64;
        loop {
            let wait = next_wait(now_ms(), &mut due);
            let planned = if self.check_automatically { due } else { 0.0 };
            self.report(Report {
                next_check: Some(planned),
                ..Report::default()
            });
            match rx.recv_timeout(wait) {
                Ok(Command::Check { asked }) => self.check(asked),
                Ok(Command::Download) => {
                    self.asked_install = true;
                    self.download();
                }
                Ok(Command::Settings { check, install }) => self.settings(check, install, &mut due),
                Ok(Command::Follow { nightly }) => self.follow(nightly),
                Ok(Command::RefreshInstalled) => self.refresh_installed(),
                Ok(Command::Downloaded { ok }) => self.downloaded(ok),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if now_ms() < due {
                        continue;
                    }
                    if self.check_automatically {
                        self.check(false);
                    }
                    self.refresh_installed();
                    due = now_ms() + INTERVAL.as_millis() as f64;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// A release that downloaded an update in an earlier run shows it as ready at once.
    fn start(&mut self) {
        if let Some(version) = pending() {
            self.downloaded = true;
            self.found = Some(version.clone());
            self.report(Report {
                state: Some("ready"),
                new_version: Some(version),
                installs_on_quit: Some(self.installs()),
                ..Report::default()
            });
        }
        self.refresh_installed();
    }

    fn settings(&mut self, check: bool, install: bool, due: &mut f64) {
        let check_turned_on = check && !self.check_automatically;
        let install_changed = install != self.install_automatically;
        self.check_automatically = check;
        self.install_automatically = install;
        if check_turned_on {
            *due = now_ms();
        }
        if !install_changed || !matches!(kind(), Kind::SelfUpdating) {
            return;
        }
        self.set_on_quit();
        if self.downloaded {
            self.report(Report {
                installs_on_quit: Some(self.installs()),
                ..Report::default()
            });
        } else if self.downloading.load(Ordering::Relaxed) {
            // Off during a download: it ends in the background and waits; the page shows U15.
            if !install && !self.asked_install {
                self.report(Report {
                    state: Some("available"),
                    ..Report::default()
                });
            }
        } else if install && self.found.is_some() {
            self.download();
        }
    }

    fn follow(&mut self, nightly: bool) {
        let before = self.nightly.replace(nightly);
        follow_nightly(nightly);
        // At the start, a nightly build can wait on disk for a person who chose Stable.
        let unwanted = |found: &String| !nightly && hyperbox_core::is_nightly(found);
        let changed = match before {
            Some(before) => before != nightly,
            None => self.downloaded && self.found.as_ref().is_some_and(unwanted),
        };
        if !changed || !matches!(kind(), Kind::SelfUpdating) {
            return;
        }
        if self.downloading.load(Ordering::Relaxed) {
            // Velopack cannot stop a download: `downloaded` starts again with the new feed.
            self.download_is_stale = true;
            self.report(Report {
                state: Some("checking"),
                ..Report::default()
            });
        } else {
            self.start_again();
        }
    }

    /// Forgets what the old feed gave, and checks the new one.
    fn start_again(&mut self) {
        discard_pending();
        self.download_is_stale = false;
        self.downloaded = false;
        self.next = None;
        self.asked_install = false;
        self.found = None;
        self.set_on_quit();
        self.check(true);
    }

    /// The update on disk installs when Hyperbox quits.
    fn installs(&self) -> bool {
        let gave_up = |version: &String| installs_only_when_asked(version);
        (self.install_automatically || self.asked_install)
            && !self.found.as_ref().is_some_and(gave_up)
    }

    #[cfg(feature = "updater")]
    fn set_on_quit(&self) {
        use crate::updater::{OnQuit, set_on_quit};
        set_on_quit(if self.install_automatically || self.asked_install {
            OnQuit::Apply
        } else {
            OnQuit::Keep
        });
    }
    #[cfg(not(feature = "updater"))]
    fn set_on_quit(&self) {}

    fn check(&mut self, asked: bool) {
        if self.downloading.load(Ordering::Relaxed) {
            return;
        }
        if self.downloaded {
            return self.check_for_next();
        }
        let started = Instant::now();
        if asked {
            self.report(Report {
                state: Some("checking"),
                ..Report::default()
            });
        }
        let result = match kind() {
            Kind::SelfUpdating => check_self_update(),
            Kind::Package(_) => check_github().map(|f| f.map_or(Answer::Newest, Answer::Found)),
            Kind::Source => return,
        };
        if asked {
            std::thread::sleep(MIN_BUSY.saturating_sub(started.elapsed()));
        }
        match result {
            Ok(answer @ (Answer::Newest | Answer::Waits)) => {
                self.found = None;
                self.report(Report {
                    state: Some("idle"),
                    last_checked: Some(now_ms()),
                    last_check_failed: Some(false),
                    waits_for_stable: Some(matches!(answer, Answer::Waits)),
                    ..Report::default()
                });
            }
            Ok(Answer::Found(found)) => {
                if self.found.as_ref() != Some(&found.version) {
                    hyperbox_analytics::record(hyperbox_analytics::Event::Update {
                        step: hyperbox_analytics::UpdateStep::Found,
                        to_version: hyperbox_analytics::Version::parse(&found.version),
                        stage: None,
                    });
                }
                self.found = Some(found.version.clone());
                let report = Report {
                    new_version: Some(found.version),
                    new_size: Some(found.size as f64),
                    released: Some(found.released),
                    notes: Some(found.notes),
                    last_checked: Some(now_ms()),
                    last_check_failed: Some(false),
                    waits_for_stable: Some(false),
                    ..Report::default()
                };
                let self_updating = matches!(kind(), Kind::SelfUpdating);
                let metered = self_updating && metered();
                if self_updating && self.install_automatically && !metered {
                    self.report(report);
                    self.download();
                } else {
                    self.report(Report {
                        state: Some("available"),
                        ..report
                    });
                }
            }
            Err(e) => {
                log::warn!("update check failed: {e}");
                // Once per run: an offline laptop fails at every check.
                static TOLD: AtomicBool = AtomicBool::new(false);
                if !TOLD.swap(true, Ordering::Relaxed) {
                    hyperbox_analytics::record(hyperbox_analytics::Event::Update {
                        step: hyperbox_analytics::UpdateStep::Failed,
                        to_version: None,
                        stage: Some(hyperbox_analytics::UpdateStage::Check),
                    });
                }
                self.report(Report {
                    state: asked.then_some("failed"),
                    last_check_failed: Some(!asked),
                    ..Report::default()
                });
            }
        }
    }

    /// A downloaded update can wait for days, and it can be the one that does not install. A newer
    /// one takes its place; until it is complete, the page shows the one on disk.
    fn check_for_next(&mut self) {
        if !(self.install_automatically || self.asked_install) || metered() {
            return;
        }
        match check_self_update() {
            Ok(Answer::Found(next)) if self.found.as_ref() != Some(&next.version) => {
                self.next = Some(next);
                self.fetch();
            }
            Ok(_) => {}
            Err(e) => log::warn!("update check failed: {e}"),
        }
    }

    /// The download runs on its own thread, so the switches still answer while it runs.
    fn download(&mut self) {
        if !matches!(kind(), Kind::SelfUpdating) || self.downloading.load(Ordering::Relaxed) {
            return;
        }
        if self.downloaded {
            self.set_on_quit();
            self.report(Report {
                state: Some("ready"),
                installs_on_quit: Some(self.installs()),
                ..Report::default()
            });
            return;
        }
        self.report(Report {
            state: Some("downloading"),
            progress: Some(0.0),
            ..Report::default()
        });
        self.fetch();
    }

    fn fetch(&mut self) {
        self.downloading.store(true, Ordering::Relaxed);
        let qt = self.qt.clone();
        let downloading = self.downloading.clone();
        let done = self.commands.clone();
        std::thread::spawn(move || {
            platform::current().lower_priority();
            let result = download_update(qt);
            downloading.store(false, Ordering::Relaxed);
            if let Err(e) = &result {
                log::warn!("the download failed: {e}");
            }
            let _ = done.send(Command::Downloaded { ok: result.is_ok() });
        });
    }

    /// A download ended. Installing automatically, or asked with "Update now": ready (U5). With the
    /// switch turned off meanwhile: it waits on disk and the page keeps "available" (U15). A failed
    /// download is quiet: it shows as U9 and starts again at the next check.
    fn downloaded(&mut self, ok: bool) {
        if self.download_is_stale {
            return self.start_again();
        }
        let mut report = Report::default();
        if let Some(next) = self.next.take() {
            if ok {
                self.found = Some(next.version.clone());
                report = Report {
                    new_version: Some(next.version),
                    new_size: Some(next.size as f64),
                    notes: Some(next.notes),
                    ..report
                };
            } else if pending().is_some() {
                // The one on disk still installs.
                return;
            } else {
                self.downloaded = false;
                self.found = None;
            }
        }
        if !ok {
            hyperbox_analytics::record(hyperbox_analytics::Event::Update {
                step: hyperbox_analytics::UpdateStep::Failed,
                to_version: self
                    .found
                    .as_deref()
                    .and_then(hyperbox_analytics::Version::parse),
                stage: Some(hyperbox_analytics::UpdateStage::Download),
            });
            self.report(Report {
                state: Some(if self.found.is_some() && !self.install_automatically {
                    "available"
                } else {
                    "idle"
                }),
                progress: Some(0.0),
                last_check_failed: Some(true),
                ..Report::default()
            });
            return;
        }
        self.downloaded = true;
        self.set_on_quit();
        let install = self.install_automatically || self.asked_install;
        self.report(Report {
            state: Some(if install { "ready" } else { "available" }),
            progress: Some(1.0),
            installs_on_quit: Some(self.installs()),
            ..report
        });
    }

    /// P4: the package manager installed a newer version than the one running.
    fn refresh_installed(&mut self) {
        let Kind::Package(_) = kind() else { return };
        if let Some(version) = install::installed_package_version()
            && install::is_newer(&version, hyperbox_core::version())
        {
            self.report(Report {
                state: Some("installed"),
                new_version: Some(version),
                ..Report::default()
            });
        }
    }
}

#[cfg(feature = "updater")]
fn metered() -> bool {
    crate::updater::metered()
}
#[cfg(not(feature = "updater"))]
fn metered() -> bool {
    false
}

#[cfg(feature = "updater")]
use crate::updater::{discard_pending, follow_nightly, installs_only_when_asked, pending};
#[cfg(not(feature = "updater"))]
fn discard_pending() {}
#[cfg(not(feature = "updater"))]
fn follow_nightly(_nightly: bool) {}
#[cfg(not(feature = "updater"))]
fn installs_only_when_asked(_version: &str) -> bool {
    false
}
#[cfg(not(feature = "updater"))]
fn pending() -> Option<String> {
    None
}

#[cfg(feature = "updater")]
fn check_self_update() -> Result<Answer, String> {
    use crate::updater::Checked;
    Ok(match crate::updater::check()? {
        Checked::Newest => Answer::Newest,
        Checked::Waits => Answer::Waits,
        Checked::Found(f) => Answer::Found(Found {
            version: f.version,
            size: f.size,
            released: String::new(),
            notes: install::note_lines(&f.notes, NOTE_LINES),
        }),
    })
}
#[cfg(not(feature = "updater"))]
fn check_self_update() -> Result<Answer, String> {
    Ok(Answer::Newest)
}

#[cfg(feature = "updater")]
fn download_update(qt: CxxQtThread<qobject::Updates>) -> Result<(), String> {
    crate::updater::download(move |percent| {
        let progress = f64::from(percent.clamp(0, 100)) / 100.0;
        let _ = qt.queue(move |u| {
            u.apply(Report {
                progress: Some(progress),
                ..Report::default()
            })
        });
    })
}
#[cfg(not(feature = "updater"))]
fn download_update(_qt: CxxQtThread<qobject::Updates>) -> Result<(), String> {
    Err("no updater".into())
}

/// A package install: GitHub's latest release, one request. Errors carry no URL.
fn check_github() -> Result<Option<Found>, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("no runtime: {e}"))?;
    let body = runtime.block_on(async {
        let client = reqwest::Client::builder()
            .user_agent(format!("Hyperbox/{}", hyperbox_core::version()))
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| "the HTTP client did not start".to_owned())?;
        let response = client
            .get(LATEST)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|_| "GitHub did not answer".to_owned())?;
        if !response.status().is_success() {
            return Err(format!("GitHub answered {}", response.status().as_u16()));
        }
        response
            .text()
            .await
            .map_err(|_| "GitHub's answer did not arrive".to_owned())
    })?;
    latest_from_json(&body, hyperbox_core::version())
}

/// The newer release in GitHub's `releases/latest` answer, if it is newer than `current`.
fn latest_from_json(body: &str, current: &str) -> Result<Option<Found>, String> {
    #[derive(serde::Deserialize)]
    struct Release {
        tag_name: String,
        #[serde(default)]
        published_at: Option<String>,
        #[serde(default)]
        body: Option<String>,
    }
    let release: Release =
        serde_json::from_str(body).map_err(|_| "GitHub's answer is not a release".to_owned())?;
    if !install::is_newer(&release.tag_name, current) {
        return Ok(None);
    }
    Ok(Some(Found {
        version: release.tag_name.trim_start_matches('v').to_owned(),
        size: 0,
        released: release.published_at.unwrap_or_default(),
        notes: install::note_lines(release.body.as_deref().unwrap_or(""), NOTE_LINES),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_follows_the_wall_clock() {
        let hour = 3_600_000.0;
        let start = 1_000_000_000.0;
        let mut due = start + 6.0 * hour;
        // Awake: the loop looks again after at most `LOOK`, and waits the rest exactly.
        assert_eq!(next_wait(start, &mut due), LOOK);
        assert_eq!(next_wait(due - 1000.0, &mut due), Duration::from_secs(1));
        // After a sleep past the due time the check is due at once.
        assert_eq!(next_wait(start + 20.0 * hour, &mut due), Duration::ZERO);
        // A clock set back a day keeps the check within one interval.
        let mut due = start + 6.0 * hour;
        assert_eq!(next_wait(start - 24.0 * hour, &mut due), LOOK);
        assert_eq!(due, start - 18.0 * hour);
    }

    #[test]
    fn a_newer_release_is_found() {
        let body =
            r#"{"tag_name":"v0.2.0","published_at":"2026-11-28T10:00:00Z","body":"- One\n- Two"}"#;
        let found = latest_from_json(body, "0.1.0").unwrap().unwrap();
        assert_eq!(found.version, "0.2.0");
        assert_eq!(found.released, "2026-11-28T10:00:00Z");
        assert_eq!(found.notes, vec!["One", "Two"]);
    }

    #[test]
    fn the_same_or_older_release_is_not() {
        assert!(
            latest_from_json(r#"{"tag_name":"v0.1.0"}"#, "0.1.0")
                .unwrap()
                .is_none()
        );
        assert!(
            latest_from_json(r#"{"tag_name":"v0.0.9"}"#, "0.1.0")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_release_without_notes_or_date_is_found() {
        let found = latest_from_json(r#"{"tag_name":"0.2.0","body":null}"#, "0.1.0")
            .unwrap()
            .unwrap();
        assert_eq!(found.version, "0.2.0");
        assert_eq!(found.released, "");
        assert!(found.notes.is_empty());
    }

    #[test]
    fn a_tag_that_is_not_a_version_is_not_newer() {
        assert!(
            latest_from_json(r#"{"tag_name":"nightly"}"#, "0.1.0")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn bad_answers_are_errors_without_urls() {
        for body in ["", "{}", "<html>rate limited</html>", r#"{"tag_name":5}"#] {
            let error = latest_from_json(body, "0.1.0").err().unwrap();
            assert!(!error.contains("http"), "{error}");
        }
    }
}
