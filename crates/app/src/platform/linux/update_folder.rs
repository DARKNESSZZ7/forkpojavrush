//! Where the updates of the AppImage wait. Velopack's own folder is in `/var/tmp`, often another
//! file system than the AppImage's: the install is then a copy over the app, and a full disk or a
//! power cut leaves a file that does not start. A folder next to the AppImage makes it a rename:
//! the app is always the old version or the new one. It also belongs to this person only.

use std::fs::{self, DirBuilder};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// packaging/install.sh removes it with the app.
const BESIDE_APP: &str = ".hyperbox-updates";
/// For an AppImage in a folder that this person cannot write to.
const IN_HOME: &str = "updates";

/// The first of the two folders that works, made when it is missing.
pub fn choose(appimage: &Path, home: &Path) -> Option<PathBuf> {
    [appimage.parent()?.join(BESIDE_APP), home.join(IN_HOME)]
        .into_iter()
        .find(|folder| readable_pattern(folder) && make_private(folder))
}

/// Velopack looks for its packages with a file pattern that starts with the folder's path: a
/// path with one of the pattern's characters finds nothing, and no update ever installs.
fn readable_pattern(folder: &Path) -> bool {
    folder
        .to_str()
        .is_some_and(|path| !path.contains(['*', '?', '[', ']']))
}

/// A real folder of this person that they can write to. The parent must exist.
fn make_private(folder: &Path) -> bool {
    let _ = DirBuilder::new().mode(0o700).create(folder);
    ours(folder) && access(folder, libc::W_OK | libc::X_OK)
}

fn ours(folder: &Path) -> bool {
    // SAFETY: a plain call that cannot fail.
    let me = unsafe { libc::geteuid() };
    fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir() && m.uid() == me)
}

fn access(path: &Path, mode: libc::c_int) -> bool {
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a NUL-terminated string that lives through the call.
    unsafe { libc::access(path.as_ptr(), mode) == 0 }
}

/// Whether the install of `package` cannot run out of space over the app. On the same file system
/// it is a rename; else the AppImage, about as large as its package, is copied.
pub fn fits(appimage: &Path, package: &Path) -> bool {
    let (Some(folder), Ok(package)) = (appimage.parent(), fs::metadata(package)) else {
        return false;
    };
    let Ok(target) = fs::metadata(folder) else {
        return false;
    };
    target.dev() == package.dev() || free(folder).is_none_or(|free| free > needed(package.len()))
}

fn needed(package: u64) -> u64 {
    package + package / 4
}

/// `None` when the file system does not say: some of the network ones answer with zeros.
fn free(folder: &Path) -> Option<u64> {
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: a NUL-terminated string and room for the answer, read only after a success.
    unsafe {
        if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return None;
        }
        let stats = stats.assume_init();
        (stats.f_blocks > 0).then(|| stats.f_bavail * stats.f_frsize)
    }
}

/// Removes this person's packages from Velopack's own folder, where the versions before this
/// folder left them: a person who goes back to such a version would get the newer one again at
/// its next start.
pub fn clean_shared(folder: &Path) {
    let Some(entries) = ours(folder).then(|| fs::read_dir(folder).ok()).flatten() else {
        return;
    };
    for entry in entries.flatten() {
        let package = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.ends_with(".nupkg"));
        if package && let Err(e) = fs::remove_file(entry.path()) {
            log::warn!("cannot remove an old update package: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn app(root: &Path, folder: &str) -> (PathBuf, PathBuf) {
        let app = root.join(folder).join("Hyperbox.AppImage");
        let home = root.join("home");
        fs::create_dir_all(app.parent().unwrap()).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(&app, "app").unwrap();
        (app, home)
    }

    #[test]
    fn updates_wait_next_to_the_app_and_only_this_person_reads_them() {
        let root = tempfile::tempdir().unwrap();
        let (app, home) = app(root.path(), "My Apps");
        let folder = choose(&app, &home).unwrap();
        assert_eq!(folder, root.path().join("My Apps/.hyperbox-updates"));
        let made = fs::metadata(&folder).unwrap();
        assert_eq!(made.permissions().mode() & 0o777, 0o700);
        assert_eq!(made.dev(), fs::metadata(&app).unwrap().dev());
        assert_eq!(choose(&app, &home).unwrap(), folder, "and the next start");
    }

    #[test]
    fn a_folder_that_velopack_cannot_search_is_not_used() {
        let root = tempfile::tempdir().unwrap();
        for name in ["Apps [new]", "what?", "a*b"] {
            let (app, home) = app(root.path(), name);
            assert_eq!(choose(&app, &home).unwrap(), home.join("updates"));
        }
        let (app, _) = app(root.path(), "x[1]");
        assert_eq!(choose(&app, app.parent().unwrap()), None);
    }

    #[test]
    fn a_read_only_folder_a_link_and_a_file_are_not_used() {
        let root = tempfile::tempdir().unwrap();
        let (linked, home) = app(root.path(), "linked");
        std::os::unix::fs::symlink(&home, linked.with_file_name(BESIDE_APP)).unwrap();
        assert_eq!(choose(&linked, &home).unwrap(), home.join("updates"));
        let (blocked, _) = app(root.path(), "blocked");
        fs::write(blocked.with_file_name(BESIDE_APP), "").unwrap();
        assert_eq!(choose(&blocked, &home).unwrap(), home.join("updates"));
        assert_eq!(choose(&blocked, &root.path().join("missing")), None);
        // SAFETY: a plain call. Root writes everywhere, so it cannot see the last case.
        if unsafe { libc::geteuid() } != 0 {
            let (locked, _) = app(root.path(), "locked");
            let folder = locked.parent().unwrap();
            fs::set_permissions(folder, fs::Permissions::from_mode(0o555)).unwrap();
            assert_eq!(choose(&locked, &home).unwrap(), home.join("updates"));
            fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn an_install_that_is_a_rename_always_fits() {
        let root = tempfile::tempdir().unwrap();
        let (app, home) = app(root.path(), "apps");
        let package = home.join("package.nupkg");
        fs::write(&package, "package").unwrap();
        assert!(fits(&app, &package));
        assert!(!fits(&app, &home.join("gone.nupkg")));
        assert!(needed(100) > 100);
        assert!(free(root.path()).unwrap() > 0);
    }

    #[test]
    fn the_old_folder_loses_its_packages_only() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("packages");
        fs::create_dir(&old).unwrap();
        for name in ["Hyperbox-0.1.90-full.nupkg", ".betaId"] {
            fs::write(old.join(name), "").unwrap();
        }
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&old, &link).unwrap();
        clean_shared(&link);
        assert!(old.join("Hyperbox-0.1.90-full.nupkg").exists());
        clean_shared(&old);
        assert!(!old.join("Hyperbox-0.1.90-full.nupkg").exists());
        assert!(old.join(".betaId").exists());
        clean_shared(&root.path().join("missing"));
    }
}
