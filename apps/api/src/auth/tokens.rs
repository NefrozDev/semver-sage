//! Checks of the signed tokens the identity service sends server to server.

use anyhow::{Context, bail, ensure};
use jsonwebtoken::{
    AlgorithmFamily, DecodingKey, Header, Validation, decode, decode_header,
    jwk::{Jwk, JwkSet},
};
use serde::Deserialize;
use serde_json::{Map, Value};

/// The event the identity service sends when an account is deleted.
pub const ACCOUNT_DELETED_EVENT: &str = "https://auth.synapseengineering.dev/events/account-deleted";
/// An identifier fixed by the Back-Channel Logout 1.0 spec, never fetched: tokens carry it as is,
/// so it stays http.
pub const BACKCHANNEL_LOGOUT_EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";

const MAX_LOGOUT_TOKEN_AGE_SECS: u64 = 10 * 60;

pub struct Expected<'a> {
    /// The identity service's issuer, e.g. https://auth.synapseengineering.dev/oidc.
    pub issuer: &'a str,
    /// Semver Sage's client id: tokens for another app are refused.
    pub audience: &'a str,
}

/// What a back-channel logout ended.
#[derive(Debug, PartialEq, Eq)]
pub enum EndedSession {
    /// One identity session.
    Session(String),
    /// Every session of the account: the token named no session.
    Account(String),
}

#[derive(Deserialize)]
struct Claims {
    #[serde(default)]
    sub: String,
    #[serde(default)]
    sid: String,
    #[serde(default)]
    events: Map<String, Value>,
    nonce: Option<Value>,
    iat: Option<u64>,
}

/// The key that signed a token, or `None` when the set doesn't have it (yet).
pub fn signing_key<'k>(header: &Header, keys: &'k JwkSet) -> Option<&'k Jwk> {
    match (&header.kid, keys.keys.as_slice()) {
        (Some(kid), _) => keys.find(kid),
        (None, [only]) => Some(only),
        (None, _) => None,
    }
}

pub fn header(token: &str) -> anyhow::Result<Header> {
    decode_header(token).context("Not a signed token")
}

fn verify(token: &str, keys: &JwkSet, expected: &Expected, required: &[&str]) -> anyhow::Result<Claims> {
    let key = signing_key(&header(token)?, keys).context("Signed with an unknown key")?;
    let key = DecodingKey::from_jwk(key)?;
    // Published keys are public: accepting one as a shared secret would let anyone sign.
    ensure!(key.family() != AlgorithmFamily::Hmac, "Not signed with a private key");
    let mut validation = Validation::new_for_family(key.family());
    validation.leeway = 0;
    validation.validate_nbf = true;
    validation.set_issuer(&[expected.issuer]);
    validation.set_audience(&[expected.audience]);
    validation.set_required_spec_claims(required);
    Ok(decode::<Claims>(token, &key, &validation)?.claims)
}

/// Checks a back-channel logout token (OpenID Connect Back-Channel Logout 1.0): signed by the
/// identity service for Semver Sage, recent, with the logout event, naming a session or an account,
/// and without a nonce.
pub fn verify_logout_token(token: &str, keys: &JwkSet, expected: &Expected) -> anyhow::Result<EndedSession> {
    let claims = verify(token, keys, expected, &["iss", "aud"])?;
    let now = jsonwebtoken::get_current_timestamp();
    let age = claims.iat.and_then(|iat| now.checked_sub(iat)).context("Not issued in the past")?;
    ensure!(age <= MAX_LOGOUT_TOKEN_AGE_SECS, "Too old");
    ensure!(claims.events.contains_key(BACKCHANNEL_LOGOUT_EVENT), "Not a logout token");
    ensure!(claims.nonce.is_none(), "A logout token has no nonce");
    match (claims.sid, claims.sub) {
        (sid, _) if !sid.is_empty() => Ok(EndedSession::Session(sid)),
        (_, sub) if !sub.is_empty() => Ok(EndedSession::Account(sub)),
        _ => bail!("Names no session and no account"),
    }
}

/// Checks an account deletion notice (a Security Event Token): signed by the identity service for
/// Semver Sage, typed secevent+jwt, with the deletion event. Returns the deleted account's id.
pub fn verify_account_deletion(token: &str, keys: &JwkSet, expected: &Expected) -> anyhow::Result<String> {
    let typ = header(token)?.typ.unwrap_or_default().to_ascii_lowercase();
    ensure!(typ.strip_prefix("application/").unwrap_or(&typ) == "secevent+jwt", "Not a security event");
    let claims = verify(token, keys, expected, &["iss", "aud", "sub", "exp"])?;
    ensure!(!claims.sub.is_empty(), "Names no account");
    ensure!(claims.events.contains_key(ACCOUNT_DELETED_EVENT), "Not an account deletion");
    Ok(claims.sub)
}
