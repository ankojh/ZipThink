//! What captured content may keep. Everything not listed here is dropped, then
//! credential-shaped text is removed from what remains. Pattern matching cannot
//! find every secret: a password written as ordinary prose stays.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use zeroize::Zeroizing;

/// Recorded with each item. Change it when the rules change.
pub(crate) const RULE: &str = "zipthink.redact.2";
const REDACTED: &str = "[redacted]";

/// The only object keys kept from a body, its messages and its blocks.
const ALLOWED: &[&str] = &[
    "model",
    "stream",
    "max_output_tokens",
    "max_completion_tokens",
    "max_tokens",
    "status",
    "instructions",
    "messages",
    "input",
    "output",
    "choices",
    "message",
    "role",
    "type",
    "content",
    "text",
    "refusal",
    "id",
    "name",
    "tool_call_id",
    "call_id",
    "tool_calls",
    "function",
    "arguments",
];

static PATTERNS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(-----END [A-Z ]*PRIVATE KEY-----|\z)",
            REDACTED,
        ),
        (
            r#"(?i)\b(authorization|cookie|set-cookie|x-api-key)["']?\s*:[^\r\n]*"#,
            "$1: [redacted]",
        ),
        (
            r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]{8,}",
            "$1 [redacted]",
        ),
        (
            r"\b(sk-[A-Za-z0-9_-]{8,}|[sr]k_(live|test)_[A-Za-z0-9]{8,}|gh[pousr]_[A-Za-z0-9]{16,}|github_pat_[A-Za-z0-9_]{20,}|xox[abprs]-[A-Za-z0-9-]{8,}|(AKIA|ASIA)[A-Z0-9]{16}|AIza[A-Za-z0-9_-]{30,}|eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+|glpat-[A-Za-z0-9_-]{16,}|npm_[A-Za-z0-9]{30,})",
            REDACTED,
        ),
        (
            r#"(?i)((?:password|passwd|secret|token|api[_-]?key|access[_-]?key)[A-Za-z0-9_-]*["']?\s*[:=]\s*["']?)[^\s"',;&}\[]{4,}"#,
            "${1}[redacted]",
        ),
        (r"://[^/\s:@]*:[^/\s@]+@", "://[redacted]@"),
    ]
    .into_iter()
    .map(|(pattern, with)| (Regex::new(pattern).expect("a constant pattern"), with))
    .collect()
});

/// The redacted form of a JSON object body, or `None` if it is not one.
/// `secrets` are exact values that must never be kept.
pub(crate) fn redact(body: &[u8], secrets: &[String]) -> Option<Vec<u8>> {
    let body: Map<String, Value> = serde_json::from_slice(body).ok()?;
    serde_json::to_vec(&listed(Value::Object(body), secrets)).ok()
}

/// Keeps the allowed keys of every object.
fn listed(value: Value, secrets: &[String]) -> Value {
    match value {
        Value::String(text) => Value::String(scrub(text, secrets)),
        Value::Array(items) => items.into_iter().map(|v| listed(v, secrets)).collect(),
        Value::Object(object) => {
            let custom = object.get("type").and_then(Value::as_str) == Some("custom_tool_call");
            let kept = object
                .into_iter()
                .filter(|(key, _)| ALLOWED.contains(&key.as_str()))
                .map(|(key, value)| {
                    let value = match value {
                        // A custom tool may take JSON text too.
                        Value::String(text) if key == "arguments" || (custom && key == "input") => {
                            encoded(text, secrets)
                        }
                        value => listed(value, secrets),
                    };
                    (key, value)
                });
            Value::Object(kept.collect())
        }
        other => other,
    }
}

/// Tool arguments sent as JSON text.
fn encoded(text: String, secrets: &[String]) -> Value {
    match serde_json::from_str(&text) {
        Ok(value @ (Value::Object(_) | Value::Array(_))) => {
            arguments(value, secrets).to_string().into()
        }
        _ => scrub(text, secrets).into(),
    }
}

/// Tool arguments have any shape: keys are kept unless they name a header or
/// hold a credential.
fn arguments(value: Value, secrets: &[String]) -> Value {
    match value {
        Value::String(text) => Value::String(scrub(text, secrets)),
        Value::Array(items) => items.into_iter().map(|v| arguments(v, secrets)).collect(),
        Value::Object(object) => {
            let mut kept = Map::new();
            for (key, value) in object {
                let name = key.to_ascii_lowercase().replace(['-', '_'], "");
                if name.ends_with("headers") {
                    continue;
                }
                let credential = [
                    "password",
                    "passwd",
                    "secret",
                    "token",
                    "apikey",
                    "accesskey",
                    "privatekey",
                    "authorization",
                    "cookie",
                    "credential",
                ]
                .iter()
                .any(|word| name.contains(word));
                let value = if credential {
                    REDACTED.into()
                } else {
                    arguments(value, secrets)
                };
                kept.insert(scrub(key, secrets), value);
            }
            Value::Object(kept)
        }
        other => other,
    }
}

/// Whether any rule would remove something from `text`, read as plain text or,
/// if it is JSON, as tool arguments.
pub(crate) fn would_redact(text: &str, secrets: &[String]) -> bool {
    let kept = Zeroizing::new(scrub(text.to_owned(), secrets));
    let json = serde_json::from_str::<Value>(text);
    *kept != text || json.is_ok_and(|value| arguments(value.clone(), secrets) != value)
}

fn scrub(mut text: String, secrets: &[String]) -> String {
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        text = text.replace(secret.as_str(), REDACTED);
    }
    for (pattern, with) in PATTERNS.iter() {
        text = pattern.replace_all(&text, *with).into_owned();
    }
    text
}
