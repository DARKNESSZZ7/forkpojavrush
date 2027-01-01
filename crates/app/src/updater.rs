//! Updates of a release through Velopack (docs/adr/0017): the AppImage on Linux, the app bundle
//! on macOS. Only a release that `vpk pack` made has an install context (the AppImage's
//! `usr/bin/UpdateNix`, `usr/bin/sq.version` and `$APPIMAGE`; the bundle's `UpdateMac`); a
//! source build or a package has none, and then nothing here does anything.
//!
//! A person follows the stable releases or the nightly builds (Settings › General). Each has its
//! feed, and `updater/choice.rs` says which version comes next. Velopack only compares version
//! numbers, so its own `check_for_updates` is not used: a person who leaves the nightly builds
//! goes back to a stable release, which is an older version.
//!
//! `updates.rs` drives it from its worker thread: a check, a download with progress, and the
//! choice to apply the update when the app quits (with or without starting it again). The new
//! release replaces the old one after the process ends; if the app did not quit cleanly, the
//! next start applies it first.

mod attempts;
mod choice;
mod packages;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use hyperbox_core::profile;
use velopack::locator::{
    LocationContext, VelopackLocator, VelopackLocatorConfig, auto_locate_app_manifest,
};
use velopack::sources::{FileSource, GithubSource, HttpSource, NoneSource, UpdateSource};
use velopack::{HttpOptions, UpdateInfo, UpdateManager, VelopackApp, VelopackAsset};

use crate::service::{Mode, schemas};
use attempts::Step;
use choice::{Choice, Feed, Format, Releases, Running};

/// The public repo whose GitHub releases hold the packages and the feeds. The apps that people
/// have read these addresses: never change them.
const REPO: &str = "https://github.com/daedlock/hyperbox";
/// Another place for the feeds (a folder or a URL), to test an update before a release. The
/// nightly feed is its `nightly` folder.
const FEED_OVERRIDE: &str = "HYPERBOX_UPDATE_FEED";
/// A feed is one small file.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
/// A package on a slow connection: the download ends at some time, and the next check starts it
/// again.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);

struct App {
    /// Installs packages; it has no feed.
    installer: UpdateManager,
    packages: PathBuf,
    /// Where the packages are, when that is not Velopack's own folder (`Platform::update_place`).
    locator: Option<VelopackLocatorConfig>,
    feed_override: Option<String>,
}
/// Set in a release that updates itself.
static APP: OnceLock<App> = OnceLock::new();
/// The person follows the nightly builds.
static NIGHTLY: AtomicBool = AtomicBool::new(false);
/// The update found by the last check, kept for the download, with the feed that has it.
static FOUND: Mutex<Option<(UpdateInfo, Feed)>> = Mutex::new(None);
/// The package that this run downloaded. An older version than this one is only here: Velopack
/// itself looks for newer ones only.
static READY: Mutex<Option<VelopackAsset>> = Mutex::new(None);
static METERED: AtomicBool = AtomicBool::new(false);

/// What happens to a downloaded update when the app quits.
#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
pub enum OnQuit {
    /// It waits ("Install updates automatically" off, and nobody asked).
    Keep = 0,
    /// It replaces the release; the app does not start again.
    Apply = 1,
    /// It replaces the release and starts it ("Restart to update").
    Restart = 2,
}
static ON_QUIT: AtomicU8 = AtomicU8::new(OnQuit::Apply as u8);

/// The answer of the feeds.
pub enum Checked {
    Newest,
    /// The person left the nightly builds, and the stable release cannot read the data of this
    /// one: the next stable release installs.
    Waits,
    Found(Found),
}

/// The version to install next.
pub struct Found {
    pub version: String,
    pub size: u64,
    pub notes: String,
}

/// The desktop's network portal says whether the connection is metered (`service.rs`).
pub fn set_metered(metered: bool) {
    METERED.store(metered, Ordering::Relaxed);
}

pub fn metered() -> bool {
    METERED.load(Ordering::Relaxed)
}

/// The first call in `main()`, before any thread exists. Runs Velopack's install and update
/// hooks (they exit the process), and applies an update that the last run downloaded but did
/// not apply (the app then starts again in its new version). Not called for a package install
/// or a build with `HYPERBOX_DISABLE_AUTOUPDATE=1` (`install.rs`).
///
/// A second start only hands its launch to the Hyperbox that runs. It installs nothing and
/// deletes no package: an install would end that Hyperbox, and its package waits for its quit.
pub fn startup() {
    let Ok(found) = auto_locate_app_manifest(LocationContext::FromCurrentExe) else {
        return;
    };
    let shared = found.get_packages_dir();
    let locator = own_place(&found);
    let Ok(installer) = UpdateManager::new(NoneSource {}, None, locator.clone()) else {
        return;
    };
    let app = App {
        installer,
        packages: match &locator {
            Some(own) => own.PackagesDir.clone(),
            None => shared.clone(),
        },
        locator: locator.clone(),
        feed_override: std::env::var(FEED_OVERRIDE)
            .ok()
            .filter(|feed| !feed.is_empty()),
    };
    follow_nightly(hyperbox_core::is_nightly(hyperbox_core::version()));
    if !is_hook() && in_use() {
        let _ = APP.set(app);
        return;
    }
    let velopack = VelopackApp::build().set_auto_apply_on_startup(installs_at_start(&app));
    // Velopack has the hook only on Windows, where an uninstall runs it.
    #[cfg(windows)]
    let velopack =
        velopack.on_before_uninstall_fast_callback(|_| crate::platform::current().uninstall());
    let mut velopack = match locator {
        Some(own) => velopack.set_locator(own),
        None => velopack,
    };
    velopack.run();
    if app.locator.is_some() {
        crate::platform::current().clean_shared_updates(&shared);
    }
    let _ = APP.set(app);
}

fn own_place(found: &VelopackLocator) -> Option<VelopackLocatorConfig> {
    let place = crate::platform::current().update_place()?;
    let program = found.get_current_bin_dir();
    Some(VelopackLocatorConfig {
        RootAppDir: place.app,
        UpdateExePath: found.get_update_path(),
        PackagesDir: place.packages,
        ManifestPath: program.join("sq.version"),
        CurrentBinaryDir: program,
        IsPortable: found.get_is_portable(),
    })
}

/// Velopack started this process for one step of an install or an uninstall.
fn is_hook() -> bool {
    std::env::args()
        .nth(1)
        .is_some_and(|arg| arg.starts_with("--veloapp-"))
}

fn in_use() -> bool {
    match Mode::real(profile::home()) {
        Mode::Real { data, .. } => crate::instance::is_running(&data),
        Mode::Demo => false,
    }
}

/// Whether a package that the last run downloaded installs now. Velopack does not install one
/// just after an install, nor in a hook: those starts are not counted.
fn installs_at_start(app: &App) -> bool {
    if is_hook() || std::env::var_os("VELOPACK_RESTART").is_some() {
        return true;
    }
    attempts::clear(&attempts_file(), hyperbox_core::version());
    match app.installer.get_update_pending_restart() {
        Some(package) => counted(app, &package, false),
        None => true,
    }
}

fn attempts_file() -> PathBuf {
    profile::home().join("update-attempt")
}

/// Counts an install of `package` and says whether it may run.
fn counted(app: &App, package: &VelopackAsset, asked: bool) -> bool {
    if !crate::platform::current().update_fits(&app.packages.join(&package.FileName)) {
        log::warn!("no space to install Hyperbox {}", package.Version);
        return false;
    }
    let running = hyperbox_core::version();
    match attempts::count(&attempts_file(), running, &package.Version, asked) {
        Step::Install => true,
        Step::DownloadAgain => {
            if let Err(e) = packages::forget(&app.packages, package) {
                log::error!("{e}");
            }
            false
        }
        Step::Leave => false,
    }
}

/// `version` failed to install too often: only "Restart to update" tries again.
pub fn installs_only_when_asked(version: &str) -> bool {
    attempts::exhausted(&attempts_file(), hyperbox_core::version(), version)
}

/// Which feed the next check reads. Until the first call it is the running build's own kind.
pub fn follow_nightly(nightly: bool) {
    NIGHTLY.store(nightly, Ordering::Relaxed);
}

/// This release can update itself: Velopack found its install context.
pub fn active() -> bool {
    APP.get().is_some()
}

/// This is a Setup install, not a portable zip.
pub fn is_installed() -> bool {
    APP.get()
        .is_some_and(|app| !app.installer.get_is_portable())
}

/// The folder of a feed, and of the packages of `version` in it.
fn address(feed_override: Option<&str>, feed: Feed, version: Option<&str>) -> String {
    match (feed_override, feed, version) {
        (Some(base), Feed::Stable, _) => base.to_owned(),
        (Some(base), Feed::Nightly, _) => format!("{}/nightly", base.trim_end_matches('/')),
        (None, Feed::Nightly, _) => format!("{REPO}/releases/download/nightly"),
        (None, Feed::Stable, None) => format!("{REPO}/releases/latest/download"),
        (None, Feed::Stable, Some(version)) => format!("{REPO}/releases/download/v{version}"),
    }
}

fn manager(
    app: &App,
    feed: Feed,
    version: Option<&str>,
    timeout: Duration,
) -> Result<UpdateManager, String> {
    let address = address(app.feed_override.as_deref(), feed, version);
    let source: Box<dyn UpdateSource> = if address.starts_with("http") {
        let options = HttpOptions {
            TimeoutMilliseconds: timeout.as_millis() as u64,
            ..HttpOptions::default()
        };
        Box::new(HttpSource::new_with_options(address, options))
    } else {
        Box::new(FileSource::new(address))
    };
    UpdateManager::new_boxed(source, None, app.locator.clone()).map_err(|e| e.to_string())
}

fn read_feed(app: &App, feed: Feed) -> Result<Releases, String> {
    let assets = manager(app, feed, None, CHECK_TIMEOUT)?
        .get_release_feed()
        .map_err(|e| e.to_string())?;
    Releases::read(feed, assets.Assets)
}

/// The stable releases through GitHub's list of releases, for when the last one has no feed of
/// this system. Velopack sets no time limit for it.
fn read_release_list(app: &App) -> Result<Releases, String> {
    let (answer, answers) = mpsc::channel();
    let locator = app.locator.clone();
    std::thread::spawn(move || {
        let assets = UpdateManager::new(GithubSource::new(REPO, None, false), None, locator)
            .and_then(|manager| manager.get_release_feed())
            .map_err(|e| e.to_string());
        let _ = answer.send(assets);
    });
    let feed = answers
        .recv_timeout(CHECK_TIMEOUT)
        .map_err(|_| "GitHub did not answer")??;
    Releases::read(Feed::Stable, feed.Assets)
}

/// What to install next, for the feed that the person follows.
pub fn check() -> Result<Checked, String> {
    let app = APP.get().ok_or("no updater")?;
    let data = Format::of_this_build();
    let disk = match Mode::real(profile::home()) {
        Mode::Real { data: folder, .. } => data.with_disk(schemas(&folder)),
        Mode::Demo => data,
    };
    let running = Running {
        version: app.installer.get_current_version(),
        data,
        disk,
        package: packages::newest(&app.packages),
    };
    let choice = if NIGHTLY.load(Ordering::Relaxed) {
        running.nightly(read_feed(app, Feed::Nightly), read_feed(app, Feed::Stable))?
    } else {
        let releases = match read_feed(app, Feed::Stable) {
            Err(e) if app.feed_override.is_none() => {
                log::info!("the last release has no feed ({e}); reading the list of releases");
                read_release_list(app)?
            }
            releases => releases?,
        };
        running.stable(&releases)
    };
    let (update, feed) = match choice {
        Choice::Newest => return Ok(Checked::Newest),
        Choice::Waits => return Ok(Checked::Waits),
        Choice::Update(update, feed) => (*update, feed),
    };
    let asset = &update.TargetFullRelease;
    let found = Found {
        version: asset.Version.clone(),
        size: asset.Size,
        // What an older version brought is not new.
        notes: match update.IsDowngrade {
            true => String::new(),
            false => asset.NotesMarkdown.clone(),
        },
    };
    *FOUND.lock().unwrap_or_else(|e| e.into_inner()) = Some((update, feed));
    Ok(Checked::Found(found))
}

/// Downloads the update the last check found; `progress` gets 0–100. A version that was
/// downloaded before stays until the new one is complete.
pub fn download(progress: impl Fn(i16) + Send + 'static) -> Result<(), String> {
    let app = APP.get().ok_or("no updater")?;
    let (update, feed) = FOUND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or("nothing to download")?;
    let target = &update.TargetFullRelease;
    let manager = manager(app, feed, Some(&target.Version), DOWNLOAD_TIMEOUT)?;
    packages::forget(&app.packages, target)?;
    let (tx, rx) = mpsc::channel::<i16>();
    let reporter = std::thread::spawn(move || {
        for p in rx {
            progress(p);
        }
    });
    let result = manager
        .download_updates(&update, Some(tx))
        .map_err(|e| e.to_string());
    let _ = reporter.join();
    result?;
    packages::accept(&app.packages, target)?;
    *READY.lock().unwrap_or_else(|e| e.into_inner()) = Some(target.clone());
    Ok(())
}

/// The package that waits for the quit: the one of this run, else a newer one of an earlier run.
fn waiting(app: &App) -> Option<VelopackAsset> {
    READY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .filter(|package| packages::exists(&app.packages, package))
        .or_else(|| app.installer.get_update_pending_restart())
}

/// The version that is downloaded and waits for the quit, if any.
pub fn pending() -> Option<String> {
    waiting(APP.get()?).map(|package| package.Version)
}

/// Deletes each version that is downloaded and waits: the person now follows the other feed, and
/// Velopack would install it at the quit or at the next start.
pub fn discard_pending() {
    let Some(app) = APP.get() else {
        return;
    };
    *READY.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *FOUND.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let running = app.installer.get_current_version();
    if let Err(e) = packages::remove(&app.packages, |version| *version != running) {
        log::error!("{e}");
    }
}

pub fn set_on_quit(on_quit: OnQuit) {
    ON_QUIT.store(on_quit as u8, Ordering::Relaxed);
}

/// Called as the app quits: a downloaded version replaces the release once this process ends,
/// unless it must wait ("Install updates automatically" off and nobody pressed "Restart to
/// update"). With a restart, Velopack starts the new release when it is done, or this one when
/// the install fails. `false`: the person asked for the restart, and nothing will do it.
pub fn apply_on_quit() -> bool {
    let on_quit = ON_QUIT.load(Ordering::Relaxed);
    let restart = on_quit == OnQuit::Restart as u8;
    let Some(app) = APP.get().filter(|_| on_quit != OnQuit::Keep as u8) else {
        return !restart;
    };
    let Some(package) = waiting(app) else {
        return !restart;
    };
    if !counted(app, &package, restart) {
        return !restart;
    }
    crate::analytics::update_applying(&package.Version);
    let applied =
        app.installer
            .wait_exit_then_apply_updates(&package, true, restart, Vec::<String>::new());
    if let Err(e) = applied {
        log::error!("cannot apply Hyperbox {}: {e}", package.Version);
        return !restart;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The apps that people have read these addresses and this ID; a change cuts them off from
    /// every later version.
    #[test]
    fn the_addresses_never_change() {
        let github = |feed, version| address(None, feed, version);
        assert_eq!(choice::PACK_ID, "Hyperbox");
        assert_eq!(
            github(Feed::Stable, None),
            "https://github.com/daedlock/hyperbox/releases/latest/download"
        );
        assert_eq!(
            github(Feed::Stable, Some("0.1.85")),
            "https://github.com/daedlock/hyperbox/releases/download/v0.1.85"
        );
        for version in [None, Some("0.1.86-nightly.2")] {
            assert_eq!(
                github(Feed::Nightly, version),
                "https://github.com/daedlock/hyperbox/releases/download/nightly"
            );
        }
    }

    #[test]
    fn a_test_feed_has_both_kinds() {
        let local = |feed| address(Some("/feed/"), feed, Some("0.1.85"));
        assert_eq!(local(Feed::Stable), "/feed/");
        assert_eq!(local(Feed::Nightly), "/feed/nightly");
    }
}
