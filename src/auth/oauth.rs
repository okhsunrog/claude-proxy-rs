use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Instant;
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, RwLock};
use tracing::{info, warn};
use urlencoding::encode;

use super::storage::{Auth, AuthStore};
use crate::error::ProxyError;

const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const REDIRECT_URI: &str = "https://platform.claude.com/oauth/code/callback";
/// Scopes requested at initial authorization (ALL_OAUTH_SCOPES from Claude Code).
const AUTHORIZE_SCOPES: &str = "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";

/// Scopes requested at token refresh (CLAUDE_AI_OAUTH_SCOPES from Claude Code).
/// Excludes org:create_api_key — matches Claude Code's refresh behavior.
const REFRESH_SCOPES: &str =
    "user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";

#[derive(Debug, Serialize, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    token_type: String,
    #[serde(default)]
    account: Option<serde_json::Value>,
}

impl TokenResponse {
    fn expiry(&self) -> Result<u64, &'static str> {
        self.expires_in
            .checked_mul(1000)
            .and_then(|ttl| now_millis().checked_add(ttl))
            .filter(|expires| {
                i64::try_from(*expires).is_ok()
                    && self.expires_in > 0
                    && !self.access_token.is_empty()
                    && !self.refresh_token.is_empty()
            })
            .ok_or("Invalid OAuth credentials or lifetime")
    }
}

// Never log arbitrary server text, JSON fields or the submitted credentials.
// Descriptions are hints only. Only the exact OAuth error code controls deletion.
fn failure_details(body: &[u8]) -> (&'static str, &'static str) {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return ("non_json", "unspecified");
    };
    let code = match value.get("error").and_then(serde_json::Value::as_str) {
        Some("invalid_grant") => "invalid_grant",
        Some("invalid_client") => "invalid_client",
        Some("invalid_scope") => "invalid_scope",
        Some("invalid_request") => "invalid_request",
        Some("unauthorized_client") => "unauthorized_client",
        Some("unsupported_grant_type") => "unsupported_grant_type",
        Some("temporarily_unavailable") => "temporarily_unavailable",
        Some("server_error") => "server_error",
        Some("access_denied") => "access_denied",
        _ => "unknown",
    };
    let description = value
        .get("error_description")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let hint = match (
        description.contains("expired"),
        description.contains("revoked"),
        description.contains("reused")
            || description.contains("already used")
            || description.contains("rotated"),
    ) {
        (true, false, false) => "expired",
        (false, true, false) => "revoked",
        (false, false, true) => "reuse_or_rotation",
        (false, false, false) => "unspecified",
        _ => "ambiguous",
    };
    (code, hint)
}

fn invalid_grant(status: reqwest::StatusCode, code: &str) -> bool {
    matches!(status.as_u16(), 400 | 401) && code == "invalid_grant"
}

fn account_uuid_from_value(value: &serde_json::Value) -> Option<String> {
    value
        .get("uuid")
        .or_else(|| value.get("account_uuid"))
        .and_then(serde_json::Value::as_str)
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .map(str::to_owned)
}

struct Rotation {
    before: [u8; 32],
    after: [u8; 32],
}

impl Rotation {
    fn new(before: &str, after: &str) -> Self {
        Self {
            before: Sha256::digest(before).into(),
            after: Sha256::digest(after).into(),
        }
    }

    fn matches(&self, rejected: &str, current: &str) -> bool {
        self.before == <[u8; 32]>::from(Sha256::digest(rejected))
            && self.after == <[u8; 32]>::from(Sha256::digest(current))
    }
}

struct PendingFlow {
    verifier: String,
    state: String,
    started: Instant,
}

pub struct OAuthManager {
    client: Client,
    token_url: String,
    pending: RwLock<Option<PendingFlow>>,
    auth_store: Arc<AuthStore>,
    /// Prevents concurrent token refreshes (Anthropic rotates refresh tokens,
    /// so two simultaneous refreshes would invalidate each other).
    /// Remember only the last successful transition, so a delayed 401 cannot
    /// replay a request under an unrelated account after a new login.
    refresh_lock: Mutex<Option<Rotation>>,
    account_cache: Mutex<Option<(String, Option<String>, Instant)>>,
}

impl OAuthManager {
    pub fn new(client: Client, auth_store: Arc<AuthStore>) -> Self {
        Self {
            client,
            token_url: TOKEN_URL.into(),
            pending: RwLock::new(None),
            auth_store,
            refresh_lock: Mutex::new(None),
            account_cache: Mutex::new(None),
        }
    }

    fn generate_verifier() -> String {
        let mut rng = rand::rng();
        let mut bytes = [0u8; 32];
        rng.fill(&mut bytes);
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn generate_challenge(verifier: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(verifier.as_bytes());
        let hash = hasher.finalize();
        URL_SAFE_NO_PAD.encode(hash)
    }

    pub async fn start_flow(&self) -> String {
        let verifier = Self::generate_verifier();
        let challenge = Self::generate_challenge(&verifier);

        let state = Self::generate_verifier();
        *self.pending.write().await = Some(PendingFlow {
            verifier,
            state: state.clone(),
            started: Instant::now(),
        });

        format!(
            "{}?code=true&client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
            AUTHORIZE_URL,
            CLIENT_ID,
            encode(REDIRECT_URI),
            encode(AUTHORIZE_SCOPES),
            challenge,
            state
        )
    }

    pub async fn exchange_code(&self, code: &str) -> Result<(), String> {
        let (actual_code, state) = code.trim().split_once('#').ok_or("Expected code#state")?;
        let verifier = self.take_verifier(actual_code, state).await?;

        let body = json!({
            "code": actual_code,
            "state": state,
            "grant_type": "authorization_code",
            "client_id": CLIENT_ID,
            "redirect_uri": REDIRECT_URI,
            "code_verifier": verifier,
        });

        let response = self
            .client
            .post(&self.token_url)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Failed to exchange code: {}", e))?;

        if !response.status().is_success() {
            let status = response.status();
            let (code, hint) = failure_details(&response.bytes().await.unwrap_or_default());
            warn!(%status, code, hint, "OAuth code exchange rejected");
            return Err(format!("Token exchange failed ({status}): {code} ({hint})"));
        }

        let token = response
            .json::<TokenResponse>()
            .await
            .map_err(|_err| "Invalid OAuth token exchange response")?;

        let expires = token.expiry()?;
        let account_id = token.account.as_ref().and_then(account_uuid_from_value);

        self.auth_store
            .set(
                "anthropic",
                Auth::OAuth {
                    access: token.access_token,
                    refresh: token.refresh_token,
                    expires,
                    account_id,
                    enterprise_url: None,
                },
            )
            .await
            .map_err(|e| format!("Failed to save auth: {}", e))?;

        Ok(())
    }

    /// Resolve identity for the token owner, never from caller-provided metadata.
    /// Failed profile lookups are retried after a minute without blocking inference.
    pub async fn account_uuid(&self, token: &str) -> Option<String> {
        self.account_uuid_at(token, crate::constants::ANTHROPIC_PROFILE_URL)
            .await
    }

    async fn account_uuid_at(&self, token: &str, profile_url: &str) -> Option<String> {
        if let Some(Auth::OAuth {
            account_id: Some(id),
            access,
            ..
        }) = self.auth_store.get("anthropic").await
            && access == token
            && uuid::Uuid::parse_str(&id).is_ok()
        {
            return Some(id);
        }
        let mut cache = self.account_cache.lock().await;
        if let Some((cached_token, id, time)) = cache.as_ref() {
            let ttl = if id.is_some() { 1800 } else { 60 };
            if cached_token == token && time.elapsed().as_secs() < ttl {
                return id.clone();
            }
        }
        let id = match self
            .client
            .get(profile_url)
            .bearer_auth(token)
            .header("anthropic-beta", crate::constants::OAUTH_USAGE_BETA)
            .header("user-agent", crate::constants::USER_AGENT)
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => response
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|v| v.get("account").and_then(account_uuid_from_value)),
            _ => None,
        };
        *cache = Some((token.to_owned(), id.clone(), Instant::now()));
        id
    }

    async fn take_verifier(&self, code: &str, state: &str) -> Result<String, String> {
        let mut pending = self.pending.write().await;
        let flow = pending.as_ref().ok_or("No OAuth flow in progress")?;
        if flow.started.elapsed() >= std::time::Duration::from_secs(600) {
            *pending = None;
            return Err("OAuth flow expired; start again".into());
        }
        if code.is_empty()
            || state.is_empty()
            || !bool::from(flow.state.as_bytes().ct_eq(state.as_bytes()))
        {
            return Err("Invalid OAuth callback state or empty code".into());
        }
        // Consume before network I/O: concurrent callbacks cannot exchange twice.
        pending
            .take()
            .map(|flow| flow.verifier)
            .ok_or_else(|| "No OAuth flow in progress".into())
    }

    async fn do_refresh(
        &self,
        access: &str,
        refresh: &str,
        trigger: &'static str,
        rotation: &mut Option<Rotation>,
    ) -> Result<Option<String>, String> {
        let started = Instant::now();
        let body = json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh,
            "client_id": CLIENT_ID,
            "scope": REFRESH_SCOPES,
        });
        let response = self
            .client
            .post(&self.token_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                let reason = if e.is_timeout() {
                    "timeout"
                } else if e.is_connect() {
                    "connect"
                } else {
                    "transport"
                };
                warn!(trigger, reason, "OAuth refresh failed");
                format!("OAuth refresh failed: {reason}")
            })?;
        let status = response.status();
        if !status.is_success() {
            let (code, hint) = failure_details(&response.bytes().await.unwrap_or_default());
            warn!(trigger, %status, code, hint, elapsed_ms = started.elapsed().as_millis(), "OAuth refresh rejected");
            if invalid_grant(status, code) {
                let removed = self
                    .auth_store
                    .remove_if_current("anthropic", access, refresh)
                    .await
                    .map_err(|_err| "Failed to remove invalid OAuth credentials")?;
                warn!(trigger, removed, "OAuth invalid grant cleanup");
                if removed {
                    return Ok(None);
                }
                // A new login may represent a different account. Never replay
                // an in-flight request with a grant that won this race.
                return Err("OAuth credentials changed during refresh".into());
            }
            return Err(format!("Token refresh failed ({status}): {code} ({hint})"));
        }
        let token = response.json::<TokenResponse>().await.map_err(|_err| {
            warn!(trigger, %status, "OAuth refresh returned malformed credentials");
            "Invalid OAuth refresh response"
        })?;
        let new_expires = token.expiry().inspect_err(|_| {
            warn!(trigger, %status, "OAuth refresh returned invalid credentials or lifetime");
        })?;
        let saved = self
            .auth_store
            .update_tokens(
                "anthropic",
                (access, refresh),
                &token.access_token,
                &token.refresh_token,
                new_expires,
            )
            .await
            .map_err(|_err| {
                warn!(trigger, "OAuth refresh persistence failed");
                "Failed to save refreshed credentials"
            })?;
        if !saved {
            warn!(trigger, "OAuth refresh discarded after credentials changed");
            return Err("OAuth credentials changed during refresh".into());
        }
        *rotation = Some(Rotation::new(access, &token.access_token));
        info!(trigger, %status, expires_in_s = token.expires_in,
            rotated = token.refresh_token != refresh, elapsed_ms = started.elapsed().as_millis(),
            "OAuth refresh succeeded");
        Ok(Some(token.access_token))
    }

    pub async fn refresh_if_needed(&self) -> Result<Option<String>, String> {
        // Fast path: check without the lock first.
        {
            let auth = match self.auth_store.get("anthropic").await {
                Some(auth) => auth,
                None => return Ok(None),
            };
            match auth {
                Auth::Api { key } => return Ok(Some(key)),
                Auth::WellKnown { token, .. } => return Ok(Some(token)),
                Auth::WebSession { .. } => return Ok(None),
                Auth::OAuth {
                    access, expires, ..
                } => {
                    if now_millis() + 300_000 < expires {
                        return Ok(Some(access));
                    }
                }
            }
        }

        // Acquire the mutex so only one refresh happens at a time.
        let mut rotation = self.refresh_lock.lock().await;

        // Re-check after acquiring the lock — another task may have already refreshed.
        let auth = match self.auth_store.get("anthropic").await {
            Some(auth) => auth,
            None => return Ok(None),
        };
        let (access, refresh, expires) = match auth {
            Auth::Api { key } => return Ok(Some(key)),
            Auth::WellKnown { token, .. } => return Ok(Some(token)),
            Auth::WebSession { .. } => return Ok(None),
            Auth::OAuth {
                access,
                refresh,
                expires,
                ..
            } => (access, refresh, expires),
        };
        if now_millis() + 300_000 < expires {
            return Ok(Some(access));
        }

        self.do_refresh(&access, &refresh, "expiry", &mut rotation)
            .await
    }

    /// Concurrent 401s for the same access token require only one rotation.
    pub async fn refresh_after_unauthorized(
        &self,
        rejected: &str,
    ) -> Result<Option<String>, String> {
        let mut rotation = self.refresh_lock.lock().await;
        match self.auth_store.get("anthropic").await {
            Some(Auth::OAuth {
                access, refresh, ..
            }) if access == rejected => {
                self.do_refresh(&access, &refresh, "http_401", &mut rotation)
                    .await
            }
            Some(Auth::OAuth { access, .. })
                if rotation
                    .as_ref()
                    .is_some_and(|r| r.matches(rejected, &access)) =>
            {
                info!("OAuth refresh skipped for superseded 401");
                Ok(Some(access))
            }
            Some(_) => Err("OAuth credentials changed since the rejected request".into()),
            None => Ok(None),
        }
    }

    pub async fn logout(&self) -> Result<(), ProxyError> {
        *self.pending.write().await = None;
        self.auth_store.remove("anthropic").await
    }

    pub async fn is_authenticated(&self) -> bool {
        self.auth_store.has("anthropic").await.unwrap_or(false)
    }
}

fn now_millis() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_errors_are_classified_without_echoing_provider_data() {
        let body = br#"{"error":"invalid_grant","error_description":"token secret expired or revoked","refresh_token":"secret"}"#;
        assert_eq!(failure_details(body), ("invalid_grant", "ambiguous"));
        assert_eq!(
            failure_details(br#"{"error":"secret","error_description":"secret already used"}"#),
            ("unknown", "reuse_or_rotation")
        );
        assert_eq!(
            failure_details(b"secret invalid_grant"),
            ("non_json", "unspecified")
        );
        assert!(!invalid_grant(
            reqwest::StatusCode::BAD_REQUEST,
            failure_details(br#"{"error":"invalid_request","message":"invalid_grant"}"#).0
        ));
        assert!(!invalid_grant(
            reqwest::StatusCode::BAD_GATEWAY,
            "invalid_grant"
        ));
        assert!(invalid_grant(
            reqwest::StatusCode::BAD_REQUEST,
            "invalid_grant"
        ));
    }

    #[test]
    fn delayed_401_only_reuses_the_successor_of_the_rejected_token() {
        let rotation = Rotation::new("old", "new");
        assert!(rotation.matches("old", "new"));
        assert!(!rotation.matches("old", "reconnected"));
        assert!(!rotation.matches("unrelated", "new"));
    }

    #[tokio::test]
    #[ignore = "Run alone with a disposable PostgreSQL database in PROXY_TEST_DATABASE_URL"]
    async fn refresh_races_preserve_new_login() {
        use axum::{Json, Router, routing::post};
        use std::sync::atomic::{AtomicUsize, Ordering};

        crate::db::init_db(&std::env::var("PROXY_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let store = Arc::new(AuthStore::new());
        assert!(
            !store.has("anthropic").await.unwrap(),
            "Requires an empty test database"
        );
        let grant = |access: &str, refresh: &str| Auth::OAuth {
            access: access.into(),
            refresh: refresh.into(),
            expires: now_millis() + 600_000,
            account_id: None,
            enterprise_url: None,
        };
        store
            .set("anthropic", grant("initial", "first"))
            .await
            .unwrap();
        let mut manager =
            OAuthManager::new(Client::builder().no_proxy().build().unwrap(), store.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        manager.token_url = format!("http://{}/token", listener.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let db = store.clone();
        let app = Router::new().route("/token",post(move || {
            let n = count.fetch_add(1, Ordering::SeqCst);
            let db = db.clone();
            async move {
                // A reconnect commits after the old refresh was sent but before
                // its response arrives. Test both success and invalid_grant.
                if n == 1 { db.set("anthropic", grant("replacement", "third")).await.unwrap(); }
                if n == 2 { db.set("anthropic", grant("latest", "fourth")).await.unwrap(); }
                if n >= 2 {
                    return (axum::http::StatusCode::BAD_REQUEST, Json(json!({"error":"invalid_grant","error_description":"revoked secret"})));
                }
                (axum::http::StatusCode::OK, Json(json!({"access_token":"next","refresh_token":"second","expires_in":3600,"token_type":"Bearer"})))
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (a, b) = tokio::join!(
            manager.refresh_after_unauthorized("initial"),
            manager.refresh_after_unauthorized("initial")
        );
        assert_eq!(a.unwrap().as_deref(), Some("next"));
        assert_eq!(b.unwrap().as_deref(), Some("next"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            manager
                .refresh_after_unauthorized("next")
                .await
                .unwrap_err(),
            "OAuth credentials changed during refresh"
        );
        assert_eq!(
            manager.refresh_if_needed().await.unwrap().as_deref(),
            Some("replacement")
        );
        assert_eq!(
            manager
                .refresh_after_unauthorized("replacement")
                .await
                .unwrap_err(),
            "OAuth credentials changed during refresh"
        );
        assert_eq!(
            manager.refresh_if_needed().await.unwrap().as_deref(),
            Some("latest")
        );
        assert!(
            manager
                .refresh_after_unauthorized("latest")
                .await
                .unwrap()
                .is_none()
        );
        assert!(!store.has("anthropic").await.unwrap());
        server.abort();
    }

    #[tokio::test]
    async fn callback_is_bound_to_latest_flow_and_consumed_once() {
        let manager = OAuthManager::new(Client::new(), Arc::new(AuthStore::new()));
        let first = manager.start_flow().await;
        let first_state = url::Url::parse(&first)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        let second = manager.start_flow().await;
        let state = url::Url::parse(&second)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        manager
            .take_verifier("code", &first_state)
            .await
            .unwrap_err();
        manager.take_verifier("", &state).await.unwrap_err();
        let verifier = manager.take_verifier("code", &state).await.unwrap();
        assert_ne!(verifier, state);
        manager.take_verifier("code", &state).await.unwrap_err();
    }

    #[tokio::test]
    async fn expired_callback_is_rejected() {
        let manager = OAuthManager::new(Client::new(), Arc::new(AuthStore::new()));
        *manager.pending.write().await = Some(PendingFlow {
            verifier: "v".into(),
            state: "s".into(),
            started: Instant::now()
                .checked_sub(std::time::Duration::from_secs(601))
                .unwrap(),
        });
        manager.take_verifier("code", "s").await.unwrap_err();
        assert!(manager.pending.read().await.is_none());
    }
    #[tokio::test]
    async fn resolves_and_caches_profile_identity_for_existing_logins() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/profile", listener.local_addr().unwrap());
        let expected = uuid::Uuid::new_v4().to_string();
        let owner = expected.clone();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            loop {
                let mut buffer = [0; 4096];
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                received.extend_from_slice(&buffer[..count]);
                if received.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8(received).unwrap().to_lowercase();
            assert!(request.contains("authorization: bearer local-profile-token"));
            let body = serde_json::json!({"account":{"uuid":owner}}).to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).as_bytes()).await.unwrap();
        });
        let manager = OAuthManager::new(
            Client::builder().no_proxy().build().unwrap(),
            Arc::new(AuthStore::new()),
        );
        assert_eq!(
            manager
                .account_uuid_at("local-profile-token", &url)
                .await
                .as_deref(),
            Some(expected.as_str())
        );
        server.await.unwrap();
        // The server is gone; this must come from the token-specific cache.
        assert_eq!(
            manager
                .account_uuid_at("local-profile-token", &url)
                .await
                .as_deref(),
            Some(expected.as_str())
        );
        let response: TokenResponse = serde_json::from_value(serde_json::json!({"access_token":"test", "refresh_token":"test", "expires_in":3600,"token_type":"Bearer","account":{"uuid":expected}})).unwrap();
        assert_eq!(
            response
                .account
                .as_ref()
                .and_then(account_uuid_from_value)
                .as_deref(),
            Some(expected.as_str())
        );
    }
}
