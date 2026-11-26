use axum::{
    Json,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, from_str};
use std::sync::Arc;
use tracing::{debug, info, warn};

use crate::AppState;
use crate::auth::usage::usage_from_json;
use crate::capture::{Capture, capture_byte_stream};
use crate::error::ProxyError;
use crate::refusal::RefusalLog;
use crate::transforms::{restore_response_tool_names, stream_restore_native_tool_names_with_usage};

use super::auth::{authenticate_anthropic, build_anthropic_request, extract_client_betas};

pub async fn messages(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if body
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(super::chatgpt::is_model)
    {
        return super::chatgpt::messages(state, headers, body).await;
    }
    let model = body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("claude-sonnet-4-5");

    let auth = match authenticate_anthropic(&headers, &state, model).await {
        Ok(a) => a,
        Err(err) => return err.to_anthropic_response(),
    };

    let cloak = state.should_cloak(headers.get("user-agent").and_then(|v| v.to_str().ok()));
    let policy = match state.compatibility.for_request(&headers) {
        Ok(policy) => policy,
        Err(message) => return ProxyError::InvalidRequest(message).to_anthropic_response(),
    };
    let model = model.to_string();
    if let Err(error) = crate::transforms::tool_aliases::validate_tool_search(&body, &model) {
        return error.to_anthropic_response();
    }

    let stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let capture = Capture::begin(
        &state.capture,
        "anthropic",
        "/v1/messages",
        &model,
        stream,
        &headers,
        &body,
    )
    .await;

    // Apply all transformations via unified pipeline
    let thread_mode = match crate::thread_state::mode(&body) {
        Ok(mode) => mode,
        Err(error) => return error.to_anthropic_response(),
    };
    let scope = crate::thread_state::Scope {
        key: auth.client_key.id.clone(),
        model: model.clone(),
        account: auth.account_uuid.clone().unwrap_or_else(|| {
            use sha2::Digest;
            sha2::Sha256::digest(auth.token.as_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        }),
    };
    let continued = if thread_mode == Some("continue") {
        let previous = body
            .pointer("/thread/previous_message_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match state.threads.load(&scope, previous).await {
            Some(saved) => Some(saved),
            None => return ProxyError::ThreadNotFound.to_anthropic_response(),
        }
    } else {
        None
    };
    let session_id = continued
        .as_ref()
        .map(|s| s.session.clone())
        .unwrap_or_else(|| {
            crate::identity::session_id(&body, &headers, &auth.client_key.id, &state.device_id)
        });
    let mut body = body;
    if cloak || body.get("metadata").is_some() {
        crate::transforms::prepare::apply_identity(
            &mut body,
            &state.device_id,
            auth.account_uuid.as_deref(),
            &session_id,
        );
    }
    let transform_thinking = continued.as_ref().map_or_else(
        || {
            !crate::transforms::prepare::is_native_envelope(&body)
                && policy.profile != crate::compatibility::ClientProfile::Native
        },
        |s| s.transform_thinking,
    );
    let mut prepared = if let Some(saved) = continued {
        crate::transforms::prepare::prepare_continuation(body, saved.tools, transform_thinking)
    } else {
        crate::transforms::prepare::prepare_with_policy(body, cloak, policy)
    };
    // Forward beta flags the client sent in the `anthropic-beta` header. Native
    // Claude Code carries them there (not in a body `betas` field), and dropping
    // them makes Anthropic reject newer tool types like `advisor_*` with a 400.
    for beta in extract_client_betas(&headers) {
        if !prepared.betas.contains(&beta) {
            prepared.betas.push(beta);
        }
    }
    let tool_name_map = prepared.tool_name_map.clone();
    let thread_turn = thread_mode.map(|_| crate::thread_state::Turn {
        store: state.threads.clone(),
        scope,
        state: crate::thread_state::ThreadState {
            tools: tool_name_map.clone(),
            session: session_id.clone(),
            transform_thinking,
        },
    });
    if let Some(capture) = &capture {
        capture
            .write_prepared(&prepared.body, &prepared.betas, cloak)
            .await;
    }

    // Log outgoing request body keys for debugging
    if let Some(obj) = prepared.body.as_object() {
        let keys: Vec<&String> = obj.keys().collect();
        debug!(model = %model, stream = %stream, "Forwarding to Anthropic with body keys: {keys:?}");
    }

    let req_builder = build_anthropic_request(
        &state.http_client,
        &state.inference_url,
        &auth.token,
        Some(&prepared.betas),
        &session_id,
        &prepared.body,
        Some(&headers),
    );

    let response: reqwest::Response = match state
        .anthropic_transport
        .send(req_builder.json(&prepared.body))
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return ProxyError::AnthropicApiError(format!("Failed to contact Anthropic: {}", e))
                .to_anthropic_response();
        }
    };

    // On 401, force-refresh the OAuth token and retry once. This handles server-side
    // token revocation (e.g. password change) without waiting for local expiry.
    let response = if response.status() == StatusCode::UNAUTHORIZED {
        info!("Anthropic returned 401, force-refreshing OAuth token and retrying");
        let new_token = match state.oauth.force_refresh().await {
            Ok(Some(t)) => t,
            Ok(None) => {
                return ProxyError::NoAuthConfigured.to_anthropic_response();
            }
            Err(e) => {
                return ProxyError::OAuthError(e).to_anthropic_response();
            }
        };
        let retry_builder = build_anthropic_request(
            &state.http_client,
            &state.inference_url,
            &new_token,
            Some(&prepared.betas),
            &session_id,
            &prepared.body,
            Some(&headers),
        );
        match state
            .anthropic_transport
            .send(retry_builder.json(&prepared.body))
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return ProxyError::AnthropicApiError(format!(
                    "Failed to contact Anthropic on retry: {}",
                    e
                ))
                .to_anthropic_response();
            }
        }
    } else {
        response
    };

    if !response.status().is_success() {
        let status = response.status();
        let upstream_headers = response.headers().clone();
        if let Some(capture) = &capture {
            capture
                .write_upstream_response(status, response.headers())
                .await;
        }
        let text: String = response.text().await.unwrap_or_default();
        if let Some(capture) = &capture {
            capture.write_upstream_body(&text).await;
        }
        warn!(
            status = %status, model = %model,
            "Anthropic API error: {text}"
        );
        let mut response = (
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            text,
        )
            .into_response();
        super::auth::preserve_retry_headers(&upstream_headers, &mut response);
        return response;
    }

    // Update window resets from rate-limit headers on every successful response.
    state
        .usage_cache
        .patch_from_headers(response.headers())
        .await;
    if let Some(capture) = &capture {
        capture
            .write_upstream_response(response.status(), response.headers())
            .await;
    }

    let refusals = RefusalLog::new(&model, &auth.client_key.id, response.headers());
    if stream {
        let body_stream = capture_byte_stream(
            response.bytes_stream(),
            capture.as_ref().map(|c| c.upstream_stream_path()),
        );
        let key_id = auth.client_key.id.clone();
        // Transform stream tool names back to client-visible names and track usage.
        let transformed_stream = stream_restore_native_tool_names_with_usage(
            body_stream,
            state.clone(),
            key_id,
            model,
            tool_name_map,
            thread_turn,
            refusals,
        );

        match Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::CONNECTION, "keep-alive")
            .body(Body::from_stream(transformed_stream))
        {
            Ok(response) => response,
            Err(e) => ProxyError::ParseError(format!("Failed to build stream response: {e}"))
                .to_anthropic_response(),
        }
    } else {
        let text = match response.text().await {
            Ok(text) => text,
            Err(e) => {
                return ProxyError::ParseError(format!("Failed to read response: {}", e))
                    .to_anthropic_response();
            }
        };
        if let Some(capture) = &capture {
            capture.write_upstream_body(&text).await;
        }

        let mut json_response = match from_str::<Value>(&text) {
            Ok(r) => r,
            Err(e) => {
                return ProxyError::ParseError(format!("Failed to parse response: {}", e))
                    .to_anthropic_response();
            }
        };

        refusals.anthropic_message(&json_response);

        // Record token usage (per-model; global is derived via aggregation)
        if let Some(usage) = json_response.get("usage") {
            let usage_report = usage_from_json(usage);
            let window_resets = state.usage_cache.snapshot().await.window_state();

            if let Err(e) = state
                .client_keys
                .record_model_usage(&auth.client_key.id, &model, &usage_report, &window_resets)
                .await
            {
                warn!(
                    "Failed to record model usage for key {}/{model}: {e}",
                    auth.client_key.id
                );
            }
        }

        if let Some(turn) = thread_turn {
            turn.record(&json_response).await;
        }
        // Restore client-visible tool names in response.
        restore_response_tool_names(&mut json_response, &tool_name_map);
        Json(json_response).into_response()
    }
}

pub async fn count_tokens(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let model = body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("claude-sonnet-4-5");

    let auth = match authenticate_anthropic(&headers, &state, model).await {
        Ok(a) => a,
        Err(err) => return err.to_anthropic_response(),
    };

    let cloak = state.should_cloak(headers.get("user-agent").and_then(|v| v.to_str().ok()));
    let policy = match state.compatibility.for_request(&headers) {
        Ok(policy) => policy,
        Err(message) => return ProxyError::InvalidRequest(message).to_anthropic_response(),
    };
    let capture = Capture::begin(
        &state.capture,
        "anthropic",
        "/v1/messages/count_tokens",
        model,
        false,
        &headers,
        &body,
    )
    .await;

    let session_id =
        crate::identity::session_id(&body, &headers, &auth.client_key.id, &state.device_id);
    // Reuse prompt/tool/cache preparation without inference dispatch counters.
    let mut prepared = crate::transforms::prepare::prepare_count_with_policy(body, cloak, policy);
    // Forward client-supplied beta flags (see note in `messages`).
    for beta in extract_client_betas(&headers) {
        if !prepared.betas.contains(&beta) {
            prepared.betas.push(beta);
        }
    }
    if let Some(capture) = &capture {
        capture
            .write_prepared(&prepared.body, &prepared.betas, cloak)
            .await;
    }

    let req_builder = build_anthropic_request(
        &state.http_client,
        &state.count_tokens_url,
        &auth.token,
        Some(&prepared.betas),
        &session_id,
        &prepared.body,
        Some(&headers),
    );

    let response: reqwest::Response = match state
        .anthropic_transport
        .send(req_builder.json(&prepared.body))
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return ProxyError::AnthropicApiError(format!("Failed to contact Anthropic: {}", e))
                .to_anthropic_response();
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        if let Some(capture) = &capture {
            capture
                .write_upstream_response(status, response.headers())
                .await;
        }
        let text: String = response.text().await.unwrap_or_default();
        if let Some(capture) = &capture {
            capture.write_upstream_body(&text).await;
        }
        return (
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            text,
        )
            .into_response();
    }

    if let Some(capture) = &capture {
        capture
            .write_upstream_response(response.status(), response.headers())
            .await;
    }
    let text = match response.text().await {
        Ok(text) => text,
        Err(e) => {
            return ProxyError::ParseError(format!("Failed to read response: {}", e))
                .to_anthropic_response();
        }
    };
    if let Some(capture) = &capture {
        capture.write_upstream_body(&text).await;
    }

    let json_response: Value = match from_str(&text) {
        Ok(r) => r,
        Err(e) => {
            return ProxyError::ParseError(format!("Failed to parse response: {}", e))
                .to_anthropic_response();
        }
    };

    Json(json_response).into_response()
}
