//! The images of an AI design beyond the logo (docs/adr/0025). The answer names each one in its
//! `images` list (an SVG the AI drew, a website whose logo it wants, or a public `https:`
//! address), and the HTML refers to it as `src="hb-image:<id>"`. Hyperbox draws or fetches each
//! one (never a local file, nor a host on this computer or its network), checks it as it checks a logo,
//! and gives it its image host address (the SHA-256 of its bytes): the mail never loads an image
//! from anywhere else. An image that cannot be made goes from the HTML.

use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::Url;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::html::{self, Node};
use crate::sanitize::{IMAGE_HOST, remote_images};
use crate::site::{Fetcher, draw_svg, fetch, raster_size};
use crate::upload::MAX_IMAGE_BYTES;

/// The most images an answer may add.
pub const MAX_IMAGES: usize = 12;
/// The longer side an AI drawing is drawn at: crisp at 2× for a mark of up to 128 px.
const DRAWN_PX: u32 = 256;
/// The whole step, every download together.
const LIMIT: Duration = Duration::from_secs(30);
const PREFIX: &str = "hb-image:";

/// One image made for the design: its host address, its bytes and their type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub url: String,
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

/// What the image step did: the images made, and one line per image for the AI log ("“Yahoo”:
/// from yahoo.com", "“Mark”: not used: the server answered 404").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub made: Vec<Made>,
    pub notes: Vec<String>,
}

/// Where one image comes from.
struct Ask {
    id: String,
    alt: String,
    svg: Option<String>,
    site: Option<String>,
    url: Option<String>,
}

/// Makes the answer's images and writes their host addresses into its HTML; an image that
/// cannot be made goes from the HTML. `remote` lists the images the signature loads from elsewhere: the ones the answer keeps go to
/// the image host too.
pub async fn resolve(answer: &mut Value, remote: &[String]) -> Report {
    let mut asks: Vec<Ask> = answer
        .get("images")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .take(MAX_IMAGES)
                .filter_map(|i| {
                    let text = |k: &str| {
                        i.get(k)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    };
                    Some(Ask {
                        id: text("id")?,
                        alt: text("alt").unwrap_or_default(),
                        svg: text("svg"),
                        site: text("site"),
                        url: text("url"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(html) = answer.get("html").and_then(Value::as_str) {
        let kept = remote_images(html)
            .into_iter()
            .filter(|url| remote.contains(url));
        asks.extend(kept.map(|url| Ask {
            id: url.clone(),
            alt: String::new(),
            svg: None,
            site: None,
            url: Some(url),
        }));
    }
    let mut notes = Vec::new();
    let made = tokio::time::timeout(LIMIT, make_all(asks, &mut notes))
        .await
        .unwrap_or_else(|_| {
            notes.push("The images took longer than 30 s; Hyperbox used none of them.".into());
            BTreeMap::new()
        });
    if let Some(html) = answer.get("html").and_then(Value::as_str) {
        let html = place(html, &made, remote);
        answer["html"] = Value::String(html);
    }
    Report {
        made: made.into_values().collect(),
        notes,
    }
}

async fn make_all(asks: Vec<Ask>, notes: &mut Vec<String>) -> BTreeMap<String, Made> {
    let mut made = BTreeMap::new();
    for ask in asks {
        let name = if ask.alt.is_empty() {
            &ask.id
        } else {
            &ask.alt
        };
        let (from, bytes) = if let Some(svg) = &ask.svg {
            (
                "drawn".to_owned(),
                draw_svg(svg, DRAWN_PX).ok_or_else(|| "the SVG could not be drawn".to_owned()),
            )
        } else if let Some(site) = &ask.site {
            (format!("from {site}"), from_site(site).await)
        } else if let Some(url) = &ask.url {
            (format!("from {url}"), fetch_image(url).await)
        } else {
            ("".into(), Err("it named no source".into()))
        };
        match bytes.and_then(|b| {
            hosted(b)
                .ok_or_else(|| "it is not a PNG, JPEG or GIF of at most 1 MB and 2048 px".into())
        }) {
            Ok(image) => {
                notes.push(format!("Image “{name}”: {from}."));
                made.insert(ask.id, image);
            }
            Err(why) => notes.push(format!("Image “{name}” ({from}): not used, {why}.")),
        }
    }
    made
}

/// A brand's or company's logo from its own website (the lookup a work address uses).
async fn from_site(site: &str) -> Result<Vec<u8>, String> {
    let domain = site
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.")
        .split('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let domain = crate::site::site_domain(&domain).ok_or("it is not a website's name")?;
    crate::site::look(&domain)
        .await
        .logo
        .ok_or_else(|| "the website shows no logo Hyperbox can use".into())
}

/// A public image: `https:` only, a public host, redirects only on its own host, at most 1 MiB; an SVG is
/// drawn as a PNG.
async fn fetch_image(url: &str) -> Result<Vec<u8>, String> {
    let url = Url::parse(url).map_err(|_| "the address is not valid".to_owned())?;
    if url.scheme() != "https" {
        return Err("only https: addresses are fetched".into());
    }
    let host = url.host_str().ok_or("the address has no host")?.to_owned();
    let web = Fetcher::new(&host, true).ok_or("Hyperbox could not start the download")?;
    let (bytes, _) = fetch(&web, url, MAX_IMAGE_BYTES, false).await?;
    raster_or_drawn(bytes)
}

fn raster_or_drawn(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if raster_size(&bytes).is_some() {
        return Ok(bytes);
    }
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|svg| draw_svg(svg, DRAWN_PX))
        .ok_or_else(|| "it is no image (PNG, JPEG, GIF or SVG)".into())
}

/// The image with its host address, when the host takes it (PNG, JPEG or GIF, 2048 px a side).
fn hosted(bytes: Vec<u8>) -> Option<Made> {
    let (w, h) = raster_size(&bytes)?;
    if w == 0 || h == 0 || w.max(h) > 2048 || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let (ext, mime) = if bytes.starts_with(b"\x89PNG") {
        ("png", "image/png")
    } else if bytes.starts_with(b"GIF8") {
        ("gif", "image/gif")
    } else {
        ("jpg", "image/jpeg")
    };
    let hex: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(Made {
        url: format!("{IMAGE_HOST}{hex}.{ext}"),
        bytes,
        mime,
    })
}

/// The HTML with each `hb-image:` image and each `remote` one at its host address, and without
/// the ones not made.
fn place(input: &str, made: &BTreeMap<String, Made>, remote: &[String]) -> String {
    fn walk(nodes: &mut Vec<Node>, made: &BTreeMap<String, Made>, remote: &[String]) {
        nodes.retain_mut(|node| {
            let Node::Element(e) = node else {
                return true;
            };
            if e.name == "img"
                && let Some(id) = e.attr("src").map(str::trim).and_then(|s| {
                    s.strip_prefix(PREFIX)
                        .or_else(|| remote.iter().any(|r| r == s).then_some(s))
                })
            {
                let Some(image) = made.get(id.trim()) else {
                    return false;
                };
                let url = image.url.clone();
                e.set_attr("src", &url);
                return true;
            }
            walk(&mut e.children, made, remote);
            true
        });
    }
    let mut nodes = html::parse(input);
    walk(&mut nodes, made, remote);
    html::write(&nodes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DOT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><circle cx="5" cy="5" r="5" fill="#0f766e"/></svg>"##;

    #[tokio::test]
    async fn a_drawing_goes_to_the_host_and_a_failed_image_goes() {
        let mut answer = json!({
            "html": "<div data-hb=\"name\">Lina</div><img src=\"hb-image:mark\" height=\"24\"><img src=\"hb-image:missing\"><img src=\"hb-image:bad\">",
            "images": [
                {"id": "mark", "svg": DOT, "url": null, "alt": "A mark"},
                {"id": "bad", "svg": "<html>not a drawing</html>", "url": null, "alt": ""},
                {"id": "insecure", "svg": null, "url": "http://example.com/a.png", "alt": ""}
            ]
        });
        let made = resolve(&mut answer, &[]).await.made;
        assert_eq!(made.len(), 1);
        let image = &made[0];
        assert!(crate::is_hosted_image(&image.url), "{}", image.url);
        assert_eq!(raster_size(&image.bytes), Some((DRAWN_PX, DRAWN_PX)));
        let html = answer["html"].as_str().unwrap();
        assert!(html.contains(&format!("src=\"{}\"", image.url)), "{html}");
        assert!(!html.contains("hb-image:"), "unmade images go: {html}");
        assert_eq!(html.matches("<img").count(), 1);
    }

    #[tokio::test]
    async fn an_image_from_elsewhere_goes_to_the_host_or_goes() {
        let url = "https://example.com/a.png?w=1&h=2".to_owned();
        let html = r#"<b>Lina</b><img src="https://example.com/a.png?w=1&amp;h=2" height="24">"#;
        let image = hosted(draw_svg(DOT, DRAWN_PX).unwrap()).unwrap();
        let made = BTreeMap::from([(url.clone(), image.clone())]);
        let remote = [url];
        assert_eq!(
            place(html, &made, &remote),
            format!("<b>Lina</b><img src=\"{}\" height=\"24\">", image.url)
        );
        assert_eq!(place(html, &BTreeMap::new(), &remote), "<b>Lina</b>");
        // An image already on the host stays beside it.
        let on_host = format!("<img src=\"{}\">", image.url);
        assert_eq!(
            place(&format!("{html}{on_host}"), &BTreeMap::new(), &remote),
            format!("<b>Lina</b>{on_host}")
        );
        // One the person's signature does not have is not fetched; the answer check refuses it.
        let mut answer = json!({"html": html, "images": []});
        let report = resolve(&mut answer, &[]).await;
        assert!(report.made.is_empty() && report.notes.is_empty());
        assert_eq!(answer["html"], html);
    }

    #[tokio::test]
    async fn no_images_leaves_the_html_as_it_was() {
        let mut answer = json!({"html": "<div data-hb=\"name\">Lina</div>", "images": []});
        assert!(resolve(&mut answer, &[]).await.made.is_empty());
        assert_eq!(answer["html"], "<div data-hb=\"name\">Lina</div>");
    }

    #[tokio::test]
    async fn at_most_twelve_images() {
        let images: Vec<Value> = (0..15)
            .map(|i| json!({"id": format!("m{i}"), "svg": DOT.replace("#0f766e", &format!("#{:06x}", 0x0f7660 + i)), "url": null, "alt": ""}))
            .collect();
        let html: String = (0..15)
            .map(|i| format!("<img src=\"hb-image:m{i}\">"))
            .collect();
        let mut answer = json!({"html": html, "images": images});
        assert_eq!(resolve(&mut answer, &[]).await.made.len(), MAX_IMAGES);
        assert_eq!(
            answer["html"].as_str().unwrap().matches("<img").count(),
            MAX_IMAGES
        );
    }

    #[tokio::test]
    async fn a_failed_download_says_why() {
        let mut answer = json!({
            "html": "<img src=\"hb-image:y\">",
            "images": [{"id": "y", "alt": "Yahoo", "svg": null, "site": null, "url": "http://example.com/y.png"}]
        });
        let report = resolve(&mut answer, &[]).await;
        assert!(report.made.is_empty());
        assert_eq!(
            report.notes,
            [
                "Image “Yahoo” (from http://example.com/y.png): not used, only https: addresses are fetched."
            ]
        );
    }

    #[tokio::test]
    async fn an_image_never_comes_from_a_file_or_this_network() {
        let image = |id: &str, key: &str, from: &str| {
            let mut image = json!({"id": id, "alt": id, "svg": null, "site": null, "url": null});
            image[key] = json!(from);
            image
        };
        let drawing = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 9 9"><image width="9" height="9" href="/etc/hostname"/></svg>"#;
        let images = [
            image("a", "url", "file:///etc/hostname"),
            image("b", "url", "/etc/hostname"),
            image("c", "url", "https://127.0.0.1/a.png"),
            image("d", "url", "https://localhost/a.png"),
            image("e", "url", "https://192.168.1.1/a.png"),
            image("f", "site", "127.0.0.1"),
            image("g", "site", "localhost"),
            // An answer to an older brief: a file is no source.
            image("h", "file", "/etc/hostname"),
        ];
        let count = images.len();
        let mut answer = json!({"html": "", "images": images});
        let report = resolve(&mut answer, &[]).await;
        assert!(report.made.is_empty(), "{:?}", report.notes);
        assert_eq!(report.notes.len(), count);
        assert!(report.notes.iter().all(|n| n.contains("not used")));
        // A file inside a drawing is not read: the drawing stays empty.
        let mut answer = json!({"html": "", "images": [image("i", "svg", drawing)]});
        let made = resolve(&mut answer, &[]).await.made;
        assert_eq!(
            made[0].bytes,
            draw_svg(&drawing.replace("/etc/hostname", ""), DRAWN_PX).unwrap()
        );
    }
}
