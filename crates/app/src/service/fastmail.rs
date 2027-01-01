//! Fastmail Accounts over JMAP (docs/adr/0016 D7), with Fastmail's sign-in in the browser:
//!
//! - Sign-in: the Fastmail profile of `hyperbox-auth` (PKCE, a public client that this device
//!   registers for itself), with a loopback redirect. The address comes from userinfo.
//! - Fastmail's JMAP server takes no app password: an Account with one stays on IMAP and SMTP.
//! - Hyperbox then checks mail, sending and the calendar with the new access token, and the
//!   person sees "Add this account?" (artboard SetupFastmail `done`): the sign-in waits in the
//!   service until "Add account" saves it. Nothing is saved before.
//! - The Account: the `fastmail` profile, `OAuth{Mail}` for mail and sending over JMAP, and its
//!   calendar over CalDAV with the same grant (`SameAsMail`; Fastmail has no calendars in JMAP).
//!   The device's client is in the mail service's `discovered`.
//! - Sign in again: [`Service::reconnect`], always with a new client, because Fastmail can
//!   forget one that was not used.

use std::future::Future;
use std::sync::Arc;

use hyperbox_auth::{Grant, OAuth, SecretKind};
use hyperbox_backends::{CALDAV_HOST, JMAP_SESSION, SYNC_DAYS, SyncWindow, signs_in_with_fastmail};
use hyperbox_caldav::{CalDav, Candidate, Credentials, Discovery, Found, Net};
use hyperbox_core::contract::model::{
    Account, CredentialRef, GrantId, MailBackend, ProfileId, ServiceConfig, SubmitBackend,
};
use hyperbox_core::contract::source::TokenSource;
use hyperbox_core::contract::{BoxFuture, Error, Result};
use serde_json::{Value, json};

use super::sign_in::{SignInError, lock, refused_log};
use super::{NewCalendar, Service, new_account};
use crate::account_setup::caldav_discovered;

/// The copy of the steps that are not errors (artboard SetupFastmail `waiting`).
pub const FASTMAIL_BROWSER_TEXT: &str =
    "Fastmail’s sign-in page is open. Sign in there and you will come straight back here.";
pub const FASTMAIL_WAITING_TEXT: &str = "Waiting for Fastmail…";

/// A Fastmail sign-in that ended in the browser and passed the check, kept until the person
/// adds the Account.
pub(super) struct SignedIn {
    oauth: OAuth,
    grant: Grant,
    address: String,
    /// The device's client, for the mail service's `discovered`.
    client: Value,
    calendar: Option<NewCalendar>,
}

/// What "Add this account?" shows: the signed-in address and how many calendars it has. `None`:
/// Hyperbox could not read them, and adds the Account without a calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastmailSummary {
    pub address: String,
    pub calendars: Option<usize>,
}

/// The access token of a sign-in that is not saved yet. It never refreshes: Fastmail gives a new
/// refresh token at each refresh, and the grant that waits would keep the old one.
struct NewToken(String);

impl TokenSource for NewToken {
    fn access_token(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async { Ok(self.0.clone()) })
    }

    fn invalidate(&self, _: &str) {}
}

/// A new Fastmail Account (id 0 until the store saves it) with the client of its sign-in.
pub(super) fn fastmail_account(
    address: String,
    name: String,
    tone: u8,
    client: Value,
    calendar: Option<&NewCalendar>,
) -> Account {
    let oauth = CredentialRef::OAuth {
        grant: GrantId::Mail,
    };
    let mail = ServiceConfig {
        backend: MailBackend::Jmap {
            session: JMAP_SESSION.into(),
        },
        credential: oauth.clone(),
        discovered: client,
    };
    let submit = ServiceConfig::new(SubmitBackend::Jmap, oauth);
    let mut account = new_account(
        address,
        name,
        tone,
        ProfileId::Fastmail,
        (mail, submit),
        calendar,
    );
    account.semantics = hyperbox_providers::FASTMAIL.semantics;
    SyncWindow::Days(SYNC_DAYS).apply(&mut account.settings);
    account
}

/// The calendar home of `address` at Fastmail with an access token of `tokens`, and how many
/// calendars it has. The token goes only to Fastmail's CalDAV host.
pub(super) async fn find_calendar(
    net: Arc<dyn Net>,
    address: &str,
    tokens: Arc<dyn TokenSource>,
) -> Result<(NewCalendar, usize)> {
    let credentials = || Credentials::bearer(address, Arc::clone(&tokens));
    let not_found = || Error::NotFound("No calendar was found.".into());
    let host = Candidate::typed(&format!("https://{CALDAV_HOST}/")).ok_or_else(not_found)?;
    let discovery = Discovery::new(Arc::clone(&net), credentials())?;
    let Found::Service(service) = discovery.connect(host).await? else {
        return Err(not_found());
    };
    let calendars = CalDav::new(net, credentials(), service.home.clone(), service.quirks)?
        .calendars()
        .await
        .inspect_err(|e| log_failed("the list of calendars", e))?;
    let calendar = NewCalendar {
        home_set: service.home.to_string(),
        discovered: caldav_discovered(&service.quirks),
        password: None,
    };
    Ok((calendar, calendars.len()))
}

/// Which step of a sign-in failed: the person sees the same text for each. `error` names no
/// address, token or URL.
fn log_failed(step: &str, error: &Error) {
    log::warn!("Fastmail sign-in: Hyperbox could not get {step}: {error}");
}

impl Service {
    /// Signs in with Fastmail in the browser (`browser` gets each page; the UI opens it), checks
    /// the account's mail, sending and calendar (`checking` gets its address first), and keeps
    /// the sign-in until [`Service::add_fastmail_account`]. An address that is an Account
    /// already is refused. Cancel works as for [`Service::add_gmail_account`]. `hint`: the
    /// address Fastmail's page offers first.
    pub fn sign_in_with_fastmail(
        &self,
        hint: Option<String>,
        browser: impl Fn(&str) + Send + Sync,
        checking: impl FnOnce(&str) + Send,
    ) -> impl Future<Output = std::result::Result<FastmailSummary, SignInError>> + Send {
        let mut ticket = self.sign_in.begin();
        async move {
            self.keyring()?;
            let (signed_in, summary) = ticket
                .guard(async {
                    let (oauth, grant, address, client) =
                        self.fastmail_grant(hint.as_deref(), &browser).await?;
                    if self.account_with_address(&address).is_some() {
                        return Err(SignInError::AlreadyAdded(address));
                    }
                    checking(&address);
                    let calendar = self.check_fastmail(&address, &grant).await?;
                    let summary = FastmailSummary {
                        address: address.clone(),
                        calendars: calendar.as_ref().map(|(_, count)| *count),
                    };
                    let signed_in = SignedIn {
                        oauth,
                        grant,
                        address,
                        client,
                        calendar: calendar.map(|(calendar, _)| calendar),
                    };
                    Ok((signed_in, summary))
                })
                .await?;
            ticket.commit()?;
            *lock(&self.sign_in.fastmail) = Some(signed_in);
            Ok(summary)
        }
    }

    /// "Add account": saves the Account of the Fastmail sign-in that waits, with its refresh
    /// token in the keyring, and starts its loop. A save that fails takes the Account back.
    pub async fn add_fastmail_account(&self) -> std::result::Result<Account, SignInError> {
        let secrets = self.keyring()?;
        let SignedIn {
            oauth,
            grant,
            address,
            client,
            calendar,
        } = lock(&self.sign_in.fastmail).take().ok_or_else(|| {
            SignInError::Failed(Error::Invalid("Sign in with Fastmail first.".into()))
        })?;
        let _changing = self.account_changes.lock().await;
        if self.account_with_address(&address).is_some() {
            return Err(SignInError::AlreadyAdded(address));
        }
        let (name, tone) = self.new_account_look(&address, hyperbox_providers::FASTMAIL.name);
        let account = fastmail_account(address, name, tone, client, calendar.as_ref());
        let added = self.add_signed_in(account, &secrets, oauth, grant).await;
        match &added {
            Ok(account) => log::info!("Fastmail sign-in: added account {}", account.id.0),
            Err(SignInError::Keyring(e) | SignInError::Failed(e)) => {
                log::warn!("Fastmail sign-in: Hyperbox could not save the account: {e}")
            }
            Err(_) => {}
        }
        added
    }

    /// "Use another account", or Cancel, on "Add this account?": the sign-in is dropped and
    /// nothing is saved. `false` when no sign-in waited.
    pub fn discard_fastmail_sign_in(&self) -> bool {
        lock(&self.sign_in.fastmail).take().is_some()
    }

    /// The sign-in of a new Account, with the client this device has. When Fastmail does not
    /// know that client any more, the device registers again and the page opens once more.
    async fn fastmail_grant(
        &self,
        hint: Option<&str>,
        browser: &(impl Fn(&str) + Send + Sync),
    ) -> std::result::Result<(OAuth, Grant, String, Value), SignInError> {
        let client = self.fastmail_client();
        let saved = client != json!({});
        let signed_in = match self.fastmail_sign_in(client, None, hint, browser).await {
            Err(SignInError::BadClient(_)) if saved => {
                self.fastmail_sign_in(json!({}), None, hint, browser)
                    .await?
            }
            signed_in => signed_in?,
        };
        *lock(&self.sign_in.fastmail_client) = Some(signed_in.3.clone());
        Ok(signed_in)
    }

    /// The client for the next sign-in: the one of the last sign-in that ended well, or of a
    /// Fastmail Account. A sign-in that does not end leaves none, so the next one registers:
    /// Fastmail shows an unknown client only in the browser, and Hyperbox never hears of it.
    fn fastmail_client(&self) -> Value {
        lock(&self.sign_in.fastmail_client)
            .replace(json!({}))
            .or_else(|| {
                self.accounts()
                    .into_iter()
                    .find(signs_in_with_fastmail)
                    .map(|account| account.mail.discovered)
            })
            .unwrap_or_else(|| json!({}))
    }

    /// Starts a Fastmail sign-in with the client in `client` (registered now when it holds
    /// none), gives its page to `browser`, and waits for the grant and its address. The caller's
    /// ticket bounds the wait. The last value is the client, for the Account's record.
    pub(super) async fn fastmail_sign_in(
        &self,
        mut client: Value,
        expected: Option<&str>,
        hint: Option<&str>,
        browser: impl FnOnce(&str) + Send,
    ) -> std::result::Result<(OAuth, Grant, String, Value), SignInError> {
        let registered = self.backends.fastmail().registered(&mut client).await;
        let registered = registered.inspect_err(|e| log_failed("a client", e));
        let oauth = registered.map_err(|e| match e {
            Error::Rejected(reason) => SignInError::BadClient(reason),
            e => SignInError::from(e),
        })?;
        let mut sign_in = oauth
            .sign_in()
            .await
            .inspect_err(|e| log_failed("a sign-in page", e))?;
        if let Some(address) = hint {
            sign_in = sign_in.hint(address);
        }
        if let Some(address) = expected {
            sign_in = sign_in.expecting(address);
        }
        browser(sign_in.url());
        let grant = sign_in.finish().await.map_err(SignInError::from);
        if let Some(line) = grant
            .as_ref()
            .err()
            .and_then(|e| refused_log("Fastmail", e))
        {
            log::warn!("{line}");
        }
        let grant = grant.inspect_err(|e| {
            if let SignInError::Failed(e) = e {
                log_failed("the token", e);
            }
        })?;
        let address = oauth
            .verified_email(&grant)
            .await
            .inspect_err(|e| log_failed("the address", e))?;
        log::info!("Fastmail sign-in: got the address");
        Ok((oauth, grant, address, client))
    }

    /// Reads the account with its new access token: mail and sending must work over JMAP. The
    /// calendar and how many there are; `None` when it cannot be read, which never stops mail
    /// (the calendar page turns it on later).
    async fn check_fastmail(
        &self,
        address: &str,
        grant: &Grant,
    ) -> std::result::Result<Option<(NewCalendar, usize)>, SignInError> {
        let tokens: Arc<dyn TokenSource> = Arc::new(NewToken(grant.access_token().to_owned()));
        let jmap = self.backends.fastmail_jmap(Arc::clone(&tokens))?;
        let session = jmap
            .connect()
            .await
            .inspect_err(|e| log_failed("the JMAP session", e))?;
        if !session.submission {
            log::warn!("Fastmail sign-in: the JMAP session has no submission");
            return Err(SignInError::NotGranted(
                "the JMAP session has no submission".into(),
            ));
        }
        let folders = jmap
            .folders()
            .await
            .inspect_err(|e| log_failed("the folders", e))?;
        log::info!(
            "Fastmail sign-in: mail and sending work, {} folders",
            folders.len()
        );
        match find_calendar(self.backends.caldav_net(), address, tokens).await {
            Ok(found) => {
                log::info!(
                    "Fastmail sign-in: the calendar works, {} calendars",
                    found.1
                );
                Ok(Some(found))
            }
            Err(e) => {
                log::warn!("the new Fastmail account has no calendar: {e}");
                Ok(None)
            }
        }
    }

    /// Revokes the grant of a removed Account that signs in with Fastmail, as
    /// `revoke_google_grants` does at Google: read before the removal deletes it, and sent in the
    /// background.
    pub(super) async fn revoke_fastmail_grant(&self, account: &Account) {
        let Some(secrets) = &self.secrets else {
            return;
        };
        if !signs_in_with_fastmail(account) {
            return;
        }
        let Ok(oauth) = self.backends.fastmail().oauth(account) else {
            log::warn!(
                "a removed account's Fastmail grant is not revoked: its client is not saved"
            );
            return;
        };
        let token = match secrets.load(account.id, SecretKind::RefreshToken).await {
            Ok(Some(token)) => token,
            Ok(None) => return,
            Err(e) => {
                log::warn!("a removed account's grant is not revoked: {e}");
                return;
            }
        };
        self.spawn(async move {
            let revoked = hyperbox_auth::revoke_token(
                oauth.endpoints(),
                "Fastmail",
                Some(oauth.client_id()),
                &token,
            );
            if let Err(e) = revoked.await {
                log::warn!("Fastmail did not revoke a removed account's grant: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests;
