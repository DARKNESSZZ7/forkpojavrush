//! The images of the person's signatures, kept in the profile as the sender photos are
//! (`hyperbox_avatars::Cache`), so a signature opens with its images in the page: no request, no
//! gap, also offline (docs/adr/0025). An image on Hyperbox's image host never changes (its
//! address is its hash). One from elsewhere shows from here and is asked for again after a day,
//! for the next time.

use std::path::Path;
use std::sync::OnceLock;

use hyperbox_avatars::{Cache, now};
use hyperbox_signature::is_hosted_image;
use sha2::{Digest, Sha256};

use crate::signature_editor::preview::{LocalLogo, image_data_url};
use crate::thread_reader::{image_runtime, remote_image};

const DAY: i64 = 24 * 60 * 60;

/// The open profile's images; none in the demo.
fn cache() -> Option<&'static Cache> {
    static CACHE: OnceLock<Option<Cache>> = OnceLock::new();
    let (data, _) = crate::service::started()?.avatar_profile()?;
    CACHE.get_or_init(|| open(data)).as_ref()
}

fn open(data: &Path) -> Option<Cache> {
    Cache::open(&data.join("cache/signature-images/images.sqlite3"))
        .inspect_err(|e| log::warn!("signature: the images on disk did not open: {e}"))
        .ok()
}

fn key(url: &str) -> [u8; 32] {
    Sha256::digest(url).into()
}

/// A server can answer 200 with an error page: that must not hide the image for a day.
fn is_image(bytes: &[u8]) -> bool {
    const STARTS: &[&[u8]] = &[
        b"\x89PNG\r\n\x1a\n",
        b"GIF8",
        b"\xff\xd8\xff",
        b"RIFF",
        b"BM",
        b"<svg",
        b"<?xml",
    ];
    STARTS.iter().any(|s| bytes.starts_with(s)) || bytes.get(4..8) == Some(b"ftyp")
}

async fn keep_in(cache: &Cache, url: &str, bytes: Vec<u8>) {
    if !is_image(&bytes) {
        return;
    }
    let ttl = if is_hosted_image(url) {
        3650 * DAY
    } else {
        DAY
    };
    if let Err(e) = cache.put(key(url), Some(bytes), ttl).await {
        log::info!("signature: an image was not kept: {e}");
    }
}

/// The image of `url` and whether it is time to ask for it again.
async fn read(cache: &Cache, url: &str) -> Option<(Vec<u8>, bool)> {
    let entry = cache.get(key(url)).await.ok()??;
    Some((entry.image?, entry.expires <= now()))
}

/// Keeps the image that `url` shows.
pub async fn keep(url: &str, bytes: Vec<u8>) {
    if let Some(cache) = cache() {
        keep_in(cache, url, bytes).await;
    }
}

async fn fetch(url: &str) -> Option<Vec<u8>> {
    let bytes = remote_image(url).await?;
    keep(url, bytes.clone()).await;
    Some(bytes)
}

/// The image at `url`: the kept one, else from its server.
pub async fn load(url: &str) -> Option<Vec<u8>> {
    if let Some(cache) = cache()
        && let Some((bytes, _)) = read(cache, url).await
    {
        return Some(bytes);
    }
    fetch(url).await
}

/// The kept images of `urls`, as the preview shows them; an expired one is asked for again in
/// the background. It reads the disk: call it on a worker thread, outside a runtime.
pub fn kept(urls: Vec<String>) -> Vec<LocalLogo> {
    let Some(cache) = cache() else {
        return Vec::new();
    };
    image_runtime().block_on(async {
        let mut images = Vec::new();
        for url in urls {
            let Some((bytes, expired)) = read(cache, &url).await else {
                continue;
            };
            let data = image_data_url(&bytes);
            if expired {
                let url = url.clone();
                tokio::spawn(async move { fetch(&url).await });
            }
            images.push(LocalLogo { url, data });
        }
        images
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nlogo";

    #[tokio::test]
    async fn an_image_stays_after_a_restart_and_only_one_from_elsewhere_expires() {
        let dir = tempfile::tempdir().unwrap();
        let hosted = crate::signature_editor::preview::hosted_url(PNG, "png");
        let other = "https://example.com/logo?w=44&h=44";
        let cache = open(dir.path()).unwrap();
        for url in [&hosted, other] {
            assert!(read(&cache, url).await.is_none());
            keep_in(&cache, url, PNG.to_vec()).await;
        }
        drop(cache);
        let cache = open(dir.path()).unwrap();
        for url in [&hosted, other] {
            assert_eq!(read(&cache, url).await, Some((PNG.to_vec(), false)));
        }
        let expires = async |url: &str| cache.get(key(url)).await.unwrap().unwrap().expires;
        assert!(expires(other).await <= now() + DAY);
        assert!(expires(&hosted).await > now() + 1000 * DAY);
        // An expired image still shows.
        cache.put(key(other), Some(PNG.to_vec()), -1).await.unwrap();
        assert_eq!(read(&cache, other).await, Some((PNG.to_vec(), true)));
    }

    #[tokio::test]
    async fn an_error_page_does_not_replace_the_image() {
        let dir = tempfile::tempdir().unwrap();
        let cache = open(dir.path()).unwrap();
        let url = "https://example.com/logo.png";
        keep_in(&cache, url, PNG.to_vec()).await;
        for bad in [&b"<!doctype html><p>Busy"[..], b"", b"{}"] {
            keep_in(&cache, url, bad.to_vec()).await;
            assert_eq!(read(&cache, url).await, Some((PNG.to_vec(), false)));
        }
    }
}
