//! Provider error classification and secret-safe message sanitization.
//!
//! Only `TurnFailureReason::ProviderError` forwards provider text, capped at
//! 300 characters and scrubbed of anything resembling a credential or token.

use serde_json::Value;

use crate::{TurnError, TurnFailureReason};

const MAX_PROVIDER_MESSAGE_CHARS: usize = 300;
const REDACTED: &str = "[redacted]";

/// Classifies a provider failure from optional structured `codexErrorInfo` and
/// raw provider text. Never logs or echoes raw text except via
/// [`sanitize_provider_message`] for `ProviderError`.
pub(crate) fn classify_provider_error(raw: &str, codex_error_info: Option<&Value>) -> TurnError {
    if let Some(info) = codex_error_info {
        let code = info.as_str().or_else(|| {
            info.as_object()
                .and_then(|map| map.keys().next())
                .map(String::as_str)
        });
        match code {
            Some(
                "usageLimitExceeded"
                | "rateLimitExceeded"
                | "sessionBudgetExceeded"
                | "apiKeySpendLimitExceeded"
                | "projectSpendLimitExceeded"
                | "organizationSpendLimitExceeded"
                | "gatewaySpendLimitExceeded",
            ) => return TurnError::from_reason(TurnFailureReason::UsageLimit),
            Some("modelNotFound") => {
                return TurnError::from_reason(TurnFailureReason::ModelUnavailable);
            }
            Some("unauthorized") => {
                return TurnError::from_reason(TurnFailureReason::NotConnected);
            }
            _ => {}
        }
    }

    let lower = raw.to_ascii_lowercase();
    if [
        "not logged in",
        "please run /login",
        "login required",
        "auth required",
        "authentication required",
        "unauthenticated",
        "unauthorized",
        "sign in",
        "invalid api key",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return TurnError::from_reason(TurnFailureReason::NotConnected);
    }

    if [
        "usage limit",
        "rate limit",
        "limit reached",
        "too many requests",
        "quota",
        "spend limit",
        "credit balance",
        "insufficient credits",
        "status 429",
        "http 429",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return TurnError::from_reason(TurnFailureReason::UsageLimit);
    }

    if [
        "model not found",
        "model_not_found",
        "unknown model",
        "invalid model",
        "unavailable model",
        "model is not available",
        "model unavailable",
        "does not exist",
        "not supported for this account",
        "not available for your",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || (lower.contains("model") && lower.contains("not available"))
    {
        return TurnError::from_reason(TurnFailureReason::ModelUnavailable);
    }

    if ["timed out", "timeout", "deadline exceeded"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return TurnError::from_reason(TurnFailureReason::TimedOut);
    }

    TurnError {
        reason: TurnFailureReason::ProviderError,
        message: sanitize_provider_message(raw),
    }
}

/// Strips token-like substrings, collapses whitespace, and cuts to at most 300
/// Unicode scalar values.
pub fn sanitize_provider_message(raw: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut redact_next = false;

    for token in raw.split_whitespace() {
        if redact_next {
            parts.push(REDACTED.to_owned());
            redact_next = false;
            continue;
        }
        let lower = token.to_ascii_lowercase();
        if lower == "bearer" || lower == "basic" {
            parts.push(token.to_owned());
            redact_next = true;
            continue;
        }
        parts.push(scrub_word(token));
    }

    let joined = parts.join(" ");
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        return TurnFailureReason::ProviderError.message().to_owned();
    }
    let mut chars = trimmed.chars();
    let truncated: String = chars.by_ref().take(MAX_PROVIDER_MESSAGE_CHARS).collect();
    if chars.next().is_some() && MAX_PROVIDER_MESSAGE_CHARS >= 1 {
        let mut out: String = truncated
            .chars()
            .take(MAX_PROVIDER_MESSAGE_CHARS - 1)
            .collect();
        out.push('…');
        out
    } else {
        truncated
    }
}

fn scrub_word(word: &str) -> String {
    // Keep simple trailing punctuation outside the check.
    let stripped_end = word.trim_end_matches([',', '.', ';', ':', ')', ']', '"', '\'']);
    let suffix = &word[stripped_end.len()..];
    let stripped_start = stripped_end.trim_start_matches(['(', '[', '"', '\'']);
    let prefix = &stripped_end[..stripped_end.len() - stripped_start.len()];

    if looks_like_url_with_secret(stripped_start) {
        return format!("{prefix}{REDACTED}{suffix}");
    }
    if let Some((key, val)) = stripped_start.split_once('=') {
        let kl = key.to_ascii_lowercase();
        if kl.ends_with("token")
            || kl.ends_with("key")
            || kl.ends_with("secret")
            || kl.ends_with("code")
            || kl.ends_with("auth")
            || kl.ends_with("sig")
            || kl.ends_with("password")
            || looks_like_token(val)
        {
            return format!("{prefix}{key}={REDACTED}{suffix}");
        }
    }
    if looks_like_token(stripped_start) {
        return format!("{prefix}{REDACTED}{suffix}");
    }
    word.to_owned()
}

fn looks_like_url_with_secret(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && ["token=", "key=", "secret=", "code=", "sig=", "password="]
            .iter()
            .any(|p| lower.contains(p))
}

fn looks_like_token(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if [
        "sk-", "pk-", "rk-", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "xoxb-", "xoxp-", "xoxa-",
        "xoxr-", "ya29.", "eyj", "akia", "asia", "aiza",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
        && s.len() >= 10
    {
        return true;
    }

    if s.len() < 20 {
        return false;
    }
    let is_token_char =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '~' | '+' | '/' | '=');
    if !s.chars().all(is_token_char) {
        return false;
    }
    let has_upper = s.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = s.chars().any(|c| c.is_ascii_lowercase());
    let has_digit = s.chars().any(|c| c.is_ascii_digit());
    let classes = u8::from(has_upper) + u8::from(has_lower) + u8::from(has_digit);
    (s.len() >= 20 && classes >= 2 && has_digit) || s.len() >= 32
}
