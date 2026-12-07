//! Transport lifecycle shared by the two Anthropic inference adapters.
use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use super::auth::{preserve_retry_headers, send_with_reauth};
use crate::{
    AppState,
    anthropic_transport::Outgoing,
    body_budget::BodyPermit,
    capture::Capture,
    error::ProxyError,
    transforms::{prepare::PreparedRequest, tool_aliases::ToolNameMap},
};

pub(super) struct Dispatch<'a> {
    pub token: &'a str,
    pub session_id: &'a str,
    pub headers: &'a HeaderMap,
    pub capture: Option<&'a Capture>,
    pub cloak: bool,
}

impl Dispatch<'_> {
    pub async fn send(
        &self,
        state: &AppState,
        permit: BodyPermit,
        prepared: PreparedRequest,
    ) -> Result<(reqwest::Response, ToolNameMap), ProxyError> {
        if let Some(capture) = self.capture {
            capture
                .write_prepared(&prepared.body, &prepared.betas, self.cloak)
                .await;
        }
        // Free parsed JSON before releasing its budget. Keep only the serialized
        // bytes through a possible reauth retry, never through response delivery.
        let outgoing = Outgoing::new(prepared.body, &state.inference_url)
            .map_err(|e| ProxyError::ParseError(e.to_string()))?;
        permit.release();
        let response = send_with_reauth(
            state,
            self.token,
            &state.inference_url,
            &outgoing,
            &prepared.betas,
            self.session_id,
            self.headers,
        )
        .await?;
        drop(outgoing);
        if response.status().is_success() {
            state
                .usage_cache
                .patch_from_headers(response.headers())
                .await;
        }
        if let Some(capture) = self.capture {
            capture
                .write_upstream_response(response.status(), response.headers())
                .await;
        }
        Ok((response, prepared.tool_name_map))
    }
}

pub(super) async fn rejection<B: IntoResponse>(
    upstream: reqwest::Response,
    capture: Option<&Capture>,
    render: impl FnOnce(StatusCode, String) -> B,
) -> Response {
    let status = upstream.status();
    let headers = upstream.headers().clone();
    let text = upstream.text().await.unwrap_or_default();
    if let Some(capture) = capture {
        capture.write_upstream_body(&text).await;
    }
    let mut response = (status, render(status, text)).into_response();
    preserve_retry_headers(&headers, &mut response);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn rejection_keeps_status_and_retry_hints_but_not_private_headers() {
        let upstream = axum::http::Response::builder()
            .status(429)
            .header("retry-after", "5")
            .header("set-cookie", "private")
            .body("try later")
            .unwrap()
            .into();
        let response = rejection(upstream, None, |_, text| {
            axum::Json(serde_json::json!({"error": text}))
        })
        .await;
        assert_eq!(response.status(), 429);
        assert_eq!(response.headers().get("retry-after").unwrap(), "5");
        assert!(!response.headers().contains_key("set-cookie"));
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), br#"{"error":"try later"}"#);
    }
}
