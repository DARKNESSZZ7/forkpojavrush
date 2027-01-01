//! Fastmail with OAuth (contract v16e): the client that this device registered, and
//! the only servers that a Fastmail bearer token goes to. One access token opens JMAP, IMAP,
//! SMTP (OAUTHBEARER) and CalDAV. A sign-in makes a JMAP Account; Fastmail's JMAP server takes
//! no app password, so an Account with one stays on IMAP and SMTP.

use hyperbox_auth::{Endpoints, FASTMAIL, OAuth, OAuthClient};
use hyperbox_core::contract::model::{Account, CredentialRef, Issuer};
use hyperbox_core::contract::{Error, Result};
use hyperbox_imap::ImapSettings;
use serde_json::Value;
use url::Url;

use crate::ClientUnavailable;
use crate::microsoft::profile_settings;

/// The CalDAV host that a Fastmail token may go to (`FASTMAIL_CALENDAR`).
pub const CALDAV_HOST: &str = "caldav.fastmail.com";

/// Fastmail's JMAP session (https://www.fastmail.com/dev/).
pub const JMAP_SESSION: &str = "https://api.fastmail.com/jmap/session";

/// The JMAP host, as the account's pages name it.
pub const JMAP_HOST: &str = "api.fastmail.com";

/// The hosts that a Fastmail token may go to over JMAP, with the hosts below them: the API and
/// the downloads. The session names the account's regional servers (`phl.api.fastmail.com`).
pub(crate) const JMAP_HOSTS: [&str; 2] = [JMAP_HOST, "fastmailusercontent.com"];

/// Where Fastmail sign-in is.
#[derive(Clone)]
pub struct Fastmail {
    pub endpoints: Endpoints,
    /// Where a device registers its client.
    pub registration: Url,
}

impl Fastmail {
    /// Fastmail itself.
    pub fn issuer() -> Self {
        Self {
            endpoints: FASTMAIL.endpoints(),
            registration: FASTMAIL
                .registration()
                .expect("Fastmail registers each device"),
        }
    }

    /// The client for a sign-in: the one in `discovered`, else a new registration of this
    /// device, saved there.
    pub async fn registered(&self, discovered: &mut Value) -> Result<OAuth> {
        let client = OAuthClient::registered(&FASTMAIL, &self.registration, discovered).await?;
        OAuth::new(client, self.endpoints.clone())
    }

    /// The Account's client: the one this device registered at sign-in, from its mail
    /// service's `discovered`. A refresh never registers: without it, the person signs in again.
    pub fn oauth(&self, account: &Account) -> std::result::Result<OAuth, ClientUnavailable> {
        let client = OAuthClient::saved(&FASTMAIL, &self.registration, &account.mail.discovered)
            .ok_or_else(|| {
                ClientUnavailable::Failed(Error::Auth(
                    "Sign in to Fastmail again: this device's client is not saved.".into(),
                ))
            })?;
        OAuth::new(client, self.endpoints.clone()).map_err(ClientUnavailable::Failed)
    }
}

/// Whether the Account signs in with Fastmail in the browser, not with an app password.
pub fn signs_in_with_fastmail(account: &Account) -> bool {
    matches!(account.mail.credential, CredentialRef::OAuth { .. })
        && account.profile.issuer() == Some(Issuer::Fastmail)
}

/// Fastmail's IMAP and SMTP servers, from the profile, never from a record.
pub fn fastmail_settings(address: &str) -> ImapSettings {
    profile_settings(&hyperbox_providers::FASTMAIL, address)
}
