//! Client for the (undocumented) Klereo Connect API, as the web app reaches it:
//! `https://connect.klereo.fr/php/<Endpoint>.php`, form-encoded `POST`s answered in JSON,
//! `Authorization: Bearer <session token>`.
//!
//! Every answer is an envelope, `{"status": "ok", "response": …}` or
//! `{"status": "error", "detail": "…"}`, usually with HTTP 200 either way.
//!
//! The session token is a JWT valid for a week. It is kept in the store (see `session.rs`)
//! and reused by every process until it is close to expiring or the server rejects it;
//! only then does the client sign in again with the stored credentials.
//!
//! Requests are serialised and spaced by at least half a second.

use std::fmt;
use std::time::{Duration, Instant};

use reqwest::{StatusCode, Url, header};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::config::{CLIENT_APP, Config};
use crate::session::{Credentials, Store};
use crate::util::{form, jwt_expiry, now_unix, snippet};

/// Minimum spacing between two API requests.
const MIN_INTERVAL: Duration = Duration::from_millis(500);
/// Sign in again when the token has less than this left.
const EARLY_RENEW_SECS: i64 = 3600;
/// Lifetime assumed for a token whose expiry cannot be read.
const UNKNOWN_LIFETIME_SECS: i64 = 3600;
/// What the server answers, in the envelope, to a session it no longer accepts.
const SESSION_REJECTED: &str = "plus valide";

#[derive(Debug)]
pub enum ApiError {
    /// The sign-in was refused, or the session was rejected even after signing in again.
    Auth(String),
    /// The server answered `status: error`: it refused the request. Nothing was changed.
    Refused(String),
    /// Anything else (network, unavailable service, unexpected payload).
    Other(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Auth(m) => write!(f, "authentication error: {m}"),
            ApiError::Refused(m) | ApiError::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ApiError {}

pub type Result<T> = std::result::Result<T, ApiError>;

fn other(m: impl Into<String>) -> ApiError {
    ApiError::Other(m.into())
}

/// How the session token in use was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Left in the store by an earlier run.
    Stored,
    /// A sign-in with the account name and password hash, and why it was needed.
    SignedIn(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionInfo {
    pub origin: Origin,
    /// Seconds the token still has, as its `exp` claim says.
    pub expires_in: i64,
}

struct Session {
    token: String,
    /// Unix time after which the token is not used any more.
    stale_at: i64,
}

#[derive(Default)]
struct State {
    session: Option<Session>,
    info: Option<SessionInfo>,
    last_request: Option<Instant>,
}

pub struct Client {
    cfg: Config,
    http: reqwest::Client,
    store: Store,
    min_interval: Duration,
    /// Held for the whole of a request: serialises the calls and the sign-ins.
    state: Mutex<State>,
}

/// What one answer means for the request that got it.
enum Reply {
    Ok(Value),
    /// The server does not accept this session token (any more).
    SessionRejected,
    Err(ApiError),
}

impl Client {
    pub fn new(cfg: Config) -> Result<Self> {
        let store = Store::from_config(&cfg).map_err(ApiError::Other)?;
        Self::with_store(cfg, store)
    }

    pub fn with_store(cfg: Config, store: Store) -> Result<Self> {
        let http = reqwest::Client::builder()
            // The API has no business redirecting credentials or a bearer token anywhere.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| other(format!("cannot build the HTTP client: {e}")))?;
        Ok(Self {
            cfg,
            http,
            store,
            min_interval: MIN_INTERVAL,
            state: Mutex::new(State::default()),
        })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// How the session token in use was obtained (`None` before the first request).
    pub async fn session_info(&self) -> Option<SessionInfo> {
        self.state.lock().await.info
    }

    /// `--login`: sign in with these credentials and, once they are accepted, store them
    /// with the session token.
    pub async fn sign_in(&self, creds: &Credentials) -> Result<SessionInfo> {
        let mut state = self.state.lock().await;
        self.pace(&mut state).await;
        let token = self.login(creds).await?;
        self.store
            .save_credentials(creds)
            .map_err(ApiError::Other)?;
        self.store.save_token(&token).map_err(ApiError::Other)?;
        Ok(adopt(&mut state, token, Origin::SignedIn("--login")))
    }

    /// `POST {base}/php/{endpoint}.php` with a form body; returns the `response` of the
    /// envelope (`null` when there is none).
    ///
    /// Sent once: it is only repeated, after signing in again, when the server said it
    /// does not accept the session, which means the request was not processed.
    pub async fn post(&self, endpoint: &str, fields: &[(&str, &str)]) -> Result<Value> {
        self.post_within(endpoint, fields, self.cfg.timeout_secs)
            .await
    }

    /// Same, for an endpoint that holds the request open (`WaitCommand`).
    pub async fn post_within(
        &self,
        endpoint: &str,
        fields: &[(&str, &str)],
        timeout_secs: u64,
    ) -> Result<Value> {
        let url = endpoint_url(&self.cfg.base_url, endpoint)?;
        let body = form(fields);
        let mut state = self.state.lock().await;
        let mut signed_in_again = false;
        loop {
            let token = self.session_token(&mut state).await?;
            self.pace(&mut state).await;
            let resp = self
                .http
                .post(url.clone())
                .timeout(Duration::from_secs(timeout_secs))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::ACCEPT, "application/json")
                .header(header::USER_AGENT, &self.cfg.user_agent)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(body.clone())
                .send()
                .await
                .map_err(|e| other(format!("Klereo Connect request: {}", e.without_url())))?;
            let status = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| other(format!("Klereo Connect response: {}", e.without_url())))?;
            match interpret(endpoint, status, &text) {
                Reply::Ok(value) => return Ok(value),
                Reply::Err(e) => return Err(e),
                Reply::SessionRejected if signed_in_again => {
                    return Err(ApiError::Auth(
                        "Klereo Connect rejects the session, even after signing in again".into(),
                    ));
                }
                Reply::SessionRejected => {
                    state.session = None;
                    if let Err(e) = self.store.forget_token() {
                        eprintln!("mcp-klereo: could not drop the rejected session token: {e}");
                    }
                    let creds = self.store.credentials().map_err(ApiError::Auth)?;
                    self.pace(&mut state).await;
                    let token = self.login_stored(&creds).await?;
                    self.keep_token(&token);
                    adopt(
                        &mut state,
                        token,
                        Origin::SignedIn("the server rejected the stored session"),
                    );
                    signed_in_again = true;
                }
            }
        }
    }

    /// A session token to use: the one in memory, else the one in the store, else a new
    /// one from a sign-in.
    async fn session_token(&self, state: &mut State) -> Result<String> {
        let now = now_unix();
        if let Some(session) = &state.session
            && now < session.stale_at
        {
            return Ok(session.token.clone());
        }
        let had_one = state.session.take().is_some();

        let stored = self.store.token().map_err(ApiError::Other)?;
        let expired = stored.is_some();
        if let Some(token) = stored
            && now < stale_at(&token, now)
        {
            let info = adopt(state, token.clone(), Origin::Stored);
            debug_assert!(info.expires_in > 0);
            return Ok(token);
        }

        let why = if had_one || expired {
            "the session token was about to expire"
        } else {
            "no session token stored"
        };
        let creds = self.store.credentials().map_err(ApiError::Auth)?;
        self.pace(state).await;
        let token = self.login_stored(&creds).await?;
        self.keep_token(&token);
        adopt(state, token.clone(), Origin::SignedIn(why));
        Ok(token)
    }

    /// Sign in with the stored credentials: a refusal means they no longer work.
    async fn login_stored(&self, creds: &Credentials) -> Result<String> {
        self.login(creds).await.map_err(|e| match e {
            ApiError::Auth(m) => ApiError::Auth(format!(
                "{m} (stored account): if the password changed, run `mcp-klereo --login`"
            )),
            e => e,
        })
    }

    /// One sign-in: `GetJWT.php` with the account name and the SHA-1 of the password. The
    /// token comes back in the `Authorization` header (what the web app reads) and, for
    /// API clients, as `jwt` in the body.
    async fn login(&self, creds: &Credentials) -> Result<String> {
        let url = endpoint_url(&self.cfg.base_url, "GetJWT")?;
        let body = form(&[
            ("login", &creds.login),
            ("password", &creds.password_sha1),
            ("version", &self.cfg.client_version),
            ("app", CLIENT_APP),
        ]);
        let resp = self
            .http
            .post(url)
            .timeout(Duration::from_secs(self.cfg.timeout_secs))
            .header(header::ACCEPT, "application/json")
            .header(header::USER_AGENT, &self.cfg.user_agent)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| other(format!("Klereo Connect sign-in: {}", e.without_url())))?;
        let status = resp.status();
        let from_header = resp
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        let text = resp
            .text()
            .await
            .map_err(|e| other(format!("Klereo Connect sign-in: {}", e.without_url())))?;

        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(ApiError::Auth(format!(
                "Klereo Connect refused the sign-in (HTTP {})",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            return Err(other(format!(
                "Klereo Connect sign-in: HTTP {}",
                status.as_u16()
            )));
        }
        let envelope: Value = serde_json::from_str(&text)
            .map_err(|_| other("Klereo Connect sign-in: the answer is not JSON"))?;
        match envelope.get("status").and_then(Value::as_str) {
            Some("ok") => {}
            Some("error") => {
                let detail = detail(&envelope);
                return Err(if is_outage(&detail) {
                    other(format!("Klereo Connect sign-in: {detail}"))
                } else {
                    ApiError::Auth(format!("Klereo Connect refused the sign-in: {detail}"))
                });
            }
            _ => return Err(other("Klereo Connect sign-in: unexpected answer")),
        }
        from_header
            .or_else(|| {
                envelope
                    .get("jwt")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .filter(|t| !t.is_empty())
            })
            .ok_or_else(|| other("Klereo Connect accepted the sign-in but sent no session token"))
    }

    /// Store a new session token. A failure is not fatal (the token is in memory), but the
    /// next process will sign in again.
    fn keep_token(&self, token: &str) {
        if let Err(e) = self.store.save_token(token) {
            eprintln!("mcp-klereo: could not store the session token: {e}");
        }
    }

    async fn pace(&self, state: &mut State) {
        if let Some(last) = state.last_request {
            let elapsed = last.elapsed();
            if elapsed < self.min_interval {
                tokio::time::sleep(self.min_interval - elapsed).await;
            }
        }
        state.last_request = Some(Instant::now());
    }

    #[cfg(test)]
    pub fn without_pacing(mut self) -> Self {
        self.min_interval = Duration::ZERO;
        self
    }

    /// Test aid: behave as if signed in, with this session token.
    #[cfg(test)]
    pub async fn assume_signed_in(&self, token: &str) {
        self.state.lock().await.session = Some(Session {
            token: token.to_owned(),
            stale_at: now_unix() + 3600,
        });
    }
}

/// Unix time after which `token` should be replaced.
fn stale_at(token: &str, now: i64) -> i64 {
    match jwt_expiry(token) {
        Some(exp) => exp - EARLY_RENEW_SECS,
        None => now + UNKNOWN_LIFETIME_SECS,
    }
}

fn adopt(state: &mut State, token: String, origin: Origin) -> SessionInfo {
    let now = now_unix();
    let info = SessionInfo {
        origin,
        expires_in: jwt_expiry(&token).map_or(UNKNOWN_LIFETIME_SECS, |exp| exp - now),
    };
    state.session = Some(Session {
        stale_at: stale_at(&token, now),
        token,
    });
    state.info = Some(info);
    info
}

/// `{base}/php/{endpoint}.php`. The endpoint is a bare name, so it cannot change the host
/// or the directory.
fn endpoint_url(base: &str, endpoint: &str) -> Result<Url> {
    if endpoint.is_empty() || !endpoint.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(other(format!(
            "'{endpoint}': expected an endpoint name such as GetIndex"
        )));
    }
    Url::parse(&format!("{base}/php/{endpoint}.php"))
        .map_err(|_| other("KLEREO_BASE_URL is not a valid URL"))
}

/// The server's own explanation, flattened and bounded.
fn detail(envelope: &Value) -> String {
    match envelope.get("detail").and_then(Value::as_str) {
        Some(text) if !text.trim().is_empty() => snippet(text, 160),
        _ => "no detail".to_owned(),
    }
}

/// Whether an error detail is about the service rather than about the request.
fn is_outage(detail: &str) -> bool {
    let detail = detail.to_lowercase();
    detail.contains("indisponible") || detail.contains("maintenance")
}

fn interpret(endpoint: &str, status: StatusCode, text: &str) -> Reply {
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Reply::SessionRejected;
    }
    if !status.is_success() {
        return Reply::Err(match status {
            StatusCode::TOO_MANY_REQUESTS => other(
                "Klereo Connect is rate-limiting this account (HTTP 429): stop calling it for \
                 a while",
            ),
            s => other(format!(
                "{endpoint}: Klereo Connect answered HTTP {}",
                s.as_u16()
            )),
        });
    }
    let Ok(envelope) = serde_json::from_str::<Value>(text) else {
        return Reply::Err(other(format!(
            "{endpoint}: the answer is not JSON ({})",
            snippet(text, 80)
        )));
    };
    match envelope.get("status").and_then(Value::as_str) {
        Some("ok") => Reply::Ok(envelope.get("response").cloned().unwrap_or(Value::Null)),
        Some("error") => {
            let detail = detail(&envelope);
            if detail.to_lowercase().contains(SESSION_REJECTED) {
                Reply::SessionRejected
            } else if is_outage(&detail) {
                Reply::Err(other(format!("Klereo Connect: {detail}")))
            } else {
                Reply::Err(ApiError::Refused(format!(
                    "{endpoint}: Klereo Connect refused the request: {detail}"
                )))
            }
        }
        _ => Reply::Err(other(format!("{endpoint}: unexpected answer"))),
    }
}

#[cfg(test)]
pub mod testing {
    //! Shared by the tests of the client and of the tools.

    use super::*;
    use crate::util::b64url;

    /// A syntactically valid JWT expiring `lifetime` seconds from now.
    pub fn jwt(name: &str, lifetime: i64) -> String {
        let claims = format!(r#"{{"sub":"{name}","exp":{}}}"#, now_unix() + lifetime);
        format!("eyJhbGciOiJIUzI1NiJ9.{}.sig", b64url(claims.as_bytes()))
    }

    /// A client on `base`, already signed in with the token `test-token`.
    pub async fn signed_in(base: &str, allow_write: bool) -> Client {
        let mut cfg = Config::from_env();
        cfg.base_url = base.to_owned();
        cfg.allow_write = allow_write;
        let client = Client::with_store(cfg, Store::memory(None))
            .unwrap()
            .without_pacing();
        client.assume_signed_in("test-token").await;
        client
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use super::testing::jwt;
    use super::*;
    use crate::mock::{self, Request, Response};
    use crate::util::sha1_hex;

    const LOGIN: &str = "jane doe";
    const PASSWORD: &str = "p&ss w=rd/é";

    /// A stand-in for Klereo Connect.
    #[derive(Default)]
    struct Server {
        /// Tokens the API accepts.
        valid: Vec<String>,
        sign_ins: usize,
        calls: Vec<String>,
        /// Hand the token out in the body only, as API clients describe it.
        token_in_body: bool,
        /// Answer `GetJWT` with this instead of a token.
        sign_in_answer: Option<Response>,
        /// Reject sessions with an HTTP 401 instead of the envelope.
        reject_with_401: bool,
    }

    fn handle(server: &mut Server, req: Request) -> Response {
        assert_eq!(req.method, "POST");
        assert_eq!(
            req.header("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        if req.path == "/php/GetJWT.php" {
            server.sign_ins += 1;
            assert_eq!(req.header("authorization"), None);
            assert_eq!(req.form("login").as_deref(), Some(LOGIN));
            assert_eq!(req.form("version").as_deref(), Some("100-MCP"));
            assert_eq!(req.form("app").as_deref(), Some("api"));
            assert!(!req.body.contains("p%26ss"), "the clear password was sent");
            if let Some(answer) = server.sign_in_answer.take() {
                return answer;
            }
            if req.form("password") != Some(sha1_hex(PASSWORD.as_bytes())) {
                return Response::json(
                    200,
                    r#"{"status":"error","detail":"Identifiants incorrects"}"#,
                );
            }
            let token = jwt(&format!("session-{}", server.sign_ins), 7 * 86_400);
            server.valid.push(token.clone());
            return if server.token_in_body {
                Response::json(200, &format!(r#"{{"status":"ok","jwt":"{token}"}}"#))
            } else {
                Response::json(200, r#"{"status":"ok","id":1}"#)
                    .header("Authorization", &format!("Bearer {token}"))
            };
        }
        server.calls.push(req.path.clone());
        let bearer = req
            .header("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or_default();
        if !server.valid.iter().any(|t| t == bearer) {
            return if server.reject_with_401 {
                Response::json(401, "").status(401)
            } else {
                Response::json(
                    200,
                    r#"{"status":"error","detail":"La connexion n'est plus valide"}"#,
                )
            };
        }
        match req.path.as_str() {
            "/php/GetIndex.php" => Response::json(200, r#"{"status":"ok","response":[{"n":1}]}"#),
            "/php/Empty.php" => Response::json(200, r#"{"status":"ok"}"#),
            "/php/Refused.php" => {
                Response::json(200, r#"{"status":"error","detail":"Droits  insuffisants"}"#)
            }
            "/php/Down.php" => Response::json(
                200,
                r#"{"status":"error","detail":"Service indisponible!Maintenance du site en cours..."}"#,
            ),
            "/php/Broken.php" => Response::json(500, "oops").status(500),
            "/php/Html.php" => Response::json(200, "<html>hello</html>"),
            other => panic!("unexpected request {other}"),
        }
    }

    async fn fixture(
        stored: Option<Credentials>,
        tweak: impl FnOnce(&mut Server),
    ) -> (Arc<StdMutex<Server>>, Store, Client) {
        let mut server = Server::default();
        tweak(&mut server);
        let server = Arc::new(StdMutex::new(server));
        let shared = server.clone();
        let base = mock::serve(move |req| handle(&mut shared.lock().unwrap(), req)).await;
        let mut cfg = Config::from_env();
        cfg.base_url = base;
        cfg.client_version = "100-MCP".into();
        let store = Store::memory(stored);
        let client = Client::with_store(cfg, store.clone())
            .unwrap()
            .without_pacing();
        (server, store, client)
    }

    fn creds() -> Credentials {
        Credentials::new(LOGIN, PASSWORD)
    }

    #[tokio::test]
    async fn login_stores_the_account_and_the_token() {
        let (server, store, client) = fixture(None, |_| {}).await;
        let info = client.sign_in(&creds()).await.unwrap();
        assert_eq!(info.origin, Origin::SignedIn("--login"));
        assert!(info.expires_in > 6 * 86_400);
        assert_eq!(store.credentials().unwrap(), creds());
        assert_eq!(
            store.token().unwrap(),
            server.lock().unwrap().valid.last().cloned()
        );
        // The session is used as is.
        let index = client.post("GetIndex", &[]).await.unwrap();
        assert_eq!(index, serde_json::json!([{"n": 1}]));
        assert_eq!(server.lock().unwrap().sign_ins, 1);
    }

    #[tokio::test]
    async fn the_token_is_also_read_from_the_body() {
        let (_, store, client) = fixture(None, |s| s.token_in_body = true).await;
        client.sign_in(&creds()).await.unwrap();
        assert!(store.token().unwrap().unwrap().starts_with("eyJ"));
        client.post("GetIndex", &[]).await.unwrap();
    }

    #[tokio::test]
    async fn a_wrong_password_is_an_authentication_error_and_stores_nothing() {
        let (_, store, client) = fixture(None, |_| {}).await;
        let err = client
            .sign_in(&Credentials::new(LOGIN, "wrong"))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Auth(_)), "{err}");
        assert!(err.to_string().contains("Identifiants incorrects"));
        assert!(store.credentials().is_err() && store.token().unwrap().is_none());
    }

    #[tokio::test]
    async fn an_outage_at_sign_in_is_not_blamed_on_the_password() {
        let down = Response::json(
            200,
            r#"{"status":"error","detail":"Service indisponible!Maintenance du site en cours..."}"#,
        );
        let (_, _, client) = fixture(None, |s| s.sign_in_answer = Some(down)).await;
        let err = client.sign_in(&creds()).await.unwrap_err();
        assert!(matches!(err, ApiError::Other(_)), "{err}");

        let (_, _, client) = fixture(None, |s| {
            s.sign_in_answer = Some(Response::json(503, "").status(503));
        })
        .await;
        let err = client.sign_in(&creds()).await.unwrap_err();
        assert!(matches!(err, ApiError::Other(_)), "{err}");
    }

    #[tokio::test]
    async fn a_stored_token_is_reused_without_signing_in() {
        let token = jwt("earlier-run", 5 * 86_400);
        let (server, store, client) = fixture(Some(creds()), |s| s.valid.push(jwt("x", 1))).await;
        server.lock().unwrap().valid.push(token.clone());
        store.save_token(&token).unwrap();
        client.post("GetIndex", &[]).await.unwrap();
        client.post("GetIndex", &[]).await.unwrap();
        assert_eq!(server.lock().unwrap().sign_ins, 0);
        assert_eq!(client.session_info().await.unwrap().origin, Origin::Stored);
    }

    #[tokio::test]
    async fn a_token_about_to_expire_is_replaced_first() {
        let old = jwt("old", 600);
        let (server, store, client) = fixture(Some(creds()), |_| {}).await;
        server.lock().unwrap().valid.push(old.clone());
        store.save_token(&old).unwrap();
        client.post("GetIndex", &[]).await.unwrap();
        assert_eq!(server.lock().unwrap().sign_ins, 1);
        assert_ne!(store.token().unwrap(), Some(old));
        assert_eq!(
            client.session_info().await.unwrap().origin,
            Origin::SignedIn("the session token was about to expire")
        );
    }

    #[tokio::test]
    async fn without_a_token_the_stored_account_signs_in() {
        let (server, store, client) = fixture(Some(creds()), |_| {}).await;
        client.post("GetIndex", &[]).await.unwrap();
        assert_eq!(server.lock().unwrap().sign_ins, 1);
        assert!(store.token().unwrap().is_some());
        assert_eq!(
            client.session_info().await.unwrap().origin,
            Origin::SignedIn("no session token stored")
        );
    }

    #[tokio::test]
    async fn a_rejected_session_signs_in_again_once() {
        for reject_with_401 in [false, true] {
            let revoked = jwt("revoked", 5 * 86_400);
            let (server, store, client) =
                fixture(Some(creds()), |s| s.reject_with_401 = reject_with_401).await;
            store.save_token(&revoked).unwrap();
            let index = client.post("GetIndex", &[]).await.unwrap();
            assert_eq!(index, serde_json::json!([{"n": 1}]));
            let server = server.lock().unwrap();
            assert_eq!(server.sign_ins, 1);
            assert_eq!(server.calls.len(), 2, "sent, rejected, sent again");
            assert_ne!(store.token().unwrap(), Some(revoked));
        }
    }

    #[tokio::test]
    async fn a_session_rejected_twice_is_an_authentication_error() {
        // The stored token is refused, and so is the one the sign-in hands out.
        let (server, store, client) = fixture(Some(creds()), |_| {}).await;
        store.save_token(&jwt("revoked", 5 * 86_400)).unwrap();
        let bad = jwt("still-bad", 86_400);
        server.lock().unwrap().sign_in_answer = Some(Response::json(
            200,
            &format!(r#"{{"status":"ok","jwt":"{bad}"}}"#),
        ));
        let err = client.post("GetIndex", &[]).await.unwrap_err();
        assert!(matches!(err, ApiError::Auth(_)), "{err}");
        assert_eq!(server.lock().unwrap().sign_ins, 1);
        assert_eq!(server.lock().unwrap().calls.len(), 2);
    }

    #[tokio::test]
    async fn a_changed_password_points_to_login() {
        let (_, store, client) =
            fixture(Some(Credentials::new(LOGIN, "old password")), |_| {}).await;
        let err = client.post("GetIndex", &[]).await.unwrap_err();
        assert!(matches!(err, ApiError::Auth(_)));
        assert!(err.to_string().contains("mcp-klereo --login"), "{err}");
        assert!(store.token().unwrap().is_none());
    }

    #[tokio::test]
    async fn no_account_points_to_login() {
        let (server, _, client) = fixture(None, |_| {}).await;
        let err = client.post("GetIndex", &[]).await.unwrap_err();
        assert!(matches!(err, ApiError::Auth(_)), "{err}");
        assert_eq!(server.lock().unwrap().sign_ins, 0);
    }

    #[tokio::test]
    async fn envelopes_are_told_apart() {
        let (server, store, client) = fixture(Some(creds()), |_| {}).await;
        let token = jwt("ok", 5 * 86_400);
        server.lock().unwrap().valid.push(token.clone());
        store.save_token(&token).unwrap();

        assert_eq!(client.post("Empty", &[]).await.unwrap(), Value::Null);
        let err = client.post("Refused", &[]).await.unwrap_err();
        assert!(matches!(err, ApiError::Refused(_)));
        assert_eq!(
            err.to_string(),
            "Refused: Klereo Connect refused the request: Droits insuffisants"
        );
        let err = client.post("Down", &[]).await.unwrap_err();
        assert!(matches!(err, ApiError::Other(_)));
        assert!(err.to_string().contains("Maintenance"));
        let err = client.post("Broken", &[]).await.unwrap_err();
        assert_eq!(err.to_string(), "Broken: Klereo Connect answered HTTP 500");
        let err = client.post("Html", &[]).await.unwrap_err();
        assert!(err.to_string().contains("not JSON"));
        assert_eq!(server.lock().unwrap().sign_ins, 0);
    }

    #[test]
    fn endpoints_are_bare_names() {
        let base = "https://connect.klereo.fr";
        assert_eq!(
            endpoint_url(base, "GetIndex").unwrap().as_str(),
            "https://connect.klereo.fr/php/GetIndex.php"
        );
        for bad in [
            "",
            "../x",
            "Get Index",
            "GetIndex.php",
            "a/b",
            "x?y=1",
            "@evil.example",
        ] {
            assert!(endpoint_url(base, bad).is_err(), "{bad}");
        }
    }
}
