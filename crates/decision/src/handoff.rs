//! Who gets which form of a validated decision, and the envelope an agent gets.
//!
//! A client opts in: it states its audience, asks for buffered delivery and,
//! for a record, names a handoff version it reads. Everything else, including
//! the default, keeps the native response with no wrapper. Nothing here reads
//! request headers.
//!
//! A reference in a [`HandoffV1`] is a scoped name, never a grant. It carries a
//! handle only if the recipient was authorized for that source and the handle
//! still resolves for it. Every other case looks the same.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize};
use zipthink_core::SourceHandle;

use crate::{
    client::{Audience, ClientContract, NativeReason, Negotiation, negotiate},
    types::{ActionClaim, Citation, Finding, Status, Task},
    validate::{Support, ValidatedDecision},
};

/// The version this crate writes.
pub const HANDOFF_VERSION: &str = "1";

/// When the client takes the response.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Delivery {
    /// As the provider streams it, so nothing can be checked first.
    #[default]
    Immediate,
    /// Only after the final check. The client asks for it.
    Buffered,
}

/// What a client asks of output delivery, from its own explicit choices.
#[derive(Debug, Clone, Copy)]
pub struct ClientOffer<'a> {
    /// Its schema, tool and profile-version limits. Its audience is not read.
    pub contract: &'a ClientContract,
    /// `human` or `agent`.
    pub audience: &'a str,
    /// The handoff versions it reads, such as `1`. Only an agent needs one.
    pub handoff_versions: &'a [&'a str],
    pub delivery: Delivery,
}

/// Why the client gets the native response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCause {
    /// The strategy for this audience is switched off.
    Disabled,
    /// The emergency switch was set before the changed request left.
    Bypass,
    ImmediateStream,
    UnknownAudience,
    /// An agent that named no handoff version this crate writes.
    UnsupportedVersion,
    /// A record was asked for and the server knows no recipient for it.
    NoRecipient,
    /// The client or request cannot take a decision at all.
    Contract(NativeReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Checked text for a person.
    Text(ClientContract),
    /// A [`HandoffV1`] for an agent.
    Record(ClientContract),
    Native(NativeCause),
}

fn supported(version: &str) -> bool {
    let minor = version.strip_prefix(HANDOFF_VERSION);
    minor.is_some_and(|rest| {
        rest.is_empty()
            || rest.strip_prefix('.').is_some_and(|minor| {
                (1..=4).contains(&minor.len()) && minor.bytes().all(|b| b.is_ascii_digit())
            })
    })
}

/// Which form of a decision for `task` this client may be given.
pub fn negotiate_handoff(task: Task, offer: &ClientOffer<'_>) -> Route {
    use NativeCause::{Contract, ImmediateStream, UnknownAudience, UnsupportedVersion};
    if offer.delivery != Delivery::Buffered {
        return Route::Native(ImmediateStream);
    }
    let audience = match offer.audience {
        "human" => Audience::Human,
        "agent" => Audience::Agent,
        _ => return Route::Native(UnknownAudience),
    };
    let contract = ClientContract {
        audience,
        ..offer.contract.clone()
    };
    if let Negotiation::NativeOnly(reason) = negotiate(task, &contract) {
        return Route::Native(Contract(reason));
    }
    match audience {
        Audience::Human => Route::Text(contract),
        Audience::Agent if offer.handoff_versions.iter().any(|v| supported(v)) => {
            Route::Record(contract)
        }
        Audience::Agent => Route::Native(UnsupportedVersion),
    }
}

/// Who an envelope was made for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientScope {
    pub audience: Audience,
    pub project: String,
    pub principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// A finding with what the checks established about it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub claim: String,
    pub evidence: Vec<Citation>,
    /// `uncertain` is neither shown nor refuted: never read it as verified.
    pub support: Support,
}

/// The decision's content, without the status and unknowns the envelope states
/// and without any handle.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffDecision {
    pub task: Task,
    pub findings: Vec<Claim>,
    pub exceptions: Vec<Claim>,
    pub recommendations: Vec<String>,
    pub actions_taken: Vec<ActionClaim>,
}

/// Where the content came from. It is derived: it is not the provider's
/// response, and the response's usage is not part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub derived: bool,
    pub decision_digest: String,
    pub profile_version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    Source,
    Artifact,
}

/// One thing the decision points at, and whether the recipient can read it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub kind: ReferenceKind,
    /// The alias the citations use, or `artifact-<n>`.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u32>,
    pub available: bool,
    /// Set only if `available`. The store checks every read again.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffV1 {
    pub version: String,
    pub decision: HandoffDecision,
    pub provenance: Provenance,
    pub recipient_scope: RecipientScope,
    pub availability: Vec<Reference>,
    pub status: Status,
    pub unknowns: Vec<String>,
}

impl fmt::Debug for HandoffV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HandoffV1({:?}, <content redacted>)", self.status)
    }
}

/// Why bytes are not an envelope. It holds no content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffError {
    UnsupportedVersion,
    /// Also an audience this version does not know.
    Malformed,
}

impl fmt::Display for HandoffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedVersion => "unsupported_version",
            Self::Malformed => "malformed",
        })
    }
}

impl std::error::Error for HandoffError {}

impl HandoffV1 {
    /// The envelope of `decision`. `granted` names the sources the server
    /// authorized for this recipient; `live` holds the handles that resolve for
    /// it now, past the originating run. A source needs both. An artifact ends
    /// with its run, so it is never available.
    pub fn new(
        decision: &ValidatedDecision,
        recipient_scope: RecipientScope,
        granted: &BTreeSet<String>,
        live: &BTreeMap<String, SourceHandle>,
    ) -> Self {
        let claim = |(finding, support): (&Finding, Support)| Claim {
            claim: finding.claim.clone(),
            evidence: finding.evidence.clone(),
            support,
        };
        let sources = decision.revisions().iter().map(|(alias, &revision)| {
            let handle = live.get(alias).filter(|_| granted.contains(alias));
            Reference {
                kind: ReferenceKind::Source,
                name: alias.clone(),
                revision: Some(revision),
                available: handle.is_some(),
                handle: handle.map(|h| h.as_str().to_owned()),
            }
        });
        let artifacts = (1..=decision.artifacts().len()).map(|n| Reference {
            kind: ReferenceKind::Artifact,
            name: format!("artifact-{n}"),
            revision: None,
            available: false,
            handle: None,
        });
        Self {
            version: HANDOFF_VERSION.into(),
            decision: HandoffDecision {
                task: decision.task(),
                findings: decision.findings().map(claim).collect(),
                exceptions: decision.exceptions().map(claim).collect(),
                recommendations: decision.recommendations().to_vec(),
                actions_taken: decision.actions_taken().to_vec(),
            },
            provenance: Provenance {
                derived: true,
                decision_digest: decision.digest(),
                profile_version: decision.profile().version,
            },
            recipient_scope,
            availability: sources.chain(artifacts).collect(),
            status: decision.status(),
            unknowns: decision.unknowns().to_vec(),
        }
    }

    /// Reads an envelope of a supported major version.
    pub fn parse(bytes: &[u8]) -> Result<Self, HandoffError> {
        #[derive(Deserialize)]
        struct Versioned {
            version: String,
        }
        let found: Versioned =
            serde_json::from_slice(bytes).map_err(|_| HandoffError::Malformed)?;
        if !supported(&found.version) {
            return Err(HandoffError::UnsupportedVersion);
        }
        serde_json::from_slice(bytes).map_err(|_| HandoffError::Malformed)
    }
}
