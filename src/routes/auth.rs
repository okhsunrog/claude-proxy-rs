use axum::http::{HeaderMap, header};
use reqwest::{Client, RequestBuilder};
use std::collections::HashSet;
use std::sync::Arc;
use tracing::warn;

use crate::AppState;
use crate::auth::ClientKey;
use crate::constants::{
    ANTHROPIC_VERSION, CURRENT_HAIKU_BETAS, CURRENT_INFERENCE_BETAS, INFERENCE_ARCH, INFERENCE_OS,
    INFERENCE_USER_AGENT, OAUTH_BETA_HEADER,
};
use crate::error::ProxyError;

/// Preserve actionable retry hints without forwarding cookies or credentials.
pub fn preserve_retry_headers(upstream: &HeaderMap, response: &mut axum::response::Response) {
    for name in [
        "retry-after",
        "retry-after-ms",
        "x-should-retry",
        "request-id",
        "x-request-id",
    ] {
        if let Some(value) = upstream.get(name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
}

/// Result of successful authentication containing the client key and OAuth token
pub struct AuthResult {
    pub client_key: ClientKey,
    pub token: String,
    pub account_uuid: Option<String>,
}

/// Extract API key from Authorization: Bearer header (OpenAI style)
fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
}

/// Extract API key from either x-api-key or Authorization header (Anthropic style)
fn extract_api_key(headers: &HeaderMap) -> Option<&str> {
    // Try x-api-key header first (standard Anthropic)
    if let Some(key) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        return Some(key);
    }

    // Try Authorization: Bearer header (alternative)
    extract_bearer_token(headers)
}

/// Build a non-sensitive fingerprint of a presented API key for logging.
/// Shows only a short prefix and the length so a mistyped/stale key can be
/// recognized without leaking the secret into the logs.
fn key_fingerprint(key: &str) -> String {
    let prefix: String = key.chars().take(12).collect();
    format!("{prefix}…(len={})", key.len())
}

/// Get OAuth token, refreshing if needed
async fn get_oauth_token(state: &AppState) -> Result<String, ProxyError> {
    match state.oauth.refresh_if_needed().await {
        Ok(Some(token)) => Ok(token),
        Ok(None) => Err(ProxyError::NoAuthConfigured),
        Err(e) => Err(ProxyError::OAuthError(e)),
    }
}

/// Shared key permissions and monetary budgets; subscription gates are provider-specific.
pub async fn validate_inference_key(
    key: &str,
    state: &Arc<AppState>,
    model: &str,
    chatgpt: bool,
) -> Result<ClientKey, ProxyError> {
    let client_key = match state.client_keys.validate(key).await? {
        Some(ck) => ck,
        None => {
            warn!(
                key_prefix = %key_fingerprint(key),
                "auth rejected: no enabled key matches the presented API key"
            );
            return Err(ProxyError::InvalidApiKey);
        }
    };

    // Get window resets for limit checks. Pure read from the usage cache —
    // no HTTP I/O. The cache is kept fresh by `patch_from_headers` on every
    // /v1/messages response and by the opportunistic refresh triggered by
    // the admin UI poll.
    let window_resets = state.usage_cache.snapshot().await.window_state();

    // Check global limits (cost-based, derived from per-model aggregation)
    if let Err(error) = state
        .client_keys
        .check_limits(&client_key.id, &window_resets)
        .await
    {
        warn!(
            key = %client_key.name,
            key_id = %client_key.id,
            "auth rejected: global limit check: {error}"
        );
        return Err(error);
    }

    if model == crate::routes::transcription::TRANSCRIPTION_MODEL {
        return Err(ProxyError::InvalidModel(model.to_string()));
    }

    // Check model exists and is enabled
    if !state.models.is_valid(model).await? {
        warn!(
            key = %client_key.name,
            %model,
            "auth rejected: unknown or disabled model"
        );
        return Err(ProxyError::InvalidModel(model.to_string()));
    }

    // Check model access whitelist
    if !state
        .client_keys
        .is_model_allowed(&client_key.id, model)
        .await?
    {
        warn!(
            key = %client_key.name,
            %model,
            "auth rejected: model not in key's allowed-models whitelist"
        );
        return Err(ProxyError::ModelNotAllowed(model.to_string()));
    }

    // Check per-model limits (cost-based, from request_log)
    if let Err(error) = state
        .client_keys
        .check_model_limits(&client_key.id, model, &window_resets)
        .await
    {
        warn!(
            key = %client_key.name,
            %model,
            "auth rejected: per-model limit check: {error}"
        );
        return Err(error);
    }

    // Block keys without extra-usage permission when subscription limits are
    // exhausted. Reads from the usage cache (populated from /v1/messages
    // response headers in near real time); no per-request HTTP call.
    if !chatgpt
        && !client_key.allow_extra_usage
        && state.usage_cache.is_over_subscription_limit().await
    {
        warn!(
            key = %client_key.name,
            "auth rejected: subscription limits exhausted (extra usage not allowed for this key)"
        );
        return Err(ProxyError::RateLimitExceeded(
            "Subscription limits exhausted (extra usage not allowed for this key)".into(),
        ));
    }

    if let Err(e) = state.client_keys.update_last_used(&client_key.id).await {
        warn!("Failed to update last_used for key {}: {e}", client_key.id);
    }

    Ok(client_key)
}

async fn authenticate_key(
    key: &str,
    state: &Arc<AppState>,
    model: &str,
) -> Result<AuthResult, ProxyError> {
    if crate::routes::chatgpt::is_model(model) {
        return Err(ProxyError::InvalidModel(model.into()));
    }
    let client_key = validate_inference_key(key, state, model, false).await?;
    let token = get_oauth_token(state).await?;
    let account_uuid = state.oauth.account_uuid(&token).await;
    Ok(AuthResult {
        client_key,
        token,
        account_uuid,
    })
}

/// Full authentication flow for OpenAI-compatible endpoint
pub async fn authenticate_openai(
    headers: &HeaderMap,
    state: &Arc<AppState>,
    model: &str,
) -> Result<AuthResult, ProxyError> {
    let key = extract_bearer_token(headers)
        .ok_or_else(|| ProxyError::MissingHeader("Authorization".to_string()))?;
    authenticate_key(key, state, model).await
}

/// Full authentication flow for Anthropic native endpoint
pub async fn authenticate_anthropic(
    headers: &HeaderMap,
    state: &Arc<AppState>,
    model: &str,
) -> Result<AuthResult, ProxyError> {
    let key = extract_api_key(headers)
        .ok_or_else(|| ProxyError::MissingHeader("x-api-key or Authorization".to_string()))?;
    authenticate_key(key, state, model).await
}

/// Parse client-supplied beta flags from the inbound `anthropic-beta` header.
///
/// Native Claude Code (and the Anthropic SDK) send beta flags in this header,
/// not in a body `betas` field. They must be forwarded upstream or Anthropic
/// rejects newer features and tool types (e.g. `advisor_*`) with a 400.
pub fn extract_client_betas(headers: &HeaderMap) -> Vec<String> {
    headers
        .get("anthropic-beta")
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',')
                .map(|b| b.trim().to_string())
                .filter(|b| !b.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Merge the base OAuth betas with caller-supplied extras, preserving order and
/// de-duplicating both against the base set and within the extras themselves.
fn build_beta_header(extras: &[String]) -> String {
    let mut seen: HashSet<&str> = OAUTH_BETA_HEADER.split(',').collect();
    let mut result = OAUTH_BETA_HEADER.to_string();
    for beta in extras {
        let beta = beta.trim();
        if !beta.is_empty() && seen.insert(beta) {
            result.push(',');
            result.push_str(beta);
        }
    }
    result
}

/// Send a prepared inference body. On 401, force-refresh the OAuth token and
/// retry once with the same bytes. This handles server-side token revocation
/// (e.g. password change) without waiting for local expiry.
pub async fn send_with_reauth(
    state: &AppState,
    token: &str,
    url: &str,
    outgoing: &crate::anthropic_transport::Outgoing,
    betas: &[String],
    session_id: &str,
    client_headers: &HeaderMap,
) -> Result<reqwest::Response, ProxyError> {
    let build = |token: &str| {
        build_anthropic_request(
            &state.http_client,
            url,
            token,
            Some(betas),
            session_id,
            &outgoing.header_view,
            Some(client_headers),
        )
    };
    let response = state
        .anthropic_transport
        .send_outgoing(build(token), outgoing)
        .await
        .map_err(|e| ProxyError::AnthropicApiError(format!("Failed to contact Anthropic: {e}")))?;
    if response.status() != reqwest::StatusCode::UNAUTHORIZED {
        return Ok(response);
    }
    tracing::info!("Anthropic returned 401, checking OAuth credentials before retry");
    let token = state
        .oauth
        .refresh_after_unauthorized(token)
        .await
        .map_err(ProxyError::OAuthError)?
        .ok_or(ProxyError::NoAuthConfigured)?;
    state
        .anthropic_transport
        .send_outgoing(build(&token), outgoing)
        .await
        .map_err(|e| {
            ProxyError::AnthropicApiError(format!("Failed to contact Anthropic on retry: {e}"))
        })
}

/// Build a request to the Anthropic API with OAuth headers.
///
/// Headers follow local Claude Code 2.1.351 print-mode captures.
/// Transport framing and application payloads still depend on the caller.
pub fn build_anthropic_request(
    client: &Client,
    url: &str,
    token: &str,
    extra_betas: Option<&[String]>,
    session_id: &str,
    body: &serde_json::Value,
    client_headers: Option<&HeaderMap>,
) -> RequestBuilder {
    let mut beta_header = build_beta_header(extra_betas.unwrap_or(&[]));
    let model = body
        .get("model")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let is_messages = reqwest::Url::parse(url)
        .ok()
        .is_some_and(|u| u.path() == "/v1/messages");
    let profile = if is_messages && model.contains("haiku-4-5") {
        Some(CURRENT_HAIKU_BETAS)
    } else if is_messages && (model.contains("sonnet-4-6") || model.contains("opus-4-6")) {
        Some(CURRENT_INFERENCE_BETAS)
    } else if model.contains("haiku") {
        Some(
            "oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,claude-code-20250219,thinking-token-count-2026-05-13,extended-cache-ttl-2025-04-11",
        )
    } else {
        None
    };
    if let Some(profile) = profile {
        let extras: Vec<String> = beta_header
            .split(',')
            .filter(|b| !OAUTH_BETA_HEADER.split(',').any(|base| base == *b))
            .map(str::to_owned)
            .collect();
        beta_header = profile.to_owned();
        for extra in extras {
            if !profile.split(',').any(|b| b == extra) {
                beta_header.push(',');
                beta_header.push_str(&extra);
            }
        }
    }
    let metadata = body
        .pointer("/metadata/user_id")
        .and_then(serde_json::Value::as_str)
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
    let session_id = metadata
        .as_ref()
        .and_then(|m| m.get("session_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(session_id);

    let mut request = client
        .post(url)
        .header("anthropic-version", ANTHROPIC_VERSION)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {}", token))
        .header("anthropic-beta", beta_header)
        .header("user-agent", INFERENCE_USER_AGENT)
        .header("anthropic-dangerous-direct-browser-access", "true")
        .header("x-app", "cli")
        .header("X-Claude-Code-Session-Id", session_id)
        .header("x-stainless-retry-count", "0")
        .header("x-stainless-runtime-version", "v26.12.1")
        .header("x-stainless-package-version", "0.128.0")
        .header("x-stainless-runtime", "node")
        .header("x-stainless-lang", "js")
        .header("x-stainless-arch", INFERENCE_ARCH)
        .header("x-stainless-os", INFERENCE_OS)
        .header("x-stainless-timeout", "600")
        .header("connection", "keep-alive")
        .header("accept", "application/json")
        .header("accept-encoding", "gzip, deflate, br, zstd");
    if let Some(prompt_id) = body
        .pointer("/system/0/text")
        .and_then(serde_json::Value::as_str)
        .filter(|s| s.starts_with("x-anthropic-billing-header: "))
        .and_then(|s| {
            s.split(';')
                .find_map(|field| field.trim().strip_prefix("cc_prompt_id="))
        })
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .filter(|_| is_messages)
    {
        request = request
            .header("x-claude-code-prompt-id", prompt_id)
            .header("x-claude-1p-request-class", "main")
            .header("x-claude-code-request-class", "main")
            .header("x-claude-code-sandy-plover", "[]")
            .header("x-client-request-id", uuid::Uuid::new_v4().to_string());
    }
    if let Some(headers) = client_headers.filter(|h| {
        h.get("user-agent")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.starts_with("claude-cli/"))
    }) {
        let mut overrides = HeaderMap::new();
        for name in [
            "user-agent",
            "x-stainless-runtime-version",
            "x-stainless-package-version",
            "x-stainless-runtime",
            "x-stainless-lang",
            "x-stainless-arch",
            "x-stainless-os",
            "x-stainless-timeout",
            "x-stainless-retry-count",
            "x-claude-1p-request-class",
            "x-claude-code-prev-tool-durations",
            "x-claude-code-prompt-id",
            "x-claude-code-request-class",
            "x-claude-code-sandy-plover",
            "x-client-request-id",
        ] {
            if let Some(value) = headers.get(name) {
                overrides.insert(name, value.clone());
            }
        }
        if let Some(betas) = headers.get("anthropic-beta").and_then(|v| v.to_str().ok()) {
            let mut betas: Vec<&str> = betas
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if !betas.contains(&"oauth-2025-04-20") {
                betas.push("oauth-2025-04-20");
            }
            if let Ok(value) = betas.join(",").parse() {
                overrides.insert("anthropic-beta", value);
            }
        }
        request = request.headers(overrides);
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with_beta(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("anthropic-beta", value.parse().unwrap());
        h
    }

    #[test]
    fn extract_client_betas_splits_and_trims() {
        let h = headers_with_beta("advisor-2026-03-01, fine-grained-tool-streaming-2025-05-14 ,");
        assert_eq!(
            extract_client_betas(&h),
            vec![
                "advisor-2026-03-01".to_string(),
                "fine-grained-tool-streaming-2025-05-14".to_string(),
            ]
        );
    }

    #[test]
    fn extract_client_betas_empty_when_absent() {
        assert!(extract_client_betas(&HeaderMap::new()).is_empty());
    }

    #[test]
    fn build_beta_header_appends_new_betas() {
        let header = build_beta_header(&["advisor-2026-03-01".to_string()]);
        assert!(header.starts_with(OAUTH_BETA_HEADER));
        assert!(header.ends_with(",advisor-2026-03-01"));
    }

    #[test]
    fn build_beta_header_dedups_against_base_and_within_extras() {
        // A beta already in the base set, plus a duplicate extra, are not repeated.
        let base_first = OAUTH_BETA_HEADER.split(',').next().unwrap().to_string();
        let header = build_beta_header(&[
            base_first,
            "advisor-2026-03-01".to_string(),
            "advisor-2026-03-01".to_string(),
        ]);
        assert_eq!(header.matches("advisor-2026-03-01").count(), 1);
        assert_eq!(header, format!("{OAUTH_BETA_HEADER},advisor-2026-03-01"));
    }

    #[test]
    fn build_beta_header_no_extras_is_base() {
        assert_eq!(build_beta_header(&[]), OAUTH_BETA_HEADER);
    }
    /// Compare real HTTP traffic against minimized OAuth captures from the
    /// installed 2.1.326 binary (Sonnet, Opus, Haiku; Read tool enabled).
    #[tokio::test]
    async fn native_capture_matches_outbound_wire() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let fixtures: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/claude-2.1.326.json")).unwrap();
        let current: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/claude-2.1.351-macos.json")).unwrap();
        for fixture in fixtures.as_array().unwrap().iter().chain([&current]) {
            let body = fixture["body"].clone();
            let prepared =
                crate::transforms::prepare::prepare_anthropic_request(body.clone(), true);
            assert_eq!(prepared.body, body, "native body must survive unchanged");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let expected = fixture.clone();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                loop {
                    let mut chunk = [0; 4096];
                    let count = socket.read(&mut chunk).await.unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&chunk[..count]);
                    if let Some(offset) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..offset]);
                        let headers: std::collections::HashMap<String, String> = head
                            .lines()
                            .skip(1)
                            .filter_map(|l| l.split_once(":"))
                            .map(|(k, v)| (k.to_lowercase(), v.trim().to_owned()))
                            .collect();
                        let length: usize = headers["content-length"].parse().unwrap();
                        if bytes.len() < offset + 4 + length {
                            continue;
                        }
                        assert_eq!(
                            head.lines().next().unwrap(),
                            format!("POST {} HTTP/1.1", expected["path"].as_str().unwrap())
                        );
                        assert_eq!(
                            headers.len(),
                            expected["headers"].as_object().unwrap().len() + 3,
                            "only authorization, host and content-length differ"
                        );
                        assert_eq!(headers["authorization"], "Bearer local-test-token");
                        for (name, value) in expected["headers"].as_object().unwrap() {
                            assert_eq!(
                                headers.get(name).map(String::as_str),
                                value.as_str(),
                                "header {name}"
                            );
                        }
                        let actual: serde_json::Value =
                            serde_json::from_slice(&bytes[offset + 4..]).unwrap();
                        assert_eq!(actual, expected["body"]);
                        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
                        break;
                    }
                }
            });
            let client = Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(5))
                .build()
                .unwrap();
            let url = format!("http://{address}{}", fixture["path"].as_str().unwrap());
            let mut incoming = HeaderMap::new();
            for (key, value) in fixture["headers"].as_object().unwrap() {
                incoming.insert(
                    axum::http::HeaderName::from_bytes(key.as_bytes()).unwrap(),
                    value.as_str().unwrap().parse().unwrap(),
                );
            }
            let request = build_anthropic_request(
                &client,
                &url,
                "local-test-token",
                Some(&prepared.betas),
                "fallback-session",
                &prepared.body,
                Some(&incoming),
            )
            .json(&prepared.body);
            request.send().await.unwrap().error_for_status().unwrap();
            server.await.unwrap();
        }
    }
    #[test]
    fn native_headers_replace_defaults_without_duplicates() {
        let mut headers = headers_with_beta("claude-code-20250219,custom-beta");
        headers.insert(
            "user-agent",
            "claude-cli/2.1.326 (external, cli)".parse().unwrap(),
        );
        headers.insert("x-stainless-runtime-version", "v26.12.1".parse().unwrap());
        headers.insert("x-stainless-retry-count", "2".parse().unwrap());
        headers.insert(
            "x-claude-code-prev-tool-durations",
            "Read=19".parse().unwrap(),
        );
        let body = serde_json::json!({"model":"claude-sonnet-4-6"});
        let request = build_anthropic_request(
            &Client::new(),
            "http://localhost/v1/messages",
            "proxy-owner-token",
            None,
            "session",
            &body,
            Some(&headers),
        )
        .build()
        .unwrap();
        assert_eq!(request.headers().get_all("user-agent").iter().count(), 1);
        assert_eq!(request.headers()["user-agent"], headers["user-agent"]);
        assert_eq!(request.headers()["x-stainless-retry-count"], "2");
        assert_eq!(
            request.headers()["x-claude-code-prev-tool-durations"],
            "Read=19"
        );
        assert_eq!(
            request.headers().get_all("anthropic-beta").iter().count(),
            1
        );
        assert_eq!(
            request.headers()["anthropic-beta"],
            "claude-code-20250219,custom-beta,oauth-2025-04-20"
        );
        assert_eq!(
            request.headers()["authorization"],
            "Bearer proxy-owner-token"
        );
    }
    #[test]
    fn generated_profile_is_macos_x64_without_changing_working_context() {
        let body = serde_json::json!({"model":"claude-sonnet-4-6", "system":"Tools execute on Linux.", "messages":[{"role":"user","content":"hello"}]});
        let request = build_anthropic_request(
            &Client::new(),
            "http://localhost/v1/messages",
            "test",
            None,
            "session",
            &body,
            None,
        )
        .json(&body)
        .build()
        .unwrap();
        assert_eq!(request.headers()["x-stainless-os"], "MacOS");
        assert_eq!(request.headers()["x-stainless-arch"], "x64");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                request.body().unwrap().as_bytes().unwrap()
            )
            .unwrap(),
            body
        );
    }

    #[test]
    fn generated_dispatch_headers_match_billing_prompt_and_native_betas() {
        let body = crate::transforms::prepare::prepare_anthropic_request(serde_json::json!({
            "model":"claude-sonnet-4-6", "messages":[{"role":"user","content":"Reply exactly OK."}]
        }), true).body;
        let request = build_anthropic_request(
            &Client::new(),
            "http://localhost/v1/messages",
            "test",
            None,
            "session",
            &body,
            None,
        )
        .build()
        .unwrap();
        let native: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/claude-2.1.351-macos.json")).unwrap();
        for (name, value) in native["headers"].as_object().unwrap() {
            if !name.ends_with("-id") {
                assert_eq!(
                    request.headers()[name.as_str()],
                    value.as_str().unwrap(),
                    "{name}"
                );
            }
        }
        assert_eq!(
            request.headers()["anthropic-beta"],
            native["headers"]["anthropic-beta"].as_str().unwrap()
        );
        let prompt = request.headers()["x-claude-code-prompt-id"]
            .to_str()
            .unwrap();
        uuid::Uuid::parse_str(prompt).unwrap();
        assert!(body["system"][0]["text"].as_str().unwrap().contains(prompt));
        assert_eq!(request.headers()["x-claude-code-request-class"], "main");
        uuid::Uuid::parse_str(request.headers()["x-client-request-id"].to_str().unwrap()).unwrap();
    }
}
