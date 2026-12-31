//! Semver Sage as a client of the Synapse identity service (OpenID Connect).

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, ensure};
use futures::{FutureExt, future::BoxFuture};
use jsonwebtoken::jwk::JwkSet;
use openidconnect::{
    AdditionalClaims, AdditionalProviderMetadata, AuthorizationCode, ClaimsVerificationError, Client, ClientId,
    ClientSecret, CsrfToken, EmptyExtraTokenFields, EndSessionUrl, HttpRequest, HttpResponse, IdTokenFields, IssuerUrl,
    LanguageTag, LogoutRequest, Nonce, PkceCodeChallenge, PkceCodeVerifier, PostLogoutRedirectUrl, ProviderMetadata,
    RedirectUrl, Scope, SignatureVerificationError, StandardErrorResponse, StandardTokenResponse,
    core::{
        CoreAuthDisplay, CoreAuthPrompt, CoreAuthenticationFlow, CoreClaimName, CoreClaimType, CoreClientAuthMethod,
        CoreErrorResponseType, CoreGenderClaim, CoreGrantType, CoreJsonWebKey, CoreJweContentEncryptionAlgorithm,
        CoreJweKeyManagementAlgorithm, CoreJwsSigningAlgorithm, CoreResponseMode, CoreResponseType, CoreRevocableToken,
        CoreRevocationErrorResponse, CoreSubjectIdentifierType, CoreTokenIntrospectionResponse, CoreTokenType,
    },
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::{
    config::AuthConfig,
    sessions::SessionUser,
    tokens::{self, EndedSession, Expected},
};

const TIMEOUT: Duration = Duration::from_secs(10);
/// Tokens that name an unknown key fetch the keys again, at most this often: anyone can send one.
const REFRESH_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProviderExtras {
    end_session_endpoint: Option<EndSessionUrl>,
    /// The service names itself in callbacks (RFC 9207).
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}
impl AdditionalProviderMetadata for ProviderExtras {}

type Metadata = ProviderMetadata<
    ProviderExtras,
    CoreAuthDisplay,
    CoreClientAuthMethod,
    CoreClaimName,
    CoreClaimType,
    CoreGrantType,
    CoreJweContentEncryptionAlgorithm,
    CoreJweKeyManagementAlgorithm,
    CoreJsonWebKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;

/// The identity session, for back-channel logouts.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionClaim {
    sid: Option<String>,
}
impl AdditionalClaims for SessionClaim {}

type TokenResponse = StandardTokenResponse<
    IdTokenFields<
        SessionClaim,
        EmptyExtraTokenFields,
        CoreGenderClaim,
        CoreJweContentEncryptionAlgorithm,
        CoreJwsSigningAlgorithm,
    >,
    CoreTokenType,
>;

type OidcClient<Auth, Token, UserInfo> = Client<
    SessionClaim,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    TokenResponse,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    Auth,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    openidconnect::EndpointNotSet,
    Token,
    UserInfo,
>;
type DiscoveredClient =
    OidcClient<openidconnect::EndpointSet, openidconnect::EndpointMaybeSet, openidconnect::EndpointMaybeSet>;

/// The secrets of one sign-in, kept in a short-lived cookie until the callback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInChecks {
    pub state: String,
    pub nonce: String,
    pub code_verifier: String,
}

/// What the identity service sends the browser back with.
#[derive(Debug, Default, Deserialize)]
pub struct Callback {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub state: String,
    pub iss: Option<String>,
}

struct Provider {
    metadata: Metadata,
    /// The same keys as in `metadata`, as `jsonwebtoken` reads them.
    keys: JwkSet,
    fetched: Instant,
}

/// The code flow with PKCE, the sign-out address, and the checks of what the service sends back.
/// Discovery is lazy and retried, so the API starts while the service is down.
#[derive(Clone)]
pub struct Identity {
    config: Arc<AuthConfig>,
    http: reqwest::Client,
    provider: Arc<Mutex<Option<Arc<Provider>>>>,
}

impl Identity {
    pub fn new(config: Arc<AuthConfig>) -> anyhow::Result<Self> {
        // A redirect could point the token request, and the client secret, somewhere else.
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(TIMEOUT).build()?;
        Ok(Self { config, http, provider: Arc::default() })
    }

    /// `openidconnect` brings no HTTP client of its own here: it sends its requests through ours.
    fn sender(&self) -> impl Fn(HttpRequest) -> BoxFuture<'static, Result<HttpResponse, reqwest::Error>> + use<> {
        let http = self.http.clone();
        move |request| {
            let http = http.clone();
            async move {
                let mut answer = http.execute(request.try_into()?).await?;
                let (status, headers) = (answer.status(), std::mem::take(answer.headers_mut()));
                let mut response = HttpResponse::new(answer.bytes().await?.into());
                *response.status_mut() = status;
                *response.headers_mut() = headers;
                Ok(response)
            }
            .boxed()
        }
    }

    async fn discover(&self) -> anyhow::Result<Arc<Provider>> {
        let send = self.sender();
        let issuer = IssuerUrl::new(self.config.issuer.to_string())?;
        let metadata =
            Metadata::discover_async(issuer, &send).await.context("The identity service cannot be reached")?;
        let keys = serde_json::from_value(serde_json::to_value(metadata.jwks())?)?;
        Ok(Arc::new(Provider { metadata, keys, fetched: Instant::now() }))
    }

    /// The service's addresses and keys, fetched on first use.
    async fn provider(&self) -> anyhow::Result<Arc<Provider>> {
        // Held while fetching, so simultaneous sign-ins share one discovery.
        let mut known = self.provider.lock().await;
        if let Some(provider) = known.as_ref() {
            return Ok(provider.clone());
        }
        Ok(known.insert(self.discover().await?).clone())
    }

    /// Fetches the service's keys again: something is signed with one we don't know.
    async fn refreshed_provider(&self) -> anyhow::Result<Arc<Provider>> {
        let mut known = self.provider.lock().await;
        if let Some(recent) = known.as_ref().filter(|provider| provider.fetched.elapsed() < REFRESH_COOLDOWN) {
            return Ok(recent.clone());
        }
        Ok(known.insert(self.discover().await?).clone())
    }

    fn client(&self, provider: &Provider) -> anyhow::Result<DiscoveredClient> {
        let redirect = RedirectUrl::from_url(self.config.public("/api/auth/callback")?);
        Ok(OidcClient::from_provider_metadata(
            provider.metadata.clone(),
            ClientId::new(self.config.client_id.clone()),
            Some(ClientSecret::new(self.config.client_secret.clone())),
        )
        .set_redirect_uri(redirect))
    }

    /// Where to send the browser to sign in, and the secrets that prove it is the one coming back.
    pub async fn start_sign_in(&self) -> anyhow::Result<(String, SignInChecks)> {
        let provider = self.provider().await?;
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state, nonce) = self
            .client(&provider)?
            .authorize_url(CoreAuthenticationFlow::AuthorizationCode, CsrfToken::new_random, Nonce::new_random)
            .add_scope(Scope::new("profile".into()))
            .add_ui_locale(LanguageTag::new("en".into()))
            .set_pkce_challenge(challenge)
            .url();
        let checks = SignInChecks {
            state: state.into_secret(),
            nonce: nonce.secret().clone(),
            code_verifier: verifier.into_secret(),
        };
        Ok((url.into(), checks))
    }

    /// Exchanges the code, checking state, nonce, PKCE and the ID token's signature, issuer and
    /// audience. Returns the person and their identity session.
    pub async fn finish_sign_in(
        &self,
        callback: Callback,
        checks: SignInChecks,
    ) -> anyhow::Result<(SessionUser, Option<String>)> {
        ensure!(callback.state == checks.state, "The state is not this browser's");
        let provider = self.provider().await?;
        // Another service's answer must not be taken for this one's (mix-up attack).
        let named = callback.iss.as_deref();
        let must_be_named = provider.metadata.additional_metadata().authorization_response_iss_parameter_supported;
        ensure!(
            named.map_or(!must_be_named, |iss| iss == provider.metadata.issuer().as_str()),
            "The answer comes from another issuer"
        );

        let client = self.client(&provider)?;
        let send = self.sender();
        let tokens = client
            .exchange_code(AuthorizationCode::new(callback.code))?
            .set_pkce_verifier(PkceCodeVerifier::new(checks.code_verifier))
            .request_async(&send)
            .await?;
        let id_token = tokens.extra_fields().id_token().context("The identity service sent no ID token")?;
        let nonce = Nonce::new(checks.nonce);
        let claims = match id_token.claims(&client.id_token_verifier(), &nonce) {
            Err(ClaimsVerificationError::SignatureVerification(SignatureVerificationError::NoMatchingKey)) => {
                // The service changed its keys since the last discovery.
                let provider = self.refreshed_provider().await?;
                id_token.claims(&self.client(&provider)?.id_token_verifier(), &nonce)?.clone()
            }
            claims => claims?.clone(),
        };
        let username = claims.preferred_username().context("The ID token has no preferred_username")?;
        let user = SessionUser { sub: claims.subject().to_string(), username: username.to_string() };
        ensure!(!user.sub.is_empty() && !user.username.is_empty(), "The ID token names no one");
        Ok((user, claims.additional_claims().sid.clone().filter(|sid| !sid.is_empty())))
    }

    /// Where to send the browser once Semver Sage's session is gone: every app signs out.
    pub async fn sign_out_url(&self) -> anyhow::Result<String> {
        let provider = self.provider().await?;
        let endpoint = provider.metadata.additional_metadata().end_session_endpoint.clone();
        let request = LogoutRequest::from(endpoint.context("The identity service has no sign-out address")?)
            .set_client_id(ClientId::new(self.config.client_id.clone()))
            .set_post_logout_redirect_uri(PostLogoutRedirectUrl::from_url(self.config.public("/")?));
        Ok(request.http_get_url().into())
    }

    /// The provider whose keys include the one that signed `token`.
    async fn provider_for(&self, token: &str) -> anyhow::Result<Arc<Provider>> {
        let header = tokens::header(token)?;
        let provider = self.provider().await?;
        if tokens::signing_key(&header, &provider.keys).is_some() {
            return Ok(provider);
        }
        self.refreshed_provider().await
    }

    fn expected(&self) -> Expected<'_> {
        Expected { issuer: self.config.issuer.as_str(), audience: &self.config.client_id }
    }

    pub async fn verify_logout_token(&self, token: &str) -> anyhow::Result<EndedSession> {
        tokens::verify_logout_token(token, &self.provider_for(token).await?.keys, &self.expected())
    }

    /// The id of the account the notice says was deleted.
    pub async fn verify_account_deletion(&self, token: &str) -> anyhow::Result<String> {
        tokens::verify_account_deletion(token, &self.provider_for(token).await?.keys, &self.expected())
    }
}
