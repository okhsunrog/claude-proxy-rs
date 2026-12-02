use axum::{
    Json,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, from_str, json};
use std::sync::Arc;
use tracing::warn;

use llm_relay::wire::anthropic::MessagesResponse;

use crate::AppState;
use crate::capture::{Capture, capture_byte_stream};
use crate::error::ProxyError;
use crate::refusal::RefusalLog;
use crate::transforms::{
    stream_anthropic_to_openai_with_usage, transform_openai_request, transform_openai_response,
};

use super::auth::{authenticate_openai, send_with_reauth};
use crate::anthropic_transport::Outgoing;
use crate::body_budget::BodyPermit;

pub async fn list_models(State(state): State<Arc<AppState>>) -> Response {
    let model_ids = match state.models.list_enabled_ids().await {
        Ok(ids) => ids,
        Err(e) => {
            return e.to_openai_response();
        }
    };
    let models: Vec<Value> = model_ids
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "object": "model",
                "owned_by": if super::chatgpt::is_model(id) { "openai" } else { "anthropic" }
            })
        })
        .collect();

    Json(json!({
        "object": "list",
        "data": models
    }))
    .into_response()
}

pub async fn chat_completions(
    State(state): State<Arc<AppState>>,
    permit: BodyPermit,
    headers: HeaderMap,
    Json(raw_body): Json<Value>,
) -> Response {
    if raw_body
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(super::chatgpt::is_model)
    {
        return super::chatgpt::chat_completions(state, headers, raw_body, permit).await;
    }

    let model_name = raw_body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("claude-sonnet-4-5")
        .to_owned();
    // Parse model suffix (e.g., "claude-sonnet-4-5(high)" -> base model)
    let base_model = model_name
        .split_once('(')
        .map_or(model_name.as_str(), |(base, _)| base);

    let auth = match authenticate_openai(&headers, &state, base_model).await {
        Ok(a) => a,
        Err(err) => return err.to_openai_response(),
    };

    let cloak = state.should_cloak(headers.get("user-agent").and_then(|v| v.to_str().ok()));
    let policy = match state.compatibility.for_request(&headers) {
        Ok(policy) => policy,
        Err(message) => return ProxyError::InvalidRequest(message).to_openai_response(),
    };

    let stream = raw_body
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let capture = Capture::begin(
        &state.capture,
        "openai",
        "/v1/chat/completions",
        base_model,
        stream,
        &headers,
        &raw_body,
    )
    .await;
    let anthropic_value = match transform_openai_request(raw_body) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"error":e}))).into_response(),
    };
    let model = anthropic_value
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let session_id = crate::identity::session_id(
        &anthropic_value,
        &headers,
        &auth.client_key.id,
        &state.device_id,
    );
    let mut anthropic_value = anthropic_value;
    if cloak || anthropic_value.get("metadata").is_some() {
        crate::transforms::prepare::apply_identity(
            &mut anthropic_value,
            &state.device_id,
            auth.account_uuid.as_deref(),
            &session_id,
        );
    }
    let prepared = crate::transforms::prepare::prepare_with_policy(anthropic_value, cloak, policy);
    if let Some(capture) = &capture {
        capture
            .write_prepared(&prepared.body, &prepared.betas, cloak)
            .await;
    }

    // Serialize once and free the parsed body before waiting on upstream.
    let outgoing = match Outgoing::new(prepared.body, &state.inference_url) {
        Ok(outgoing) => outgoing,
        Err(e) => return ProxyError::ParseError(e.to_string()).to_openai_response(),
    };
    permit.release();
    let response = match send_with_reauth(
        &state,
        &auth.token,
        &state.inference_url,
        &outgoing,
        &prepared.betas,
        &session_id,
        &headers,
    )
    .await
    {
        Ok(response) => response,
        Err(e) => return e.to_openai_response(),
    };
    // Upstream has the request; non-streaming responses may take minutes.
    drop(outgoing);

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
        let mut response = (
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            Json(json!({ "error": text })),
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
        let sse_stream = stream_anthropic_to_openai_with_usage(
            body_stream,
            model,
            state.clone(),
            key_id,
            prepared.tool_name_map.clone(),
            refusals,
        );

        match Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::CONNECTION, "keep-alive")
            .body(Body::from_stream(sse_stream))
        {
            Ok(response) => response,
            Err(e) => ProxyError::ParseError(format!("Failed to build stream response: {e}"))
                .to_openai_response(),
        }
    } else {
        let text = match response.text().await {
            Ok(text) => text,
            Err(e) => {
                return ProxyError::ParseError(format!("Failed to read response: {}", e))
                    .to_openai_response();
            }
        };
        if let Some(capture) = &capture {
            capture.write_upstream_body(&text).await;
        }

        let response = from_str::<Value>(&text).and_then(|raw| {
            refusals.anthropic_message(&raw);
            serde_json::from_value::<MessagesResponse>(raw)
        });
        drop(text);
        let anthropic_response = match response {
            Ok(r) => r,
            Err(e) => {
                return ProxyError::ParseError(format!("Failed to parse response: {}", e))
                    .to_openai_response();
            }
        };

        // Record token usage (per-model; global is derived via aggregation)
        let usage_report = anthropic_response.usage.clone().unwrap_or_default();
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

        let openai_response =
            transform_openai_response(anthropic_response, &prepared.tool_name_map);
        match openai_response {
            Ok(value) => Json(value).into_response(),
            Err(e) => ProxyError::ParseError(e).to_openai_response(),
        }
    }
}
