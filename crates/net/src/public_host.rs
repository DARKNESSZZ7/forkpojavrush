//! The guard for a URL that Hyperbox did not pick: an image in mail (the sender picks it), or an
//! image or a page an AI answer names. Without it, such a URL could make Hyperbox ask a server on
//! this computer or its network (a router page, a local service, a cloud metadata address), or
//! send the request in plain text. So a request goes over https only, to a host whose every
//! address is public:
//! - an `http:` URL is asked over `https:` (most image hosts serve both);
//! - a literal address that is not public is refused before any request;
//! - a name is resolved by [`PublicResolver`], which refuses it when any of its addresses is not
//!   public and gives the connection only the addresses it checked, so a second lookup (DNS
//!   rebinding) cannot change them;
//! - each redirect gets the same checks ([`allowed_hop`]).
//!
//! [`is_public_page`] is the same question for a page that another program asks for.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use url::{Host, Url};

/// Whether `ip` is a public unicast address: not loopback, private, link-local, shared (CGNAT),
/// unspecified, broadcast, multicast, documentation, benchmarking or reserved. An IPv6 address
/// that carries an IPv4 address (mapped, compatible, NAT64, 6to4) is judged by that address.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0 // "this network", 0.0.0.0
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b)) // shared address space (CGNAT), 100.64/10
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 192 && b == 0 && c == 2) // documentation
        || (a == 198 && (18..20).contains(&b)) // benchmarking
        || (a == 198 && b == 51 && c == 100) // documentation
        || (a == 203 && b == 0 && c == 113) // documentation
        || a >= 224) // multicast, reserved and broadcast
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let embedded = |hi: u16, lo: u16| Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo));
    match s {
        // Unspecified, loopback and IPv4-compatible (::a.b.c.d).
        [0, 0, 0, 0, 0, 0, hi, lo] => hi != 0 && is_public_v4(embedded(hi, lo)),
        // IPv4-mapped (::ffff:a.b.c.d).
        [0, 0, 0, 0, 0, 0xffff, hi, lo] => is_public_v4(embedded(hi, lo)),
        // NAT64 (64:ff9b::a.b.c.d).
        [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => is_public_v4(embedded(hi, lo)),
        // 6to4 (2002:a.b.c.d::/48).
        [0x2002, hi, lo, ..] => is_public_v4(embedded(hi, lo)),
        // Teredo (2001::/32) hides its IPv4 address; documentation (2001:db8::/32).
        [0x2001, 0 | 0xdb8, ..] => false,
        [first, ..] => {
            first & 0xfe00 != 0xfc00 // unique local, fc00::/7
                && first & 0xffc0 != 0xfe80 // link-local, fe80::/10
                && first & 0xffc0 != 0xfec0 // site-local (deprecated), fec0::/10
                && first & 0xff00 != 0xff00 // multicast, ff00::/8
                && first & 0xe000 == 0x2000 // global unicast, 2000::/3
        }
    }
}

/// The URL of an image to ask for: `https:` (an `http:` one is asked over `https:`), with a
/// host that is not a literal non-public address. `None`: refused.
pub fn image_url(url: &str) -> Option<Url> {
    let mut url = Url::parse(url).ok()?;
    if url.scheme() == "http" {
        url.set_scheme("https").ok()?;
    }
    allowed_hop(&url).then_some(url)
}

/// Whether a request (the first or a redirect) may go to `url`: `https:` only, and a literal
/// address must be public. A name is checked when it is resolved ([`PublicResolver`]).
pub fn allowed_hop(url: &Url) -> bool {
    url.scheme() == "https" && literal_is_public(url)
}

fn literal_is_public(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(_)) => true,
        Some(Host::Ipv4(ip)) => is_public_v4(ip),
        Some(Host::Ipv6(ip)) => is_public_v6(ip),
        None => false,
    }
}

/// Whether `url` is a web page (`https:` or `http:`) whose host has only public addresses now.
/// For a page that another program asks for with its own client: that program looks the name up
/// again and follows its own redirects, so this is weaker than [`PublicResolver`].
pub async fn is_public_page(url: &str) -> bool {
    const LOOKUP: Duration = Duration::from_secs(5);
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    if !["https", "http"].contains(&url.scheme()) || !literal_is_public(&url) {
        return false;
    }
    let Some(Host::Domain(name)) = url.host() else {
        return true;
    };
    match tokio::time::timeout(LOOKUP, tokio::net::lookup_host((name, 0))).await {
        Ok(Ok(found)) => vetted(found).is_ok(),
        _ => false,
    }
}

/// The addresses of a name, all public, or an error when there is none or any is not. The
/// whole name is refused, not only its private addresses: a host that also points inside is
/// not one to ask.
pub fn vetted(addrs: impl IntoIterator<Item = SocketAddr>) -> Result<Vec<SocketAddr>, NotPublic> {
    let addrs: Vec<SocketAddr> = addrs.into_iter().collect();
    if addrs.is_empty() || addrs.iter().any(|a| !is_public(a.ip())) {
        return Err(NotPublic);
    }
    Ok(addrs)
}

/// A host that is not on the public internet. The text names neither the host nor the URL.
#[derive(Debug)]
pub struct NotPublic;

impl std::fmt::Display for NotPublic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the host is not a public address")
    }
}

impl std::error::Error for NotPublic {}

/// The resolver of a client that asks only public hosts: the system's lookup, then [`vetted`]. The client connects
/// only to the addresses this returns.
#[derive(Debug, Default)]
pub struct PublicResolver;

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            // The port is the URL's: the client puts it on each address.
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let addrs: Addrs = Box::new(vetted(found)?.into_iter());
            Ok(addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn public_addresses_are_allowed() {
        for s in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.1.1",
            "192.0.3.1",
            "198.17.0.1",
            "223.255.255.254",
            "2606:4700:4700::1111",
            "2a00:1450:4001:80b::200e",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:808:808::1",
        ] {
            assert!(is_public(ip(s)), "{s}");
        }
    }

    #[test]
    fn every_blocked_range_is_refused() {
        for s in [
            // IPv4: unspecified, "this network", loopback, private, CGNAT, link-local.
            "0.0.0.0",
            "0.1.2.3",
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "192.168.255.255",
            "100.64.0.1",
            "100.127.255.255",
            "169.254.169.254",
            "169.254.0.1",
            // Protocol, documentation, benchmarking.
            "192.0.0.8",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "198.18.0.1",
            "198.19.255.255",
            // Multicast, reserved, broadcast.
            "224.0.0.1",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            // IPv6: unspecified, loopback, unique local, link-local, site-local, multicast.
            "::",
            "::1",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "febf::1",
            "fec0::1",
            "ff02::1",
            "ff0e::1",
            // Documentation, Teredo, outside global unicast.
            "2001:db8::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "100::1",
            "4000::1",
            // IPv4 inside IPv6: mapped, compatible, NAT64, 6to4.
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:192.168.1.1",
            "::ffff:100.64.0.1",
            "::ffff:0.0.0.0",
            "::127.0.0.1",
            "::10.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::1",
            "2002:c0a8:101::1",
        ] {
            assert!(!is_public(ip(s)), "{s}");
        }
    }

    #[test]
    fn an_image_url_is_https_with_no_inner_literal_address() {
        let url = |s| image_url(s).map(String::from);
        assert_eq!(
            url("http://images.example.com/a.png?x=1").as_deref(),
            Some("https://images.example.com/a.png?x=1")
        );
        assert_eq!(
            url("https://images.example.com/a.png").as_deref(),
            Some("https://images.example.com/a.png")
        );
        assert_eq!(
            url("http://93.184.216.34/a.png").as_deref(),
            Some("https://93.184.216.34/a.png")
        );
        for refused in [
            "ftp://images.example.com/a.png",
            "file:///etc/passwd",
            "data:image/png;base64,AAAA",
            "https://127.0.0.1/a.png",
            "http://127.0.0.1:8080/a.png",
            "https://169.254.169.254/latest/meta-data/",
            "https://[::1]/a.png",
            "https://[::ffff:10.0.0.1]/a.png",
            "https://[fe80::1]/a.png",
            // Other ways to write a loopback address; the URL parser reads them as one.
            "https://0x7f.0.0.1/a.png",
            "https://2130706433/a.png",
            "https://0177.0.0.1/a.png",
            "not a url",
        ] {
            assert_eq!(url(refused), None, "{refused}");
        }
    }

    #[test]
    fn a_redirect_hop_gets_the_same_checks() {
        let hop = |s: &str| allowed_hop(&Url::parse(s).unwrap());
        assert!(hop("https://cdn.example.com/a.png"));
        assert!(hop("https://8.8.8.8/a.png"));
        assert!(!hop("http://cdn.example.com/a.png"), "no plain-text hop");
        assert!(!hop("https://10.0.0.1/a.png"));
        assert!(!hop("https://[fd00::1]/a.png"));
    }

    #[tokio::test]
    async fn a_page_is_on_the_web_and_not_on_this_network() {
        // Literal addresses only: a test asks no DNS server. `localhost` is in the hosts file.
        for page in ["https://93.184.216.34/a", "http://93.184.216.34/a"] {
            assert!(is_public_page(page).await, "{page}");
        }
        for refused in [
            "http://127.0.0.1:8080/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]/",
            "https://192.168.1.1/",
            "http://localhost:8080/",
            "file:///etc/passwd",
            "/etc/passwd",
            "",
        ] {
            assert!(!is_public_page(refused).await, "{refused}");
        }
    }

    #[test]
    fn a_name_with_any_inner_address_is_refused_whole() {
        let at = |s: &str| SocketAddr::new(ip(s), 443);
        assert_eq!(
            vetted([at("93.184.216.34"), at("2606:2800:220:1::1")]).unwrap(),
            vec![at("93.184.216.34"), at("2606:2800:220:1::1")]
        );
        assert!(vetted([at("93.184.216.34"), at("127.0.0.1")]).is_err());
        assert!(vetted([at("::ffff:192.168.0.1")]).is_err());
        assert!(vetted([]).is_err());
    }

    #[test]
    fn the_resolver_refuses_a_name_for_this_computer() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err =
            match runtime.block_on(PublicResolver.resolve(Name::from_str("localhost").unwrap())) {
                Ok(_) => panic!("localhost resolved"),
                Err(e) => e.to_string(),
            };
        assert!(!err.contains("localhost"), "{err}");
    }
}
