//! The typed Account record (contract v13): its services in JSON columns, and the OAuth grants
//! they use in `oauth_grants`.

use std::borrow::Cow;

use hyperbox_core::contract::model::{Account, AccountId, CredentialRef, GrantId};
use hyperbox_core::contract::{Error, Result};
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::Db;
use crate::codec::{self, Json, Word};

const SENDER_NAME: &str = "sender_name";

/// Decodes RFC 2047 encoded-words in an Account's sender name (`settings["sender_name"]`) and
/// alias display names (`identities[*].address.name`), collapsing whitespace and control
/// characters on any value that contained `=?`. Plain names without `=?` stay untouched. Returns
/// whether anything changed.
pub fn normalize_sender_names(account: &mut Account) -> bool {
    let mut changed = false;
    if let Some(settings) = account.settings.as_object_mut()
        && let Some(raw) = settings
            .get(SENDER_NAME)
            .and_then(Value::as_str)
            .filter(|s| s.contains("=?"))
    {
        match decode_display_name(raw) {
            Some(decoded) if decoded != raw => {
                settings.insert(SENDER_NAME.into(), Value::String(decoded));
                changed = true;
            }
            None => {
                settings.remove(SENDER_NAME);
                changed = true;
            }
            Some(_) => {}
        }
    }
    for identity in &mut account.identities {
        if let Some(raw) = identity.address.name.as_deref()
            && raw.contains("=?")
        {
            let next = decode_display_name(raw);
            if next.as_deref() != Some(raw) {
                identity.address.name = next;
                changed = true;
            }
        }
    }
    changed
}

/// Borrows `account` when no sender or alias name contains `=?`, else returns a normalized copy.
pub(crate) fn normalized(account: &Account) -> Cow<'_, Account> {
    let has_encoded_sender = account
        .settings
        .get(SENDER_NAME)
        .and_then(Value::as_str)
        .is_some_and(|s| s.contains("=?"));
    let has_encoded_alias = account
        .identities
        .iter()
        .any(|i| i.address.name.as_deref().is_some_and(|s| s.contains("=?")));
    if !has_encoded_sender && !has_encoded_alias {
        return Cow::Borrowed(account);
    }
    let mut owned = account.clone();
    if normalize_sender_names(&mut owned) {
        Cow::Owned(owned)
    } else {
        Cow::Borrowed(account)
    }
}

fn decode_display_name(raw: &str) -> Option<String> {
    let decoded = hyperbox_mime::decode_encoded_words(raw);
    let cleaned = decoded
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

pub fn all(conn: &Connection) -> Result<Vec<Account>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, address, name, tone, settings, profile, identities, mail, submit,
                calendar, semantics
             FROM accounts ORDER BY id",
        )
        .db()?;
    stmt.query_map([], |r| {
        Ok(Account {
            id: AccountId(r.get(0)?),
            address: r.get(1)?,
            name: r.get(2)?,
            tone: r.get(3)?,
            settings: r.get::<_, Json<_>>(4)?.0,
            profile: r.get::<_, Word<_>>(5)?.0,
            identities: r.get::<_, Json<_>>(6)?.0,
            mail: r.get::<_, Json<_>>(7)?.0,
            submit: r.get::<_, Json<_>>(8)?.0,
            calendar: r.get::<_, Json<_>>(9)?.0,
            semantics: r.get::<_, Json<_>>(10)?.0,
        })
    })
    .db()?
    .collect::<rusqlite::Result<_>>()
    .db()
}

/// Writes the services of the Account `id` and makes its `oauth_grants` rows the grants they
/// use. A grant that stays keeps its row (and its scopes).
pub fn save_services(conn: &Connection, id: AccountId, account: &Account) -> Result<()> {
    let grants = grants(account);
    let issuer = account.profile.issuer();
    if issuer.is_none() && !grants.is_empty() {
        return Err(Error::Invalid(format!(
            "the {:?} profile has no OAuth issuer",
            account.profile
        )));
    }
    conn.execute(
        "UPDATE accounts SET profile = ?, identities = ?, mail = ?, submit = ?, calendar = ?,
            semantics = ? WHERE id = ?",
        params![
            codec::word(&account.profile)?,
            codec::json(&account.identities)?,
            codec::json(&account.mail)?,
            codec::json(&account.submit)?,
            codec::json(&account.calendar)?,
            codec::json(&account.semantics)?,
            id.0,
        ],
    )
    .db()?;
    let kept = codec::json(&grants.iter().map(codec::word).collect::<Result<Vec<_>>>()?)?;
    conn.execute(
        r#"DELETE FROM oauth_grants WHERE account = ?
            AND "grant" NOT IN (SELECT value FROM json_each(?))"#,
        params![id.0, kept],
    )
    .db()?;
    let Some(issuer) = issuer else {
        return Ok(());
    };
    for grant in &grants {
        conn.execute(
            r#"INSERT INTO oauth_grants(account, "grant", issuer) VALUES (?, ?, ?)
                ON CONFLICT (account, "grant") DO UPDATE SET issuer = excluded.issuer"#,
            params![id.0, codec::word(grant)?, codec::word(&issuer)?],
        )
        .db()?;
    }
    Ok(())
}

/// The OAuth grants the Account's services use, each once.
fn grants(account: &Account) -> Vec<GrantId> {
    let mut grants = Vec::new();
    let credentials = [
        Some(&account.mail.credential),
        Some(&account.submit.credential),
        account.calendar.as_ref().map(|c| &c.credential),
    ];
    for credential in credentials.into_iter().flatten() {
        if let CredentialRef::OAuth { grant } = credential
            && !grants.contains(grant)
        {
            grants.push(*grant);
        }
    }
    grants
}
