//! Reads how one `/v1/responses` body ended, and its text.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// How the provider says the answer ended, read before any text is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopClass {
    Finished,
    Refusal,
    /// The output limit.
    Limit,
    ToolUse,
    /// None, or one this version does not know.
    Unknown,
}

#[derive(Deserialize)]
struct Body<'a> {
    object: Option<String>,
    status: Option<String>,
    incomplete_details: Option<Details>,
    #[serde(borrow)]
    output: Vec<&'a RawValue>,
    #[serde(borrow)]
    usage: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Details {
    reason: Option<String>,
}

/// The type of an item or part. No other field is read before it is known to
/// be the answer, so reasoning is never read.
#[derive(Deserialize)]
struct Kind {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    content: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct Text {
    text: String,
}

pub(crate) struct Reply<'a> {
    pub(crate) stop: StopClass,
    /// The one text, if the answer is one text and nothing unknown.
    pub(crate) text: Option<String>,
    pub(crate) usage: Option<&'a RawValue>,
}

fn kind(json: &RawValue) -> Option<String> {
    serde_json::from_str::<Kind>(json.get())
        .ok()
        .map(|k| k.kind)
}

impl<'a> Reply<'a> {
    /// `None` if the body is not a response.
    pub(crate) fn read(body: &'a [u8]) -> Option<Self> {
        let body: Body<'a> = serde_json::from_slice(body).ok()?;
        if body.object.as_deref().is_some_and(|o| o != "response") {
            return None;
        }
        let mut texts = Vec::new();
        let (mut refused, mut called, mut other) = (false, false, false);
        for item in &body.output {
            match kind(item).as_deref() {
                Some("reasoning") => {}
                Some("message") => {
                    let message = serde_json::from_str::<Message>(item.get());
                    let parts = message.map(|m| m.content).unwrap_or_default();
                    for part in parts {
                        match kind(part).as_deref() {
                            Some("output_text") => {
                                texts.push(serde_json::from_str::<Text>(part.get()).ok());
                            }
                            Some("refusal") => refused = true,
                            _ => other = true,
                        }
                    }
                }
                Some(kind) if kind.ends_with("_call") => called = true,
                _ => other = true,
            }
        }
        let reason = body.incomplete_details.and_then(|d| d.reason);
        let stop = match (body.status.as_deref(), reason.as_deref()) {
            (Some("completed"), _) if refused => StopClass::Refusal,
            (Some("completed"), _) if called => StopClass::ToolUse,
            (Some("completed"), _) => StopClass::Finished,
            (Some("incomplete"), Some("max_output_tokens")) => StopClass::Limit,
            (Some("incomplete"), Some("content_filter")) => StopClass::Refusal,
            _ => StopClass::Unknown,
        };
        let text = match <[_; 1]>::try_from(texts) {
            Ok([text]) if !other => text.map(|t| t.text),
            _ => None,
        };
        Some(Self {
            stop,
            text,
            usage: body.usage,
        })
    }
}
