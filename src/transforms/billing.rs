//! Generated billing text and final-body CCH, checked against macOS 2.1.351.
//! Despite its name, x-anthropic-billing-header is system[0].text, not an HTTP
//! header. The SHA-256 prompt suffix and xxHash64 body checksum are independent.
//! Algorithm reference: CLIProxyAPI 7df56074, claude_signing.go (MIT notice in
//! licenses/CLIProxyAPI.txt). This checksum is not an authentication credential.
use anyhow::{Context, Result};
use bytes::Bytes;
use serde::{
    Serialize, Serializer,
    ser::{SerializeMap, SerializeSeq},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use xxhash_rust::xxh64::Xxh64;

use crate::constants::CAPTURED_CLAUDE_CODE_VERSION;

// Constants recovered from the client implementation and checked against the
// 2.1.326 macOS capture. This public salt is compatibility data, not a secret.
// These are zero-based UTF-16 offsets; absent positions contribute ASCII '0'.
const PROMPT_SALT: &str = "59cf53e54c78";
const PROMPT_SAMPLE_INDICES: [usize; 3] = [4, 7, 20];
const PROMPT_SUFFIX_HEX_LEN: usize = 3;

/// Build the first system text block for a generated SDK-style request.
/// Native blocks are preserved by preparation; this only synthesizes missing
/// identity. `dispatch` is false for count_tokens, which omits prompt counters.
/// The UUID is also read by routes::auth to populate the prompt-ID header.
pub fn prefix(body: &Value, dispatch: bool) -> String {
    let content = body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        })
        .and_then(|m| m.get("content"));
    let text = content
        .and_then(|v| {
            v.as_str().or_else(|| {
                v.as_array()
                    .and_then(|a| a.iter().find_map(|b| b.get("text").and_then(Value::as_str)))
            })
        })
        .unwrap_or("");
    let suffix = prompt_suffix(text);
    let mut prefix = format!(
        "x-anthropic-billing-header: cc_version={CAPTURED_CLAUDE_CODE_VERSION}.{suffix}; cc_entrypoint=sdk-cli;"
    );
    if !dispatch {
        return prefix;
    }
    let prompt_id = Uuid::new_v4();
    prefix.push_str(&format!(
        " cc_prompt_id={prompt_id}; cc_turn_origin=sdk; cc_prompt_index=0; cc_turn_index=1;"
    ));
    prefix
}

/// A short prompt/version marker, separate from the final-body CCH below.
/// Three hex digits cannot authenticate a binary or prove server acceptance.
fn prompt_suffix(text: &str) -> String {
    // The installed JS binary indexes UTF-16 code units, not Unicode scalars.
    let units: Vec<u16> = text.encode_utf16().collect();
    let sampled: Vec<u16> = PROMPT_SAMPLE_INDICES
        .iter()
        .map(|&i| units.get(i).copied().unwrap_or(u16::from(b'0')))
        .collect();
    let hash = Sha256::digest(
        format!(
            "{PROMPT_SALT}{}{CAPTURED_CLAUDE_CODE_VERSION}",
            String::from_utf16_lossy(&sampled)
        )
        .as_bytes(),
    );
    let suffix: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    suffix.chars().take(PROMPT_SUFFIX_HEX_LEN).collect()
}

// Captured CCH uses seeded xxHash64 truncated to 20 bits (five hex digits).
const CCH_SEED: u64 = 0x4D659218E32A3268;
const CCH_MASK: u64 = 0xfffff;

/// Recompute after account identity, prompts, tools and caching have been changed.
/// The input comes from our JSON serializer, so normalizing a Value preserves the
/// ordering and escaping used in the final outgoing JSON.
///
/// Prefer [`sign`] on the request Value before serialization: it avoids parsing
/// the body a second time. This byte-level form is kept for generic callers.
/// Unsigned bodies are returned without copying.
pub fn finalize(body: Bytes) -> Result<Bytes> {
    let mut value: Value = serde_json::from_slice(&body)?;
    if !sign(&mut value)? {
        return Ok(body);
    }
    // The original bytes are no longer needed; release them before re-serializing.
    let capacity = body.len() + 16;
    drop(body);
    let mut out = Vec::with_capacity(capacity);
    serde_json::to_writer(&mut out, &value)?;
    Ok(Bytes::from(out))
}

/// Only Messages inference bodies carry the CCH; count_tokens and others do not.
pub fn applies_to(url: &reqwest::Url) -> bool {
    url.path() == "/v1/messages"
}

/// Write the final-body CCH into `system[0].text` in place. Returns false, leaving
/// the body untouched, when it has no billing marker to sign. The checksum covers
/// exactly what `serde_json` will serialize, so sign after every other change.
///
/// Memory matters here: bodies can be many megabytes and every inference request
/// passes through. The checksum is streamed straight into the hasher through a
/// normalizing view, without cloning the body or buffering serialized bytes.
pub fn sign(value: &mut Value) -> Result<bool> {
    let Some(text) = value.pointer("/system/0/text").and_then(Value::as_str) else {
        return Ok(false);
    };
    if !text.starts_with("x-anthropic-billing-header: ") {
        return Ok(false);
    }
    let Some(entrypoint) = text.find("cc_entrypoint=") else {
        return Ok(false);
    };
    let Some(end) = text.get(entrypoint..).and_then(|s| s.find(';')) else {
        return Ok(false);
    };
    let mut billing = text.to_owned();
    let offset = if let Some(start) = billing.find("; cch=") {
        let digits = start + "; cch=".len();
        let Some(end) = billing.get(digits..).and_then(|s| s.find(';')) else {
            return Ok(false);
        };
        billing.replace_range(digits..digits + end, "00000");
        digits
    } else {
        let insert = entrypoint + end + 1;
        billing.insert_str(insert, " cch=00000;");
        insert + " cch=".len()
    };
    let slot = value
        .pointer_mut("/system/0/text")
        .context("Missing billing block")?;
    *slot = Value::String(billing);
    let mut hasher = HashWriter(Xxh64::new(CCH_SEED));
    serde_json::to_writer(
        std::io::BufWriter::with_capacity(8 * 1024, &mut hasher),
        &Normalized(value),
    )?;
    let checksum = format!("{:05x}", hasher.0.digest() & CCH_MASK);
    let slot = value
        .pointer_mut("/system/0/text")
        .context("Missing billing block")?;
    if let Value::String(billing) = slot {
        billing.replace_range(offset..offset + 5, &checksum);
    }
    Ok(true)
}

struct HashWriter(Xxh64);
impl std::io::Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// Mirror the captured client's recursive normalization. Dispatch model/token
// fields are excluded, while identity, prompts and tools remain checksummed.
// Do not sort object keys: serde_json/preserve_order retains serialization order.
// Serializes exactly like `serde_json::to_vec` of a normalized clone would.
struct Normalized<'a>(&'a Value);

fn excluded(key: &str) -> bool {
    matches!(key, "max_tokens" | "fallbacks" | "fallback_credit_token")
}

impl Serialize for Normalized<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(object) => {
                let len = object.keys().filter(|key| !excluded(key)).count();
                let mut map = serializer.serialize_map(Some(len))?;
                for (key, value) in object.iter().filter(|(key, _)| !excluded(key)) {
                    if key == "model" && value.is_string() {
                        map.serialize_entry(key, "")?;
                    } else {
                        map.serialize_entry(key, &Normalized(value))?;
                    }
                }
                map.end()
            }
            Value::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(&Normalized(item))?;
                }
                seq.end()
            }
            other => other.serialize(serializer),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prompt_marker_preserves_utf16_sampling_and_counting_envelope() {
        // Fixed vectors include a surrogate at a sampled position. These were
        // independently calculated using UTF-16LE sampling and SHA-256.
        assert_eq!(prompt_suffix(""), "996");
        assert_eq!(prompt_suffix("hi"), "996");
        assert_eq!(prompt_suffix("abcd😀efghijklmnopqrstu"), "23f");
        let body = json!({"messages":[
            {"role":"assistant","content":"ignored"},
            {"role":"user","content":[{"type":"image"},{"type":"text","text":"Reply exactly OK."}]}
        ]});
        assert_eq!(
            prefix(&body, false),
            "x-anthropic-billing-header: cc_version=2.1.351.c6c; cc_entrypoint=sdk-cli;"
        );
        // Header literals must stay aligned with the version used in the hash.
        assert!(crate::constants::INFERENCE_USER_AGENT.contains(CAPTURED_CLAUDE_CODE_VERSION));
        assert!(crate::constants::USER_AGENT.ends_with(CAPTURED_CLAUDE_CODE_VERSION));
    }

    #[test]
    fn billing_marker_matches_captured_prompt_and_changes_with_prompt() {
        let body = json!({"messages":[{"role":"user","content":"Reply exactly OK."}]});
        let billing = prefix(&body, true);
        assert!(billing.starts_with("x-anthropic-billing-header: cc_version=2.1.351.c6c; cc_entrypoint=sdk-cli; cc_prompt_id="));
        assert!(billing.ends_with("; cc_turn_origin=sdk; cc_prompt_index=0; cc_turn_index=1;"));
        assert_ne!(
            billing.split("; cc_prompt_id=").next(),
            prefix(
                &json!({"messages":[{"role":"user","content":"A different first prompt changes sampled characters."}]}), true
            ).split("; cc_prompt_id=").next()
        );
    }

    fn checksum(body: &Value) -> String {
        let out: Value =
            serde_json::from_slice(&finalize(serde_json::to_vec(body).unwrap().into()).unwrap())
                .unwrap();
        out["system"][0]["text"]
            .as_str()
            .unwrap()
            .split("cch=")
            .nth(1)
            .unwrap()
            .get(..5)
            .unwrap()
            .to_owned()
    }

    #[test]
    fn matches_current_macos_capture() {
        let capture: Value =
            serde_json::from_str(include_str!("../routes/fixtures/claude-2.1.351-macos.json"))
                .unwrap();
        let mut body = capture["body"].clone();
        sign(&mut body).unwrap();
        assert_eq!(body, capture["body"]);
    }

    #[test]
    fn matches_native_macos_capture() {
        let body: Value = serde_json::from_str(include_str!(
            "../fixtures/claude-2.1.326-macos-x64-cch.json"
        ))
        .unwrap();
        let actual: Value =
            serde_json::from_slice(&finalize(serde_json::to_vec(&body).unwrap().into()).unwrap())
                .unwrap();
        assert_eq!(actual, body);
    }

    #[test]
    fn hashes_identity_and_content_but_excludes_dispatch_fields() {
        let mut body = serde_json::json!({
            "model": "claude-sonnet-4-6", "max_tokens": 100,
            "system": [{"type": "text", "text": "x-anthropic-billing-header: cc_version=2.1.351.c6c; cc_entrypoint=sdk-cli;"}],
            "metadata": {"user_id": "original"},
            "messages": [{"role": "user", "content": "hello 世界 🦀"}]
        });
        let initial = checksum(&body);
        body["model"] = "other-model".into();
        body["max_tokens"] = 200.into();
        body["fallbacks"] = serde_json::json!(["other-model"]);
        body["fallback_credit_token"] = "dispatch-only".into();
        assert_eq!(checksum(&body), initial);
        body["metadata"]["user_id"] = "proxy-owner".into();
        assert_ne!(checksum(&body), initial);
        let identity = checksum(&body);
        body["messages"][0]["content"] = "changed".into();
        assert_ne!(checksum(&body), identity);
        let once = finalize(serde_json::to_vec(&body).unwrap().into()).unwrap();
        assert_eq!(finalize(once.clone()).unwrap(), once);
    }

    #[test]
    fn signing_the_value_matches_finalizing_its_bytes() {
        let mut body: Value = serde_json::from_str(include_str!(
            "../fixtures/claude-2.1.326-macos-x64-cch.json"
        ))
        .unwrap();
        body["messages"][0]["content"] = json!("changed so the stored CCH is stale");
        let finalized = finalize(serde_json::to_vec(&body).unwrap().into()).unwrap();
        assert!(sign(&mut body).unwrap());
        assert_eq!(serde_json::to_vec(&body).unwrap(), finalized);
        let mut unsigned = json!({"messages": []});
        assert!(!sign(&mut unsigned).unwrap());
        assert_eq!(unsigned, json!({"messages": []}));
    }

    #[test]
    fn leaves_unsigned_payloads_and_lookalike_user_text_alone() {
        let body =
            Bytes::from_static(br#"{ "messages": [{"role":"user","content":"cch=12345;"}] }"#);
        let out = finalize(body.clone()).unwrap();
        assert_eq!(out, body);
        // Unsigned bodies are passed through without copying.
        assert_eq!(out.as_ptr(), body.as_ptr());
    }

    /// The reference normalization the streaming view must reproduce byte-for-byte.
    fn normalize(value: &mut Value) {
        match value {
            Value::Object(object) => {
                object.retain(|key, _| !excluded(key));
                for (key, value) in object {
                    if key == "model" && value.is_string() {
                        *value = Value::String(String::new());
                    } else {
                        normalize(value);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(normalize),
            _ => {}
        }
    }

    #[test]
    fn streaming_normalization_matches_cloned_reference() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../fixtures/claude-2.1.326-macos-x64-cch.json"
        ))
        .unwrap();
        let synthetic = json!({
            "model": "m", "max_tokens": 1, "fallbacks": ["x"], "fallback_credit_token": "t",
            "nested": [{"model": "inner", "max_tokens": 5, "keep": [1, 2.5, -3e300, null, true]},
                       {"model": {"not": "a string"}}, "esc\"ape\u{1}\u{7f} 🦀", []],
            "empty": {}
        });
        for value in [fixture, synthetic] {
            let mut reference = value.clone();
            normalize(&mut reference);
            let expected = serde_json::to_vec(&reference).unwrap();
            assert_eq!(serde_json::to_vec(&Normalized(&value)).unwrap(), expected);
            let mut hasher = HashWriter(Xxh64::new(CCH_SEED));
            serde_json::to_writer(
                std::io::BufWriter::with_capacity(7, &mut hasher),
                &Normalized(&value),
            )
            .unwrap();
            assert_eq!(
                hasher.0.digest(),
                xxhash_rust::xxh64::xxh64(&expected, CCH_SEED)
            );
        }
    }
}
