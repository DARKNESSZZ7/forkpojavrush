//! The mail store's folder and files are the owner's only: the folder 0700, the SQLite files
//! 0600, whatever the umask. A store from an older Hyperbox, made with the default umask, is
//! made private at the next start.
//!
//! The files are made (or changed) before SQLite opens them, and not with a narrow umask around
//! the open: the umask is the whole process's, and other threads make files at the same time
//! (the store opens on a worker while the window starts). SQLite gives a database's `-wal`,
//! `-shm` and `-journal` files the mode of the database file, so a 0600 database makes them
//! 0600 too; the ones an older run left are changed here as well.

use std::io;
use std::path::Path;

/// The files SQLite keeps beside a database.
const COMPANIONS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Makes `dir` (and the folders above it) when it is not there, and makes `dir` private.
pub(super) fn private_folder(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    restrict(dir, 0o700)
}

/// Makes the database `path` an empty private file when it is not there, and makes it and the
/// files SQLite keeps beside it private.
pub(super) fn private_database(path: &Path) -> io::Result<()> {
    create_private(path)?;
    restrict(path, 0o600)?;
    for suffix in COMPANIONS {
        let mut companion = path.as_os_str().to_owned();
        companion.push(suffix);
        match restrict(Path::new(&companion), 0o600) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            other => other?,
        }
    }
    Ok(())
}

#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other.map(drop),
    }
}

#[cfg(not(unix))]
fn create_private(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Takes the group's and others' access away; a link is never followed. A file system that
/// refuses the change (exFAT, some network mounts, a folder of another user) only gets a
/// warning: the store still opens there, as it did before.
#[cfg(unix)]
fn restrict(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || meta.permissions().mode() & 0o777 == mode {
        return Ok(());
    }
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
        log::warn!("the mail store is not made private: {e}");
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict(_: &Path, _: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hyperbox-private-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_new_store_is_private() {
        let root = scratch("new");
        let data = root.join("data");
        private_folder(&data).unwrap();
        let db = data.join("mail.sqlite");
        private_database(&db).unwrap();
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&db), 0o600);
        assert_eq!(std::fs::metadata(&db).unwrap().len(), 0);
        // SQLite opens the empty file as a new database, and its companions follow its mode.
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.pragma_update(None, "journal_mode", "wal").unwrap();
        conn.execute_batch("create table t (x); insert into t values (1);")
            .unwrap();
        for suffix in ["-wal", "-shm"] {
            let companion = data.join(format!("mail.sqlite{suffix}"));
            assert_eq!(mode(&companion), 0o600, "{suffix}");
        }
        drop(conn);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_open_store_from_an_older_run_is_made_private() {
        let root = scratch("old");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let db = root.join("queue.sqlite");
        for name in ["queue.sqlite", "queue.sqlite-wal", "queue.sqlite-shm"] {
            let file = root.join(name);
            std::fs::write(&file, b"kept").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        private_folder(&root).unwrap();
        private_database(&db).unwrap();
        assert_eq!(mode(&root), 0o700);
        for name in ["queue.sqlite", "queue.sqlite-wal", "queue.sqlite-shm"] {
            assert_eq!(mode(&root.join(name)), 0o600, "{name}");
        }
        // Nothing in an existing database changes.
        assert_eq!(std::fs::read(&db).unwrap(), b"kept");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_link_is_not_followed() {
        let root = scratch("link");
        std::fs::create_dir_all(&root).unwrap();
        let target = root.join("elsewhere");
        std::fs::write(&target, b"").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&target, root.join("mail.sqlite-wal")).unwrap();
        private_database(&root.join("mail.sqlite")).unwrap();
        assert_eq!(mode(&target), 0o644);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
