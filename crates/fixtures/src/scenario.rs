//! The scenario file format. Every value in it is synthetic.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use hyper::header::{HeaderName, HeaderValue};
use serde::Deserialize;
use zipthink_core::Usage;

/// The file format this build reads. A broken scenario is replaced under a new
/// version directory; the previous set stays.
pub const SCENARIO_VERSION: u32 = 1;

/// Ordered expected dispatches. One step answers one dispatch.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub version: u32,
    /// The case name used in failures.
    pub name: String,
    /// Start over after the last step, for a mock that keeps serving.
    #[serde(default)]
    pub repeat: bool,
    pub steps: Vec<Step>,
}

/// One expected request and its outcome: exactly one of `response` or `fault`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub id: String,
    /// A required step that is never dispatched fails the finish check. An
    /// optional one is skipped when the next request does not match it.
    #[serde(default = "yes")]
    pub required: bool,
    pub method: String,
    pub path: String,
    /// Expected body. Omit to accept any body.
    #[serde(default)]
    pub body: Option<BodyMatch>,
    /// Wait before the status line, or before the fault.
    #[serde(default)]
    pub delay_ms: i64,
    #[serde(default)]
    pub response: Option<Response>,
    #[serde(default)]
    pub fault: Option<Fault>,
    /// Counters the provider reports when the response completes. Omitted is
    /// unknown, which is not the same as measured zero.
    #[serde(default)]
    pub usage: Usage,
    /// Whether this dispatch may be billed. Assumed unless said otherwise.
    #[serde(default = "yes")]
    pub possible_charge: bool,
}

/// How the request body must look.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyMatch {
    /// These bytes exactly.
    Exact(String),
    /// Equal JSON, whatever the spacing and key order.
    Json(serde_json::Value),
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    #[serde(default = "ok_status")]
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub chunks: Vec<Chunk>,
    /// Drop the connection after this many chunks, without ending the body.
    #[serde(default)]
    pub disconnect_at: Option<usize>,
}

/// One piece of a response body. Give `text`, or `hex` for bytes that are not
/// valid UTF-8 on their own. Repeat a chunk to send a duplicate event.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chunk {
    /// Wait before this chunk.
    #[serde(default)]
    pub delay_ms: i64,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub hex: Option<String>,
}

impl Chunk {
    /// The bytes, or `None` unless exactly one valid encoding is given.
    pub(crate) fn bytes(&self) -> Option<Vec<u8>> {
        match (&self.text, &self.hex) {
            (Some(text), None) => Some(text.clone().into_bytes()),
            (None, Some(hex))
                if hex.len() % 2 == 0 && hex.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
                    .collect()
            }
            _ => None,
        }
    }
}

/// A dispatch that never gets a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fault {
    /// No answer until the caller gives up.
    Stall,
    /// The request arrived, then the connection closed.
    ConnectionLoss,
}

// Bodies stay out of logs even though they are synthetic.
impl fmt::Debug for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Step")
            .field("id", &self.id)
            .field("required", &self.required)
            .finish_non_exhaustive()
    }
}

fn yes() -> bool {
    true
}

fn ok_status() -> u16 {
    200
}

/// Why a scenario was rejected. It names the case and step, never their content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioError {
    pub case: Option<String>,
    pub step: Option<String>,
    pub reason: &'static str,
}

impl fmt::Display for ScenarioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid scenario")?;
        if let Some(case) = &self.case {
            write!(f, " {case}")?;
        }
        if let Some(step) = &self.step {
            write!(f, " step {step}")?;
        }
        write!(f, ": {}", self.reason)
    }
}

impl std::error::Error for ScenarioError {}

fn is_name(value: &str) -> bool {
    (1..=48).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

/// Every file under `fixtures/provider/v1/` that is a scenario, compiled in.
const BUILTIN: &[(&str, &str)] = &[
    (
        "mock-success",
        include_str!("../../../fixtures/provider/v1/mock-success.json"),
    ),
    (
        "split-utf8-stream",
        include_str!("../../../fixtures/provider/v1/split-utf8-stream.json"),
    ),
];

impl Scenario {
    /// The names [`builtin`](Self::builtin) accepts.
    pub fn builtin_names() -> impl Iterator<Item = &'static str> {
        BUILTIN.iter().map(|(name, _)| *name)
    }

    /// A committed scenario, available from any directory.
    pub fn builtin(name: &str) -> Option<Result<Self, ScenarioError>> {
        BUILTIN
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, json)| Self::from_json(json.as_bytes()))
    }

    /// Parses and validates a scenario file.
    pub fn from_json(json: &[u8]) -> Result<Self, ScenarioError> {
        let scenario: Self = serde_json::from_slice(json).map_err(|_| ScenarioError {
            case: None,
            step: None,
            reason: "malformed",
        })?;
        scenario.validate()?;
        Ok(scenario)
    }

    pub fn validate(&self) -> Result<(), ScenarioError> {
        let fail = |step: Option<&str>, reason| {
            Err(ScenarioError {
                case: is_name(&self.name).then(|| self.name.clone()),
                step: step.map(str::to_owned),
                reason,
            })
        };
        if self.version != SCENARIO_VERSION {
            return fail(None, "unsupported_version");
        }
        if !is_name(&self.name) {
            return fail(None, "invalid_name");
        }
        let mut ids = BTreeSet::new();
        for step in &self.steps {
            if !is_name(&step.id) {
                return fail(None, "invalid_step_id");
            }
            if !ids.insert(&step.id) {
                return fail(Some(&step.id), "duplicate_step_id");
            }
            if let Err(reason) = step.check() {
                return fail(Some(&step.id), reason);
            }
        }
        Ok(())
    }
}

impl Step {
    fn check(&self) -> Result<(), &'static str> {
        if self.method.is_empty() || !self.path.starts_with('/') {
            return Err("invalid_route");
        }
        let chunks = self.response.iter().flat_map(|r| &r.chunks);
        if self.delay_ms < 0 || chunks.clone().any(|c| c.delay_ms < 0) {
            return Err("negative_delay");
        }
        match (&self.response, self.fault) {
            (Some(_), Some(_)) => return Err("both_response_and_fault"),
            (None, None) => return Err("no_response_or_fault"),
            (None, Some(_)) if self.usage != Usage::default() => {
                return Err("usage_without_response");
            }
            _ => {}
        }
        if chunks.into_iter().any(|c| c.bytes().is_none()) {
            return Err("invalid_chunk");
        }
        let Some(response) = &self.response else {
            return Ok(());
        };
        if !(200..=599).contains(&response.status) {
            return Err("invalid_status");
        }
        if response
            .disconnect_at
            .is_some_and(|at| at > response.chunks.len())
        {
            return Err("invalid_disconnect");
        }
        let valid_header = |(name, value): (&String, &String)| {
            HeaderName::from_bytes(name.as_bytes()).is_ok_and(|name| {
                !["connection", "content-length", "transfer-encoding"].contains(&name.as_str())
            }) && HeaderValue::from_str(value).is_ok()
        };
        if !response.headers.iter().all(valid_header) {
            return Err("invalid_header");
        }
        Ok(())
    }
}
