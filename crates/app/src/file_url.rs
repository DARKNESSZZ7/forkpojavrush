//! The paths that QML file dialogs give as `file:` URLs.

use std::path::PathBuf;

/// A path, or a `file:` URL as a file dialog gives it. The URL's escapes are decoded and a
/// Windows drive URL (`file:///C:/…`) reads as `C:\…`; removing `file://` alone does neither.
pub(crate) fn local_path(file: &str) -> PathBuf {
    url::Url::parse(file)
        .ok()
        .filter(|u| u.scheme() == "file")
        .and_then(|u| u.to_file_path().ok())
        .unwrap_or_else(|| file.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialog_url_reads_as_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("my logo #1.png");
        let url = url::Url::from_file_path(&file).unwrap().to_string();
        assert!(url.contains("%20") && url.contains("%23"), "{url}");
        assert_eq!(local_path(&url), file);
        assert_eq!(local_path(file.to_str().unwrap()), file);
    }
}
