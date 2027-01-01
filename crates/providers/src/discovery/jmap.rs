//! The JMAP session of a domain (RFC 8620 §2.2), found beside the other steps: the
//! `/.well-known/jmap` of the address domain, and the targets of its `_jmap._tcp` SRV records.
//!
//! No credential goes out: [`Net::jmap`] asks each URL without one, follows its redirects to
//! the session resource, and takes it only when it answers as a JMAP server does (a sign-in
//! challenge, or a session with the core capability). The domain's own HTTPS vouches for its
//! well-known URL; an SRV target off the domain's site is unverified, as for IMAP.

use tokio::time::{Instant, timeout_at};

use super::{Candidate, Net, same_site};

/// Every question ends at `deadline`, each on its own: an SRV lookup that hangs (some home
/// routers never answer one) must not lose the well-known answer that came in time.
pub(super) async fn find(
    net: &impl Net,
    domain: &str,
    deadline: Instant,
) -> Vec<Candidate<String>> {
    let well_known = format!("https://{domain}/.well-known/jmap");
    let srv = format!("_jmap._tcp.{domain}");
    let (direct, records) = tokio::join!(
        timeout_at(deadline, net.jmap(&well_known)),
        timeout_at(deadline, net.srv(&srv)),
    );
    let (direct, mut records) = (direct.ok().flatten(), records.unwrap_or_default());
    let mut found: Vec<Candidate<String>> = direct
        .map(|value| Candidate {
            value,
            verified: true,
        })
        .into_iter()
        .collect();
    // The lowest priority first, then the highest weight (RFC 2782); the first that answers.
    records.sort_by_key(|r| (r.priority, std::cmp::Reverse(r.weight)));
    for record in records {
        let host = record.target.trim_end_matches('.').to_ascii_lowercase();
        // Target "." or port 0: the service is not offered there.
        if record.port == 0 || !crate::is_host(&host) {
            continue;
        }
        let url = match record.port {
            443 => format!("https://{host}/.well-known/jmap"),
            port => format!("https://{host}:{port}/.well-known/jmap"),
        };
        let Ok(answer) = timeout_at(deadline, net.jmap(&url)).await else {
            break;
        };
        if let Some(value) = answer {
            if !found.iter().any(|c| c.value == value) {
                found.push(Candidate {
                    value,
                    verified: same_site(&host, domain),
                });
            }
            break;
        }
    }
    found
}
