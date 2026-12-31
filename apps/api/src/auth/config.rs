use std::env;

use anyhow::Context;
use reqwest::Url;
use semver_sage_core::config::load_env;

const DEFAULT_SESSION_DAYS: i64 = 30;

/// How Semver Sage signs in with the Synapse identity service.
#[derive(Clone, PartialEq)]
pub struct AuthConfig {
    /// The identity service's issuer, e.g. https://auth.synapseengineering.dev/oidc.
    pub issuer: Url,
    pub client_id: String,
    pub client_secret: String,
    /// Where people open Semver Sage: the callback and the sign-out return are built from it.
    pub public_url: Url,
    /// The Synapse account page, linked from the header.
    pub account_url: String,
    pub session_days: i64,
    /// Cookies are Secure whenever the site is served over https.
    pub secure_cookies: bool,
}

impl AuthConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        load_env();
        Self::from_vars(|name| env::var(name).ok())
    }

    /// The defaults match the identity service's development clients file.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let text = |name: &str, fallback: &str| {
            var(name).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).unwrap_or_else(|| fallback.to_owned())
        };
        let url = |name: &str, fallback: &str| {
            Url::parse(text(name, fallback).trim_end_matches('/')).with_context(|| format!("{name} is not a URL"))
        };
        let issuer = url("OIDC_ISSUER", "http://localhost:4300/oidc")?;
        let public_url = url("PUBLIC_URL", "http://localhost:4200")?;
        Ok(Self {
            // The account page sits next to the issuer: https://auth.example/oidc → https://auth.example/account.
            account_url: issuer.join("/account")?.into(),
            issuer,
            client_id: text("OIDC_CLIENT_ID", "semver-sage"),
            client_secret: text("OIDC_CLIENT_SECRET", "semver-sage-development-secret"),
            session_days: text("SESSION_TTL_DAYS", "")
                .parse()
                .ok()
                .filter(|days| (1..=36_500).contains(days))
                .unwrap_or(DEFAULT_SESSION_DAYS),
            secure_cookies: public_url.scheme() == "https",
            public_url,
        })
    }

    /// An address of Semver Sage itself.
    pub fn public(&self, path: &str) -> anyhow::Result<Url> {
        Ok(self.public_url.join(path)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(vars: &[(&str, &str)]) -> AuthConfig {
        AuthConfig::from_vars(|name| vars.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned())).unwrap()
    }

    #[test]
    fn defaults_to_the_identity_services_development_client() {
        let config = config(&[]);
        assert_eq!(config.issuer.as_str(), "http://localhost:4300/oidc");
        assert_eq!(config.client_id, "semver-sage");
        assert_eq!(config.client_secret, "semver-sage-development-secret");
        assert_eq!(config.public("/api/auth/callback").unwrap().as_str(), "http://localhost:4200/api/auth/callback");
        assert_eq!(config.account_url, "http://localhost:4300/account");
        assert_eq!(config.session_days, 30);
        assert!(!config.secure_cookies);
    }

    #[test]
    fn reads_production_settings_and_makes_cookies_secure_over_https() {
        let config = config(&[
            ("OIDC_ISSUER", "https://auth.synapseengineering.dev/oidc/"),
            ("OIDC_CLIENT_SECRET", " s3cret "),
            ("PUBLIC_URL", "https://semversage.synapseengineering.dev//"),
            ("SESSION_TTL_DAYS", "7"),
        ]);
        assert_eq!(config.issuer.as_str(), "https://auth.synapseengineering.dev/oidc");
        assert_eq!(config.client_secret, "s3cret");
        assert_eq!(config.public("/").unwrap().as_str(), "https://semversage.synapseengineering.dev/");
        assert_eq!(config.account_url, "https://auth.synapseengineering.dev/account");
        assert_eq!(config.session_days, 7);
        assert!(config.secure_cookies);
    }

    #[test]
    fn ignores_an_invalid_session_ttl() {
        for ttl in ["0", "-3", "1.5", "week"] {
            assert_eq!(config(&[("SESSION_TTL_DAYS", ttl)]).session_days, 30, "{ttl}");
        }
    }
}
