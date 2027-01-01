//! The folder where Velopack keeps the packages it downloads. The newest full package in it that
//! is newer than the running version installs by itself at the next start, so what stays in the
//! folder decides what runs.

use std::path::{Path, PathBuf};

use semver::Version;
use velopack::VelopackAsset;
use velopack::locator::find_local_full_packages;

/// The newest full package that can be read.
pub fn newest(folder: &Path) -> Option<(Version, VelopackAsset)> {
    let (path, manifest) = find_local_full_packages(folder)
        .into_iter()
        .max_by(|(_, a), (_, b)| a.version.cmp(&b.version))?;
    let asset = VelopackAsset {
        PackageId: manifest.id,
        Version: manifest.version.to_string(),
        Type: "Full".into(),
        FileName: path.file_name()?.to_str()?.into(),
        ..VelopackAsset::default()
    };
    Some((manifest.version, asset))
}

/// Removes each full package whose version is `unwanted`.
pub fn remove(folder: &Path, unwanted: impl Fn(&Version) -> bool) -> Result<(), String> {
    for (path, manifest) in find_local_full_packages(folder) {
        if unwanted(&manifest.version) {
            std::fs::remove_file(path)
                .map_err(|e| format!("cannot remove the package {}: {e}", manifest.version))?;
        }
    }
    Ok(())
}

/// Removes the package of `asset`, whole or cut off: Velopack takes a file that exists as good.
pub fn forget(folder: &Path, asset: &VelopackAsset) -> Result<(), String> {
    match std::fs::remove_file(file(folder, asset)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("cannot remove the package {}: {e}", asset.Version))
        }
        _ => Ok(()),
    }
}

/// After a download: the package is whole, it is the version that the feed named, and nothing
/// newer is left that would install over it at the next start. A package that fails is removed.
pub fn accept(folder: &Path, asset: &VelopackAsset) -> Result<(), String> {
    let accepted = check(folder, asset);
    if accepted.is_err() {
        forget(folder, asset)?;
    }
    accepted
}

fn check(folder: &Path, asset: &VelopackAsset) -> Result<(), String> {
    let path = file(folder, asset);
    let version = find_local_full_packages(folder)
        .into_iter()
        .find(|(found, _)| *found == path)
        .map(|(_, manifest)| manifest.version)
        .ok_or("the package cannot be read")?;
    if version.to_string() != asset.Version {
        return Err(format!("the package is {version}, not {}", asset.Version));
    }
    // On the disk before the quit: a power cut must not leave a cut-off package that looks whole.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .and_then(|package| package.sync_all())
        .map_err(|e| format!("cannot write the package: {e}"))?;
    remove(folder, |other| *other > version)
}

fn file(folder: &Path, asset: &VelopackAsset) -> PathBuf {
    folder.join(&asset.FileName)
}

pub fn exists(folder: &Path, asset: &VelopackAsset) -> bool {
    file(folder, asset).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn package(folder: &Path, name: &str, version: &str) -> VelopackAsset {
        let asset = VelopackAsset {
            Version: version.into(),
            FileName: format!("Hyperbox-{name}-full.nupkg"),
            ..VelopackAsset::default()
        };
        let mut zip = zip::ZipWriter::new(std::fs::File::create(file(folder, &asset)).unwrap());
        zip.start_file("Hyperbox.nuspec", zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(
            zip,
            "<package><metadata><id>Hyperbox</id><version>{version}</version>\
             <title>Hyperbox</title><authors>Hyperbox</authors><mainExe>hyperbox</mainExe>\
             </metadata></package>"
        )
        .unwrap();
        zip.finish().unwrap();
        asset
    }
    fn versions(folder: &Path) -> Vec<String> {
        let mut found: Vec<_> = find_local_full_packages(folder)
            .into_iter()
            .map(|(_, m)| m.version.to_string())
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_step_back_leaves_nothing_newer() {
        let dir = tempfile::tempdir().unwrap();
        package(dir.path(), "0.1.85-nightly.3", "0.1.85-nightly.3");
        package(dir.path(), "0.1.85-nightly.4", "0.1.85-nightly.4");
        let target = package(dir.path(), "0.1.84", "0.1.84");
        accept(dir.path(), &target).unwrap();
        assert_eq!(versions(dir.path()), ["0.1.84"]);
    }

    #[test]
    fn a_step_forward_keeps_what_is_older() {
        let dir = tempfile::tempdir().unwrap();
        package(dir.path(), "0.1.84", "0.1.84");
        let target = package(dir.path(), "0.1.85", "0.1.85");
        accept(dir.path(), &target).unwrap();
        assert_eq!(versions(dir.path()), ["0.1.84", "0.1.85"]);
        assert_eq!(newest(dir.path()).unwrap().1.FileName, target.FileName);
    }

    #[test]
    fn a_broken_package_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        package(dir.path(), "0.1.84", "0.1.84");
        let target = package(dir.path(), "0.1.85", "0.1.85");
        let path = file(dir.path(), &target);
        let whole = std::fs::read(&path).unwrap();
        for broken in [&whole[..whole.len() / 2], b"", b"<html>not found</html>"] {
            std::fs::write(&path, broken).unwrap();
            assert!(accept(dir.path(), &target).is_err());
            assert!(!path.exists());
        }
        assert_eq!(versions(dir.path()), ["0.1.84"]);
    }

    #[test]
    fn a_package_of_another_version_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut target = package(dir.path(), "0.1.85", "0.1.83");
        target.Version = "0.1.85".into();
        assert!(accept(dir.path(), &target).is_err());
        assert!(!exists(dir.path(), &target));
    }

    #[test]
    fn forgetting_a_package_that_is_not_there_is_fine() {
        let dir = tempfile::tempdir().unwrap();
        let target = package(dir.path(), "0.1.85", "0.1.85");
        forget(dir.path(), &target).unwrap();
        forget(dir.path(), &target).unwrap();
        assert!(newest(dir.path()).is_none());
    }
}
