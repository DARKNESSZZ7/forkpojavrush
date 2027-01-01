//! The Microsoft tenant lookup: a domain that is a Microsoft Entra tenant gets an OpenID
//! document whose issuer names the tenant id; any other domain gets a 400 (`invalid_tenant`).
//! This finds Microsoft 365 for a work domain whose MX is a mail filter (Proofpoint,
//! Mimecast). It is not Autodiscover (docs/adr/0016 D8).
//!
//! A tenant alone does not say where the mail is. Microsoft makes an unmanaged ("viral") tenant
//! for a domain when one person on it signs up for a Microsoft service, and many companies use
//! Entra for sign-in only: fastmail.com and Infomaniak's ik.me are tenants. So the step also
//! needs a DNS record that Microsoft asks each Exchange Online domain to publish, and that a
//! mail filter in front leaves in place: the SPF include, or an Autodiscover CNAME that leads
//! to Microsoft's mail cloud.

use serde_json::Value;

/// The document is a tenant's: its issuer is `https://login.microsoftonline.com/<tenant id>/v2.0`.
/// Sovereign clouds have other hosts and servers: they are not taken.
pub(super) fn is_tenant(body: &[u8]) -> bool {
    let Ok(document) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    document["issuer"]
        .as_str()
        .and_then(|issuer| issuer.strip_prefix("https://login.microsoftonline.com/"))
        .and_then(|rest| rest.strip_suffix("/v2.0"))
        .is_some_and(is_guid)
}

/// One of the domain's TXT strings is an SPF policy that lets Exchange Online send for it.
pub(super) fn spf_sends_from_exchange(txt: &[String]) -> bool {
    txt.iter().any(|record| {
        let mut terms = record.split_ascii_whitespace();
        terms
            .next()
            .is_some_and(|version| version.eq_ignore_ascii_case("v=spf1"))
            && terms.any(|term| {
                term.trim_start_matches(['+', '~', '?'])
                    .eq_ignore_ascii_case("include:spf.protection.outlook.com")
            })
    })
}

/// The CNAMEs that `autodiscover.<domain>` follows before it gives up on Exchange Online.
pub(super) const AUTODISCOVER_HOPS: usize = 4;

/// A host of Microsoft's own mail cloud. An `autodiscover.<domain>` chain reaches one through
/// the tenant's own name (`autodiscover.<tenant>.onmicrosoft.com` → `autodiscover.outlook.com`)
/// or the web client (`outlook.office.com` → `outlook.cloud.microsoft`).
pub(super) fn is_exchange_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    [
        "outlook.com",
        "office.com",
        "office365.com",
        "cloud.microsoft",
    ]
    .iter()
    .any(|suffix| {
        host == *suffix
            || host
                .strip_suffix(suffix)
                .is_some_and(|rest| rest.ends_with('.'))
    })
}

/// `8-4-4-4-12` hex digits.
fn is_guid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, len)| g.len() == len && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
pub(super) const TENANT: &str = r#"{"token_endpoint":"https://login.microsoftonline.com/72f988bf-86f1-41af-91ab-2d7cd011db47/oauth2/v2.0/token","issuer":"https://login.microsoftonline.com/72f988bf-86f1-41af-91ab-2d7cd011db47/v2.0","tenant_region_scope":"WW"}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tenant_document_names_a_tenant_id() {
        assert!(is_tenant(TENANT.as_bytes()));
        for not in [
            r#"{"error":"invalid_tenant","error_description":"AADSTS90002: Tenant 'example.org' not found."}"#,
            r#"{"issuer":"https://login.microsoftonline.com/{tenantid}/v2.0"}"#,
            r#"{"issuer":"https://login.microsoftonline.com/common/v2.0"}"#,
            r#"{"issuer":"https://login.example.net/72f988bf-86f1-41af-91ab-2d7cd011db47/v2.0"}"#,
            r#"{"issuer":"https://login.microsoftonline.com/72f988bf-86f1-41af-91ab-2d7cd011db4/v2.0"}"#,
            r#"{"issuer":42}"#,
            "[]",
            "",
            "<html>",
        ] {
            assert!(!is_tenant(not.as_bytes()), "{not}");
        }
    }

    #[test]
    fn exchange_records_are_read_from_dns() {
        let txt = |records: &[&str]| records.iter().map(|r| (*r).to_owned()).collect::<Vec<_>>();
        assert!(spf_sends_from_exchange(&txt(&[
            "google-site-verification=abc",
            "v=spf1 include:spf.protection.outlook.com include:pphosted.com -all",
        ])));
        assert!(spf_sends_from_exchange(&txt(&[
            "V=SPF1 +include:SPF.protection.outlook.com ~all"
        ])));
        for not in [
            "v=spf1 include:spf.infomaniak.ch -all",
            "v=spf1 include:spf.messagingengine.com ~all",
            "v=spf1 -include:spf.protection.outlook.com -all",
            "v=spf1 include:spf.protection.outlook.com.example.net -all",
            "MS=ms12345678 include:spf.protection.outlook.com",
            "",
        ] {
            assert!(!spf_sends_from_exchange(&txt(&[not])), "{not}");
        }

        for host in [
            "autodiscover.outlook.com.",
            "Outlook.Office.com",
            "outlook.cloud.microsoft.",
            "autodiscover.office365.com",
        ] {
            assert!(is_exchange_host(host), "{host}");
        }
        for not in [
            "infomaniak.com.",
            "autodiscover.outlook.com.example.net.",
            "myoutlook.com",
            "autodiscover.example.onmicrosoft.com",
            "",
        ] {
            assert!(!is_exchange_host(not), "{not}");
        }
    }
}
