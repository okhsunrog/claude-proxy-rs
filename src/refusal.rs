use axum::http::HeaderMap;
use serde_json::Value;
use std::collections::HashSet;

pub(crate) struct RefusalLog {
    requested_model: String,
    key_id: String,
    request_id: Option<String>,
}

impl RefusalLog {
    pub(crate) fn new(requested_model: &str, key_id: &str, headers: &HeaderMap) -> Self {
        let request_id = ["request-id", "x-request-id"]
            .into_iter()
            .filter_map(|name| headers.get(name)?.to_str().ok())
            .find(|id| !id.is_empty())
            .map(str::to_owned);
        Self {
            requested_model: requested_model.to_owned(),
            key_id: key_id.to_owned(),
            request_id,
        }
    }

    pub(crate) fn anthropic_message(&self, message: &Value) {
        for block in message
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|block| is_refusal_fallback(block))
        {
            self.anthropic_fallback(block);
        }
        if string(message, "stop_reason") == Some("refusal") {
            self.anthropic_stop(message, string(message, "model"));
        }
    }

    pub(crate) fn anthropic_stream(self) -> impl FnMut(&Value) + Send {
        let mut model = None;
        let mut fallback_indices = HashSet::new();
        let mut stopped = false;

        move |event| match string(event, "type") {
            Some("message_start") => {
                model = event
                    .pointer("/message/model")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            Some("content_block_start") => {
                if let Some(block) = event.get("content_block")
                    && is_refusal_fallback(block)
                    && let Some(index) = event.get("index").and_then(Value::as_u64)
                    && fallback_indices.insert(index)
                {
                    self.anthropic_fallback(block);
                    if let Some(next_model) = block.pointer("/to/model").and_then(Value::as_str) {
                        model = Some(next_model.to_owned());
                    }
                }
            }
            Some("message_delta") => {
                if !stopped
                    && let Some(delta) = event.get("delta")
                    && string(delta, "stop_reason") == Some("refusal")
                {
                    stopped = true;
                    self.anthropic_stop(delta, model.as_deref());
                }
            }
            _ => {}
        }
    }

    pub(crate) fn gpt_stream(self) -> impl FnMut(&Value) + Send {
        let mut model = None;
        let mut recorded = false;

        move |event| {
            if recorded {
                return;
            }
            if let Some(response_model) = event.pointer("/response/model").and_then(Value::as_str) {
                model = Some(response_model.to_owned());
            }
            if let Some(reason) = gpt_refusal(event) {
                recorded = true;
                self.record("gpt", reason, model.as_deref(), None, None);
            }
        }
    }

    fn anthropic_fallback(&self, block: &Value) {
        self.record(
            "anthropic",
            "fallback",
            block.pointer("/from/model").and_then(Value::as_str),
            block.pointer("/trigger/category").and_then(Value::as_str),
            block.pointer("/to/model").and_then(Value::as_str),
        );
    }

    fn anthropic_stop(&self, stop: &Value, model: Option<&str>) {
        self.record(
            "anthropic",
            "refusal",
            model,
            stop.pointer("/stop_details/category")
                .and_then(Value::as_str),
            None,
        );
    }

    fn record(
        &self,
        provider: &'static str,
        reason: &'static str,
        model: Option<&str>,
        category: Option<&str>,
        fallback_model: Option<&str>,
    ) {
        tracing::info!(
            provider,
            reason,
            requested_model = self.requested_model.as_str(),
            model = model.unwrap_or(&self.requested_model),
            category,
            fallback_model,
            upstream_request_id = self.request_id.as_deref(),
            key_id = self.key_id.as_str(),
            "upstream_refusal"
        );
    }
}

fn string<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

fn is_refusal_fallback(block: &Value) -> bool {
    string(block, "type") == Some("fallback")
        && block.pointer("/trigger/type").and_then(Value::as_str) == Some("refusal")
}

fn gpt_refusal(event: &Value) -> Option<&'static str> {
    let refusal = match string(event, "type")? {
        "response.refusal.delta" | "response.refusal.done" => true,
        "response.content_part.added" | "response.content_part.done" => {
            event.pointer("/part/type").and_then(Value::as_str) == Some("refusal")
        }
        "response.output_item.done" => event.get("item").is_some_and(has_refusal_content),
        "response.completed" | "response.incomplete" | "response.failed" => {
            if event
                .pointer("/response/incomplete_details/reason")
                .and_then(Value::as_str)
                == Some("content_filter")
            {
                return Some("content_filter");
            }
            event
                .pointer("/response/output")
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(has_refusal_content))
        }
        _ => false,
    };
    refusal.then_some("refusal")
}

fn has_refusal_content(item: &Value) -> bool {
    item.get("content")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts
                .iter()
                .any(|part| string(part, "type") == Some("refusal"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io,
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Default)]
    struct LogOutput(Arc<Mutex<Vec<u8>>>);

    impl io::Write for LogOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .map_err(|e| io::Error::other(e.to_string()))?
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn collect_logs(run: impl FnOnce(RefusalLog)) -> String {
        let output = LogOutput::default();
        let writer = output.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let mut headers = HeaderMap::new();
        headers.insert("request-id", "req_test".parse().unwrap());
        headers.insert("authorization", "Bearer sensitive-key".parse().unwrap());
        tracing::subscriber::with_default(subscriber, || {
            run(RefusalLog::new("requested", "key_test", &headers));
        });
        let logs = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert!(!logs.contains("sensitive"));
        logs
    }

    fn fallback() -> Value {
        json!({"type":"fallback", "from":{"model":"claude-primary"},
            "to":{"model":"claude-backup"}, "trigger":{"type":"refusal","category":"cyber"}})
    }

    #[test]
    fn anthropic_json_covers_fallback_and_final_refusal_without_logging_text() {
        let logs = collect_logs(|log| {
            log.anthropic_message(&json!({
                "model":"claude-backup",
                "content":[fallback(), {"type":"text", "text":"sensitive output"}],
                "stop_reason":"refusal",
                "stop_details":{"category":"unknown_future_category", "explanation":"sensitive explanation"}
            }));
        });
        assert_eq!(logs.matches("upstream_refusal").count(), 2);
        assert!(logs.contains("category=\"cyber\""));
        assert!(logs.contains("fallback_model=\"claude-backup\""));
        assert!(logs.contains("category=\"unknown_future_category\""));
        assert!(logs.contains("upstream_request_id=\"req_test\""));
        assert!(logs.contains("key_id=\"key_test\""));
    }

    #[test]
    fn anthropic_stream_reports_each_hop_and_ignores_duplicate_frames() {
        let logs = collect_logs(|log| {
            let mut observe = log.anthropic_stream();
            observe(&json!({"type":"message_start", "message":{"model":"claude-primary"}}));
            let hop = json!({"type":"content_block_start", "index":1, "content_block":fallback()});
            let refusal = json!({"type":"message_delta", "delta":{"stop_reason":"refusal"}});
            for event in [&hop, &hop, &refusal, &refusal] {
                observe(event);
            }
        });
        assert_eq!(logs.matches("upstream_refusal").count(), 2);
        assert_eq!(logs.matches("reason=\"fallback\"").count(), 1);
        assert!(
            logs.lines().any(|line| line.contains("reason=\"refusal\"")
                && line.contains(" model=\"claude-backup\""))
        );
    }

    #[test]
    fn gpt_stream_reports_early_refusal_and_accepts_terminal_only_signals() {
        let refusal = json!({"type":"response.refusal.delta", "delta":"sensitive refusal"});
        let filter = json!({"type":"response.incomplete", "response":{
            "model":"gpt-filtered", "incomplete_details":{"reason":"content_filter"}}});
        let terminal = json!({"type":"response.completed", "response":{
            "output":[{"type":"message", "content":[{"type":"refusal", "refusal":"sensitive refusal"}]}]}});
        let logs = collect_logs(|log| {
            let mut observe = log.gpt_stream();
            observe(&json!({"type":"response.created", "response":{"model":"gpt-resolved"}}));
            observe(&refusal);
            observe(&json!({"type":"response.refusal.done"}));
            observe(&terminal);
            observe(&filter);
        });
        assert_eq!(logs.matches("upstream_refusal").count(), 1);
        assert!(logs.contains(" model=\"gpt-resolved\""));
        assert_eq!(gpt_refusal(&terminal), Some("refusal"));
        assert_eq!(gpt_refusal(&filter), Some("content_filter"));
    }

    #[test]
    fn ordinary_text_and_sticky_routing_are_not_refusals() {
        let logs = collect_logs(|log| {
            log.anthropic_message(&json!({
                "content":[{"type":"text", "text":"refusal"}], "stop_reason":"end_turn",
                "usage":{"iterations":[{"type":"fallback_message"}]}
            }));
            let mut observe = log.gpt_stream();
            observe(&json!({"type":"response.output_text.delta", "delta":"refusal"}));
            observe(&json!({"type":"response.incomplete", "response":{
                "incomplete_details":{"reason":"max_output_tokens"}}}));
        });
        assert!(logs.is_empty());
    }
}
