//! Whether a client can take a decision at all, settled before dispatch.
//! Anything a client's contract might forbid, or that is not known, means the
//! native request and reply are left alone.

use serde::{Deserialize, Serialize};
use zipthink_core::capability::{Feature, NativeFeatures};

use crate::{
    profiles::{Profile, profiles},
    types::Task,
};

/// Whether a client's contract has a property.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Asked {
    No,
    Yes,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    #[default]
    Human,
    Agent,
}

/// What a client asked for. The default knows nothing and so stays native.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientContract {
    /// The reply must match the client's own schema.
    pub strict_schema: Asked,
    /// The reply must be JSON of the client's own shape.
    pub json_only: Asked,
    /// The client runs or applies the reply as it is.
    pub executable_output: Asked,
    pub tools: Asked,
    /// Major profile versions the client opted into.
    pub versions: Vec<u32>,
    pub audience: Audience,
}

impl ClientContract {
    /// Adds what the native request shows about tools and reply formats. A
    /// `Yes` is never withdrawn, and an unrecognized request shows nothing.
    /// Nothing in a request shows whether the reply is executed.
    pub fn with_request(mut self, request: &NativeFeatures) -> Self {
        let features = request.features();
        let observe = |asked: &mut Asked, any: &[Feature]| {
            *asked = match features {
                _ if *asked == Asked::Yes => Asked::Yes,
                Some(found) if any.iter().any(|f| found.contains(f)) => Asked::Yes,
                Some(_) => Asked::No,
                None => Asked::Unknown,
            };
        };
        use Feature::{JsonObject, JsonSchema, ToolChoice, ToolResult, ToolUse, Tools};
        observe(&mut self.strict_schema, &[JsonSchema]);
        observe(&mut self.json_only, &[JsonObject]);
        observe(&mut self.tools, &[Tools, ToolChoice, ToolUse, ToolResult]);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NativeReason {
    StrictSchema,
    JsonOnly,
    ExecutableOutput,
    Tools,
    /// Something about the client's contract is not known.
    UnknownContract,
    /// No profile version both sides know.
    UnsupportedVersion,
    /// Adding to `instructions` would change a prefix the request asks to cache.
    CachedPrefix,
    /// The request cannot take an instruction safely.
    UnsupportedRequest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Negotiation {
    Decision {
        profile: &'static Profile,
        audience: Audience,
    },
    NativeOnly(NativeReason),
}

/// The newest profile of `task` that the client accepts, unless its contract
/// keeps the reply native.
pub fn negotiate(task: Task, client: &ClientContract) -> Negotiation {
    let asked = [
        (client.strict_schema, NativeReason::StrictSchema),
        (client.json_only, NativeReason::JsonOnly),
        (client.executable_output, NativeReason::ExecutableOutput),
        (client.tools, NativeReason::Tools),
    ];
    if let Some(&(_, reason)) = asked.iter().find(|(asked, _)| *asked == Asked::Yes) {
        return Negotiation::NativeOnly(reason);
    }
    if asked.iter().any(|(asked, _)| *asked == Asked::Unknown) {
        return Negotiation::NativeOnly(NativeReason::UnknownContract);
    }
    profiles()
        .iter()
        .filter(|p| p.task == task && client.versions.contains(&p.version))
        .max_by_key(|p| p.version)
        .map_or(
            Negotiation::NativeOnly(NativeReason::UnsupportedVersion),
            |profile| Negotiation::Decision {
                profile,
                audience: client.audience,
            },
        )
}
