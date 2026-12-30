//! The API over real connections, with a fake identity service and a real Postgres for the
//! sessions (`npm run db:up`, `TEST_DATABASE_URL`).
#![allow(clippy::unwrap_used)]

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use aws_lc_rs::{
    encoding::{AsDer, Pkcs8V1Der},
    rsa::KeySize,
    signature::RsaKeyPair,
};
use axum::{
    Form, Json, Router,
    extract::State,
    http::HeaderMap,
    routing::{get, post},
};
use base64::{Engine, prelude::BASE64_STANDARD, prelude::BASE64_URL_SAFE_NO_PAD};
use futures::{FutureExt, StreamExt, future::BoxFuture, stream};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, get_current_timestamp, jwk::Jwk};
use reqwest::{Client, Response, StatusCode, Url, header, redirect::Policy};
use semver_sage_api::{
    App, AppConfig,
    answer::Retrieval,
    auth::{
        Auth, AuthConfig, SessionUser, Sessions,
        tokens::{ACCOUNT_DELETED_EVENT, BACKCHANNEL_LOGOUT_EVENT, EndedSession},
    },
    router,
};
use semver_sage_core::{
    Framework,
    config::env_or,
    db::create_pool,
    llm::{ChatMessage, LlmProvider, TokenStream},
    migrate::run_migrations,
    retriever::HistoryResult,
    scope::SearchScope,
    types::{Citation, IndexedVersion},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::{OffsetDateTime, macros::datetime};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
};

// ---- the app under test ----

struct OneVersion;

impl Retrieval for OneVersion {
    fn indexed_versions(&self) -> BoxFuture<'_, anyhow::Result<Vec<IndexedVersion>>> {
        let version = IndexedVersion {
            framework: Framework::Vue,
            version: "3".into(),
            version_num: 3_000_000,
            docs_base_url: "https://vuejs.org".into(),
            chunk_count: 1,
            ingested_at: "2026-12-30T00:00:00.000Z".into(),
        };
        async { Ok(vec![version]) }.boxed()
    }

    fn search<'a>(
        &'a self,
        _question: &'a str,
        _scope: &'a SearchScope,
        _top_k: i64,
    ) -> BoxFuture<'a, anyhow::Result<Vec<Citation>>> {
        let citation = Citation {
            n: 1,
            framework: Framework::Vue,
            version: "3".into(),
            first_version: "3".into(),
            last_version: "3".into(),
            url: "https://vuejs.org/x".into(),
            page_title: "Page".into(),
            section: "Section".into(),
            snippet: "Text".into(),
        };
        async { Ok(vec![citation]) }.boxed()
    }

    fn search_history<'a>(
        &'a self,
        _question: &'a str,
        _topics: &'a [String],
        _scope: &'a SearchScope,
    ) -> BoxFuture<'a, anyhow::Result<Option<HistoryResult>>> {
        async { Ok(None) }.boxed()
    }
}

/// Says "é", then nothing more; `cancelled` tells when its request is dropped.
struct EndlessLlm {
    cancelled: Arc<Notify>,
}

struct NotifyOnDrop(Arc<Notify>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl LlmProvider for EndlessLlm {
    fn name(&self) -> String {
        "endless/llm".into()
    }

    fn stream(&self, _messages: Vec<ChatMessage>) -> TokenStream {
        let guard = NotifyOnDrop(self.cancelled.clone());
        let silence = stream::once(async move {
            let _guard = guard;
            std::future::pending().await
        });
        stream::iter([Ok("é".to_owned())]).chain(silence).boxed()
    }
}

async fn listen() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}

struct Api {
    url: String,
    address: SocketAddr,
    cancelled: Arc<Notify>,
    /// Does not follow redirects, nor keep cookies.
    http: Client,
}

struct Options {
    issuer: String,
    pool: PgPool,
    rate_limit: usize,
    trust_proxy: bool,
    static_dir: Option<PathBuf>,
    public_url: Option<&'static str>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            // Nothing listens there: the identity service is down.
            issuer: "http://127.0.0.1:9/oidc".into(),
            pool: create_pool("postgres://nobody@127.0.0.1:9/none").unwrap(),
            rate_limit: 1000,
            trust_proxy: false,
            static_dir: None,
            public_url: None,
        }
    }
}

impl Api {
    async fn start(options: Options) -> Self {
        let (listener, address) = listen().await;
        let url = format!("http://{address}");
        let public_url = options.public_url.map_or_else(|| url.clone(), str::to_owned);
        let config = AuthConfig::from_vars(|name| match name {
            "OIDC_ISSUER" => Some(options.issuer.clone()),
            "PUBLIC_URL" => Some(public_url.clone()),
            _ => None,
        });
        let cancelled = Arc::new(Notify::new());
        let app = App {
            retrieval: Arc::new(OneVersion),
            llm: Arc::new(EndlessLlm { cancelled: cancelled.clone() }),
            auth: Auth::new(config.unwrap(), options.pool.clone()).unwrap(),
            pool: options.pool,
        };
        let config = AppConfig {
            rate_limit: options.rate_limit,
            trust_proxy: options.trust_proxy,
            static_dir: options.static_dir,
        };
        let service = router(app, config).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, service).await });
        let http = Client::builder().redirect(Policy::none()).build().unwrap();
        Self { url, address, cancelled, http }
    }

    async fn get(&self, path: &str) -> Response {
        self.http.get(format!("{}{path}", self.url)).send().await.unwrap()
    }

    async fn get_with_cookie(&self, path: &str, cookie: &str) -> Response {
        self.http.get(format!("{}{path}", self.url)).header(header::COOKIE, cookie).send().await.unwrap()
    }

    async fn username(&self, cookie: &str) -> Value {
        let response = self.get_with_cookie("/api/auth/session", cookie).await;
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Value>().await.unwrap()["username"].clone()
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.post(format!("{}{path}", self.url))
    }
}

fn location(response: &Response) -> &str {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    response.headers()[header::LOCATION].to_str().unwrap()
}

fn set_cookies(response: &Response) -> Vec<&str> {
    response.headers().get_all(header::SET_COOKIE).iter().map(|value| value.to_str().unwrap()).collect()
}

/// `name=value` of a Set-Cookie header, as a browser sends it back.
fn sent_back(set_cookie: &str) -> String {
    set_cookie.split(';').next().unwrap().to_owned()
}

async fn error(response: Response) -> (u16, String) {
    let status = response.status().as_u16();
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["statusCode"], status);
    (status, body["message"].as_str().unwrap().to_owned())
}

/// A test database of this suite's own: the ingestion's tests empty theirs.
async fn database() -> PgPool {
    static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    let url = env_or("TEST_DATABASE_URL", "postgres://sage:sage@localhost:5432/semver_sage_test");
    let mut own = Url::parse(&url).unwrap();
    own.set_path("semver_sage_api_test");
    MIGRATED
        .get_or_init(|| async {
            let mut server = Url::parse(&url).unwrap();
            server.set_path("postgres");
            let admin = create_pool(server.as_str()).unwrap();
            let _exists = sqlx::query("CREATE DATABASE semver_sage_api_test").execute(&admin).await;
            run_migrations(&create_pool(own.as_str()).unwrap()).await.unwrap();
        })
        .await;
    create_pool(own.as_str()).unwrap()
}

/// An id no other test uses: they share the sessions table.
fn unique(name: &str) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

// ---- a fake identity service ----

struct Signer {
    kid: &'static str,
    key: EncodingKey,
}

impl Signer {
    fn new(kid: &'static str) -> Self {
        let pair = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let pkcs8 = AsDer::<Pkcs8V1Der>::as_der(&pair).unwrap();
        // `EncodingKey` signs with the bare RSA key: PKCS#8 wraps a 2048-bit one in a 26-byte header.
        Self { kid, key: EncodingKey::from_rsa_der(&pkcs8.as_ref()[26..]) }
    }

    fn jwk(&self) -> Value {
        let mut jwk = Jwk::from_encoding_key(&self.key, Algorithm::RS256).unwrap();
        jwk.common.key_id = Some(self.kid.to_owned());
        let mut jwk = serde_json::to_value(jwk).unwrap();
        jwk["use"] = "sig".into();
        jwk
    }

    fn sign(&self, typ: &str, claims: &Value) -> String {
        let header = Header { kid: Some(self.kid.into()), typ: Some(typ.into()), ..Header::new(Algorithm::RS256) };
        encode(&header, claims, &self.key).unwrap()
    }
}

// Generating RSA keys is slow in tests: the suite shares two.
static SERVICE_KEY: LazyLock<Signer> = LazyLock::new(|| Signer::new("k1"));
static OTHER_KEY: LazyLock<Signer> = LazyLock::new(|| Signer::new("k2"));

struct Idp {
    issuer: String,
    /// Claims to put in the ID token over the valid ones; `null` removes one.
    overrides: Value,
    signer: &'static Signer,
    published: &'static Signer,
    /// The token request's form and Authorization header.
    exchanges: Mutex<Vec<(Value, String)>>,
    /// The nonce of the sign-in under way.
    nonce: Mutex<String>,
}

fn merged(mut claims: Value, overrides: &Value) -> Value {
    for (name, value) in overrides.as_object().into_iter().flatten() {
        if value.is_null() {
            claims.as_object_mut().unwrap().remove(name);
        } else {
            claims[name] = value.clone();
        }
    }
    claims
}

async fn token(State(idp): State<Arc<Idp>>, headers: HeaderMap, Form(form): Form<Value>) -> Json<Value> {
    let authorization = headers[header::AUTHORIZATION].to_str().unwrap().to_owned();
    idp.exchanges.lock().unwrap().push((form, authorization));
    let claims = json!({
        "iss": idp.issuer, "aud": "semver-sage", "sub": "u1", "preferred_username": "ada", "sid": "sid-1",
        "nonce": *idp.nonce.lock().unwrap(), "iat": get_current_timestamp(), "exp": get_current_timestamp() + 600,
    });
    let id_token = idp.signer.sign("JWT", &merged(claims, &idp.overrides));
    Json(json!({ "access_token": "at", "token_type": "Bearer", "id_token": id_token }))
}

impl Idp {
    async fn start(overrides: Value, signer: &'static Signer, published: &'static Signer) -> Arc<Self> {
        let (listener, address) = listen().await;
        let issuer = format!("http://{address}/oidc");
        let idp = Arc::new(Self {
            issuer: issuer.clone(),
            overrides,
            signer,
            published,
            exchanges: Mutex::default(),
            nonce: Mutex::default(),
        });
        let metadata = json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/auth"),
            "token_endpoint": format!("{issuer}/token"),
            "end_session_endpoint": format!("{issuer}/session/end"),
            "jwks_uri": format!("{issuer}/jwks"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
            "authorization_response_iss_parameter_supported": true,
        });
        let app = Router::new()
            .route("/oidc/.well-known/openid-configuration", get(|| async { Json(metadata) }))
            .route(
                "/oidc/jwks",
                get(|State(idp): State<Arc<Self>>| async move { Json(json!({ "keys": [idp.published.jwk()] })) }),
            )
            .route("/oidc/token", post(token))
            .with_state(idp.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        idp
    }

    async fn honest() -> Arc<Self> {
        Self::start(json!({}), &SERVICE_KEY, &SERVICE_KEY).await
    }

    fn server_token(&self, signer: &Signer, typ: &str, overrides: &Value) -> String {
        let now = get_current_timestamp();
        let claims = json!({ "iss": self.issuer, "aud": "semver-sage", "iat": now, "exp": now + 600, "jti": "j1" });
        signer.sign(typ, &merged(claims, overrides))
    }
}

/// Starts signing in as a browser would: the pending cookie, and the authorization URL's parameters.
async fn start_sign_in(api: &Api, idp: &Idp, query: &str) -> (String, Value) {
    let response = api.get(&format!("/api/auth/login{query}")).await;
    let url = Url::parse(location(&response)).unwrap();
    let parameters: serde_json::Map<String, Value> =
        url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned().into())).collect();
    *idp.nonce.lock().unwrap() = parameters["nonce"].as_str().unwrap().to_owned();
    (sent_back(set_cookies(&response)[0]), Value::Object(parameters))
}

fn callback(parameters: &Value, idp: &Idp) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("code", "c")
        .append_pair("state", parameters["state"].as_str().unwrap())
        .append_pair("iss", &idp.issuer)
        .finish();
    format!("/api/auth/callback?{query}")
}

async fn sign_in(api: &Api, idp: &Idp) -> Response {
    let (cookie, parameters) = start_sign_in(api, idp, "?returnTo=%2F%3Fq%3Dfilters").await;
    api.get_with_cookie(&callback(&parameters, idp), &cookie).await
}

// ---- signing in ----

#[tokio::test]
async fn asks_for_the_code_flow_with_pkce_back_to_the_registered_callback() {
    let idp = Idp::honest().await;
    let api = Api::start(Options { issuer: idp.issuer.clone(), ..Options::default() }).await;
    let response = api.get("/api/auth/login?returnTo=%2F%3Fq%3Dfilters").await;

    let cookie = set_cookies(&response)[0].to_owned();
    assert!(cookie.starts_with("semver_sage_sign_in=%7B%22state%22"), "{cookie}");
    assert!(cookie.contains("Path=/api/auth;") && cookie.ends_with("HttpOnly; SameSite=Lax"), "{cookie}");
    let url = Url::parse(location(&response)).unwrap();
    assert!(url.as_str().starts_with(&format!("{}/auth?", idp.issuer)));

    let (_, first) = start_sign_in(&api, &idp, "").await;
    let (_, second) = start_sign_in(&api, &idp, "").await;
    assert_eq!(first["client_id"], "semver-sage");
    assert_eq!(first["response_type"], "code");
    assert_eq!(first["redirect_uri"], format!("{}/api/auth/callback", api.url));
    assert_eq!(first["scope"], "openid profile");
    assert_eq!(first["code_challenge_method"], "S256");
    assert_eq!(first["ui_locales"], "en");
    for secret in ["state", "nonce", "code_challenge"] {
        assert_ne!(first[secret], second[secret], "{secret} must be new for every sign-in");
    }
}

#[tokio::test]
async fn opens_a_session_and_returns_where_the_sign_in_started() {
    let idp = Idp::honest().await;
    let api = Api::start(Options { issuer: idp.issuer.clone(), pool: database().await, ..Options::default() }).await;
    let (pending, parameters) = start_sign_in(&api, &idp, "?returnTo=%2F%3Fq%3Dfilters").await;
    let response = api.get_with_cookie(&callback(&parameters, &idp), &format!("theme=dark; {pending}")).await;

    assert_eq!(location(&response), "/?q=filters");
    let cookies = set_cookies(&response);
    assert!(cookies[0].starts_with("semver_sage_sign_in=; Path=/api/auth; Expires=Thu, 01 Jan 1970"), "{cookies:?}");
    assert!(cookies[1].starts_with("semver_sage_session=") && cookies[1].contains("Path=/api;"), "{cookies:?}");

    // The secret went in the header, and the verifier matches the challenge sent before.
    let (form, authorization) = idp.exchanges.lock().unwrap()[0].clone();
    let basic = BASE64_STANDARD.encode("semver-sage:semver-sage-development-secret");
    assert_eq!(authorization, format!("Basic {basic}"));
    assert_eq!((&form["grant_type"], &form["code"]), (&json!("authorization_code"), &json!("c")));
    let challenge = BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_str().unwrap()));
    assert_eq!(parameters["code_challenge"], challenge);

    let session = sent_back(cookies[1]);
    assert_eq!(api.username(&session).await, "ada");
    assert_eq!(api.username("semver_sage_session=made-up").await, Value::Null);
}

#[tokio::test]
async fn never_returns_to_another_site() {
    let idp = Idp::honest().await;
    let api = Api::start(Options { issuer: idp.issuer.clone(), pool: database().await, ..Options::default() }).await;
    let (cookie, parameters) = start_sign_in(&api, &idp, "?returnTo=https%3A%2F%2Fevil.example").await;
    assert_eq!(location(&api.get_with_cookie(&callback(&parameters, &idp), &cookie).await), "/");
}

#[tokio::test]
async fn makes_cookies_secure_over_https() {
    let idp = Idp::honest().await;
    let options =
        Options { issuer: idp.issuer.clone(), public_url: Some("https://sage.example"), ..Options::default() };
    let response = Api::start(options).await.get("/api/auth/login").await;
    assert!(set_cookies(&response)[0].contains("; Secure;"));
}

#[tokio::test]
async fn says_the_sign_in_was_cancelled_without_a_pending_one_or_a_code() {
    let idp = Idp::honest().await;
    let api = Api::start(Options { issuer: idp.issuer.clone(), ..Options::default() }).await;
    let (cookie, parameters) = start_sign_in(&api, &idp, "").await;
    let with_code = callback(&parameters, &idp);
    for (path, cookie) in [
        (with_code.as_str(), ""),
        (with_code.as_str(), "semver_sage_sign_in=not-json"),
        ("/api/auth/callback?error=access_denied", cookie.as_str()),
    ] {
        let response = api.get_with_cookie(path, cookie).await;
        assert_eq!(location(&response), "/?signIn=cancelled");
        assert_eq!(set_cookies(&response).len(), 1);
    }
    assert!(idp.exchanges.lock().unwrap().is_empty());
}

#[tokio::test]
async fn opens_no_session_for_an_id_token_that_is_not_ours() {
    let past = get_current_timestamp() - 60;
    for (case, overrides) in [
        ("another app's", json!({ "aud": "erudi" })),
        ("another issuer's", json!({ "iss": "https://evil.example" })),
        ("a replayed one", json!({ "nonce": "other" })),
        ("an expired one", json!({ "exp": past })),
        ("without a username", json!({ "preferred_username": null })),
    ] {
        let idp = Idp::start(overrides, &SERVICE_KEY, &SERVICE_KEY).await;
        let api = Api::start(Options { issuer: idp.issuer.clone(), ..Options::default() }).await;
        let response = sign_in(&api, &idp).await;
        assert_eq!(location(&response), "/?signIn=failed", "{case}");
        assert_eq!(set_cookies(&response).len(), 1, "{case}");
    }
    // Signed with a key the service does not publish.
    let idp = Idp::start(json!({}), &OTHER_KEY, &SERVICE_KEY).await;
    let api = Api::start(Options { issuer: idp.issuer.clone(), ..Options::default() }).await;
    assert_eq!(location(&sign_in(&api, &idp).await), "/?signIn=failed");
}

#[tokio::test]
async fn opens_no_session_for_a_callback_this_browser_did_not_start() {
    let idp = Idp::honest().await;
    let api = Api::start(Options { issuer: idp.issuer.clone(), ..Options::default() }).await;
    let (cookie, parameters) = start_sign_in(&api, &idp, "").await;
    let good = callback(&parameters, &idp);
    let state = parameters["state"].as_str().unwrap();
    let issuer: String = form_urlencoded::byte_serialize(idp.issuer.as_bytes()).collect();
    for bad in [good.replace(state, "other"), good.replace(&issuer, "https%3A%2F%2Fevil.example")] {
        assert_ne!(bad, good);
        assert_eq!(location(&api.get_with_cookie(&bad, &cookie).await), "/?signIn=failed");
    }
    // The code never left for the token endpoint.
    assert!(idp.exchanges.lock().unwrap().is_empty());
}

#[tokio::test]
async fn works_without_the_identity_service_and_tries_again_later() {
    // The address is taken but nothing answers there yet.
    let (listener, address) = listen().await;
    drop(listener);
    let api = Api::start(Options { issuer: format!("http://{address}/oidc"), ..Options::default() }).await;

    let response = api.get("/api/auth/login").await;
    assert_eq!(location(&response), "/?signIn=failed");
    assert!(set_cookies(&response).is_empty());
    let session: Value = api.get("/api/auth/session").await.json().await.unwrap();
    assert_eq!(session, json!({ "username": null, "accountUrl": format!("http://{address}/account") }));
    let logout = api.post("/api/auth/logout").header(header::ORIGIN, &api.url).send().await.unwrap();
    assert_eq!(logout.json::<Value>().await.unwrap(), json!({ "redirectTo": "/" }));

    let issuer = format!("http://{address}/oidc");
    let metadata = json!({
        "issuer": issuer, "authorization_endpoint": format!("{issuer}/auth"), "jwks_uri": format!("{issuer}/jwks"),
        "response_types_supported": ["code"], "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
    });
    let service = Router::new()
        .route("/oidc/.well-known/openid-configuration", get(|| async { Json(metadata) }))
        .route("/oidc/jwks", get(|| async { Json(json!({ "keys": [] })) }));
    let listener = TcpListener::bind(address).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, service).await });
    assert!(location(&api.get("/api/auth/login").await).starts_with(&format!("{issuer}/auth?")));
}

// ---- signing out ----

#[tokio::test]
async fn signs_out_here_then_everywhere() {
    let idp = Idp::honest().await;
    let api = Api::start(Options { issuer: idp.issuer.clone(), pool: database().await, ..Options::default() }).await;
    let session = sent_back(set_cookies(&sign_in(&api, &idp).await)[1]);

    // Another site cannot sign people out.
    for (name, value) in
        [("origin", "https://evil.example"), ("origin", "null"), ("referer", "not a url"), ("x-none", "")]
    {
        let request = api.post("/api/auth/logout").header(name, value).header(header::COOKIE, &session);
        let response = request.send().await.unwrap();
        assert!(set_cookies(&response).is_empty());
        assert_eq!(error(response).await, (403, "Not from this site".into()));
    }
    assert_eq!(api.username(&session).await, "ada");

    let referer = format!("{}/?q=1", api.url);
    let request = api.post("/api/auth/logout").header(header::REFERER, referer).header(header::COOKIE, &session);
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(set_cookies(&response)[0].starts_with("semver_sage_session=; Path=/api; Expires=Thu, 01 Jan 1970"));
    let body: Value = response.json().await.unwrap();
    let url = Url::parse(body["redirectTo"].as_str().unwrap()).unwrap();
    assert!(url.as_str().starts_with(&format!("{}/session/end?", idp.issuer)));
    let parameters: Vec<_> = url.query_pairs().collect();
    assert!(parameters.contains(&("client_id".into(), "semver-sage".into())));
    assert!(parameters.contains(&("post_logout_redirect_uri".into(), format!("{}/", api.url).into())));
    assert_eq!(api.username(&session).await, Value::Null);
}

#[tokio::test]
async fn ends_sessions_when_the_identity_service_says_so() {
    let (idp, pool) = (Idp::honest().await, database().await);
    let api = Api::start(Options { issuer: idp.issuer.clone(), pool: pool.clone(), ..Options::default() }).await;
    let sessions = Sessions::new(pool, 30);
    let user = SessionUser { sub: unique("u"), username: "ada".into() };
    let sid = unique("sid");
    let mut cookies = vec![];
    for sid in [Some(sid.as_str()), None, None] {
        let opened = sessions.open(&user, sid, OffsetDateTime::now_utc()).await.unwrap();
        cookies.push(format!("semver_sage_session={}", opened.token));
    }

    let events = json!({ BACKCHANNEL_LOGOUT_EVENT: {} });
    let logout = async |token: &str| {
        api.post("/api/auth/backchannel-logout").form(&[("logout_token", token)]).send().await.unwrap()
    };
    let deletion = async |token: &str| {
        let request = api.post("/api/auth/account-deleted").header(header::CONTENT_TYPE, "application/secevent+jwt");
        request.body(token.to_owned()).send().await.unwrap()
    };
    let valid = json!({ "sub": user.sub, "events": events });

    let old = get_current_timestamp() - 601;
    let future = get_current_timestamp() + 120;
    for (case, signer, overrides) in [
        ("for another app", &*SERVICE_KEY, json!({ "aud": "erudi" })),
        ("from another issuer", &SERVICE_KEY, json!({ "iss": "https://evil.example" })),
        ("without an issuer", &SERVICE_KEY, json!({ "iss": null })),
        ("signed by someone else", &OTHER_KEY, json!({})),
        ("without the logout event", &SERVICE_KEY, json!({ "events": {} })),
        ("with a nonce, as an ID token has", &SERVICE_KEY, json!({ "nonce": "n" })),
        ("naming no one", &SERVICE_KEY, json!({ "sub": null })),
        ("too old", &SERVICE_KEY, json!({ "iat": old })),
        ("from the future", &SERVICE_KEY, json!({ "iat": future })),
        ("expired", &SERVICE_KEY, json!({ "exp": old })),
    ] {
        let token = idp.server_token(signer, "logout+jwt", &merged_keeping_nulls(&valid, &overrides));
        assert_eq!(error(logout(&token).await).await, (400, "Invalid logout token".into()), "{case}");
    }
    // Same key id, another key: the signature decides.
    let forged = Signer { kid: "k1", key: OTHER_KEY.key.clone() };
    assert_eq!(logout(&idp.server_token(&forged, "logout+jwt", &valid)).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(api.username(&cookies[0]).await, "ada");

    // One identity session, then the whole account.
    let one = merged_keeping_nulls(&valid, &json!({ "sid": sid }));
    assert_eq!(logout(&idp.server_token(&SERVICE_KEY, "logout+jwt", &one)).await.status(), StatusCode::OK);
    assert_eq!(api.username(&cookies[0]).await, Value::Null);
    assert_eq!(api.username(&cookies[1]).await, "ada");
    assert_eq!(logout(&idp.server_token(&SERVICE_KEY, "logout+jwt", &valid)).await.status(), StatusCode::OK);
    assert_eq!(api.username(&cookies[1]).await, Value::Null);

    // The account is deleted.
    let opened = sessions.open(&user, None, OffsetDateTime::now_utc()).await.unwrap();
    let cookie = format!("semver_sage_session={}", opened.token);
    let deleted = json!({ "sub": user.sub, "events": { ACCOUNT_DELETED_EVENT: {} } });
    for (case, typ, claims) in [
        ("a logout token", "secevent+jwt", valid.clone()),
        ("an untyped notice", "JWT", deleted.clone()),
        ("for another app", "secevent+jwt", merged_keeping_nulls(&deleted, &json!({ "aud": "erudi" }))),
        ("without an expiry", "secevent+jwt", merged_keeping_nulls(&deleted, &json!({ "exp": null }))),
    ] {
        let response = deletion(&idp.server_token(&SERVICE_KEY, typ, &claims)).await;
        assert_eq!(error(response).await, (400, "Invalid deletion notice".into()), "{case}");
    }
    assert_eq!(api.username(&cookie).await, "ada");
    let notice = idp.server_token(&SERVICE_KEY, "secevent+jwt", &deleted);
    assert_eq!(deletion(&notice).await.status(), StatusCode::NO_CONTENT);
    assert_eq!(api.username(&cookie).await, Value::Null);
}

/// Overrides on overrides: a `null` must survive until the token's own claims are merged.
fn merged_keeping_nulls(base: &Value, overrides: &Value) -> Value {
    let mut all = base.clone();
    for (name, value) in overrides.as_object().unwrap() {
        all[name] = value.clone();
    }
    all
}

#[tokio::test]
async fn requires_a_token_from_the_identity_service() {
    let api = Api::start(Options::default()).await;
    for request in [
        api.post("/api/auth/backchannel-logout"),
        api.post("/api/auth/backchannel-logout").json(&json!({ "logout_token": 7 })),
        api.post("/api/auth/backchannel-logout").form(&[("logout_token", "")]),
    ] {
        assert_eq!(error(request.send().await.unwrap()).await, (400, "logout_token is required".into()));
    }
    for request in [api.post("/api/auth/account-deleted"), api.post("/api/auth/account-deleted").json(&json!({"a": 1}))]
    {
        assert_eq!(error(request.send().await.unwrap()).await, (400, "A signed notice is required".into()));
    }
}

#[tokio::test]
async fn keeps_only_the_hash_of_a_session_and_sweeps_expired_ones() {
    let pool = database().await;
    let sessions = Sessions::new(pool.clone(), 30);
    let user = SessionUser { sub: unique("u"), username: "ada".into() };
    let now = datetime!(2020-11-08 12:00 UTC);

    let opened = sessions.open(&user, Some("sid"), now).await.unwrap();
    assert_eq!(opened.token.len(), 43);
    assert_eq!(opened.expires_at, datetime!(2020-12-08 12:00 UTC));
    let stored: Vec<String> = sqlx::query_scalar("SELECT token_hash FROM sessions WHERE sub = $1")
        .bind(&user.sub)
        .fetch_all(&pool)
        .await
        .unwrap();
    let hash: String = Sha256::digest(&opened.token).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(stored, [hash]);

    let count = async || {
        let query = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions WHERE sub = $1").bind(&user.sub);
        query.fetch_one(&pool).await.unwrap()
    };
    assert_eq!(sessions.find(&opened.token, opened.expires_at).await.unwrap(), None);
    let later = SessionUser { sub: unique("other"), username: "bob".into() };
    let second = sessions.open(&later, None, OffsetDateTime::now_utc()).await.unwrap();
    assert_eq!(count().await, 0);
    assert_ne!(second.token, opened.token);
    assert_eq!(sessions.find(&second.token, OffsetDateTime::now_utc()).await.unwrap(), Some(later.clone()));
    assert_eq!(sessions.end(&EndedSession::Account(later.sub)).await.unwrap(), 1);
}

// ---- questions and the rest ----

#[tokio::test]
async fn streams_unbuffered_events_and_cancels_the_llm_when_the_client_leaves() {
    let api = Api::start(Options::default()).await;
    let body = json!({ "question": "Où est v-model ?" }).to_string();
    let mut connection = TcpStream::connect(api.address).await.unwrap();
    let request = format!(
        "POST /api/ask HTTP/1.1\r\nHost: sage\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    connection.write_all(request.as_bytes()).await.unwrap();

    let mut received = String::new();
    let mut buffer = [0u8; 4096];
    while !received.contains(r#"{"type":"token","text":"é"}"#) {
        let read = connection.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0, "closed early: {received}");
        received.push_str(&String::from_utf8_lossy(&buffer[..read]));
    }
    let head = received.to_ascii_lowercase();
    for header in
        ["200 ok", "content-type: text/event-stream", "cache-control: no-cache, no-transform", "x-accel-buffering: no"]
    {
        assert!(head.contains(header), "{header} missing in {received}");
    }

    drop(connection);
    tokio::time::timeout(Duration::from_secs(5), api.cancelled.notified()).await.expect("the LLM call goes on");
}

#[tokio::test]
async fn refuses_invalid_questions_before_streaming() {
    let api = Api::start(Options::default()).await;
    let ask = |body: String| api.post("/api/ask").header(header::CONTENT_TYPE, "application/json").body(body).send();

    let (status, message) = error(ask(json!({ "question": "" }).to_string()).await.unwrap()).await;
    assert_eq!(status, 400);
    assert!(message.starts_with("question must be"));
    assert_eq!(error(ask("{".into()).await.unwrap()).await.0, 400);
    let huge = json!({ "question": "x".repeat(200_000) }).to_string();
    assert_eq!(error(ask(huge).await.unwrap()).await, (413, "request entity too large".into()));
}

#[tokio::test]
async fn limits_questions_per_client() {
    let api = Api::start(Options { rate_limit: 2, trust_proxy: true, ..Options::default() }).await;
    let ask = async |client: &str| {
        api.post("/api/ask").header("x-forwarded-for", client).json(&json!({})).send().await.unwrap()
    };
    for _ in 0..2 {
        assert_eq!(ask("10.0.0.1").await.status(), StatusCode::BAD_REQUEST);
    }
    let refused = ask("6.6.6.6, 10.0.0.1").await;
    assert!(refused.headers().contains_key(header::RETRY_AFTER));
    assert_eq!(error(refused).await.0, 429);
    assert_eq!(ask("10.0.0.2").await.status(), StatusCode::BAD_REQUEST);
    // Other routes are not limited, and signing in has its own count.
    let login = api.http.get(format!("{}/api/auth/login", api.url)).header("x-forwarded-for", "10.0.0.1");
    assert_eq!(login.send().await.unwrap().status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn lists_versions_and_reports_health() {
    let api = Api::start(Options { pool: database().await, ..Options::default() }).await;
    let versions: Value = api.get("/api/versions").await.json().await.unwrap();
    assert_eq!(
        versions,
        json!([{
            "framework": "vue", "version": "3", "docsBaseUrl": "https://vuejs.org", "chunkCount": 1,
            "ingestedAt": "2026-12-30T00:00:00.000Z"
        }])
    );
    let health: Value = api.get("/api/health").await.json().await.unwrap();
    assert_eq!(health, json!({ "status": "ok", "llm": "endless/llm" }));
}

#[tokio::test]
async fn serves_the_web_app_for_every_path_outside_the_api() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<sage>").unwrap();
    std::fs::write(dir.path().join("main.js"), "1").unwrap();
    let api = Api::start(Options { static_dir: Some(dir.path().to_owned()), ..Options::default() }).await;

    for path in ["/", "/some/page", "/..%2f..%2fetc/passwd"] {
        let response = api.get(path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "public, max-age=0");
        assert_eq!(response.text().await.unwrap(), "<sage>");
    }
    let script = api.get("/main.js").await;
    assert_eq!(script.headers()[header::CONTENT_TYPE], "text/javascript");
    assert_eq!(error(api.get("/api/nope").await).await, (404, "Cannot GET /api/nope".into()));
    assert_eq!(error(api.get("/api/ask").await).await.0, 404);
}
