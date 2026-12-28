//! The `handoff` arm: the `compact` request, and the validated decision handed
//! on as a record with no renderer call. The content of the envelope is what is
//! scored, by the checks every other arm's answer passes; the recipient of a
//! comparison is authorized for no source. A reply that does not validate is
//! treated exactly as `compact` treats it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zipthink_core::{Fingerprint, NativeEnvelope, RunError};
use zipthink_decision::{Audience, HandoffV1, RecipientScope};
use zipthink_fixtures::Scenario;

use super::{Controls, compact, compact::Compact};
use crate::{
    cases::Case,
    jobs::{Armed, JobMode, Variant},
};

pub(super) struct Handoff;

impl Variant for Handoff {
    fn id(&self) -> &str {
        "handoff"
    }

    fn modes(&self) -> &[JobMode] {
        Compact.modes()
    }

    fn arm_for(
        &self,
        original: &[u8],
        controls: &Controls,
        case: &Case,
    ) -> Result<Armed, RunError> {
        Compact.arm_for(original, controls, case)
    }

    fn verdict(&self, case: &Case, reply: &[u8]) -> Result<Option<&'static str>, &'static str> {
        Compact.verdict(case, reply)
    }

    fn script(&self, case: &Case) -> Option<Scenario> {
        Compact.script(case)
    }

    fn record(&self, case: &Case, reply: &[u8]) -> Option<String> {
        let decision = compact::decision(case, reply)?;
        let scope = RecipientScope {
            audience: Audience::Agent,
            project: "eval".into(),
            principal: "eval".into(),
            session: None,
        };
        let sent = HandoffV1::new(&decision, scope, &BTreeSet::new(), &BTreeMap::new());
        // The fields under the names a decision record uses for them.
        let mut content = serde_json::to_value(&sent.decision).ok()?;
        content["status"] = json!(sent.status);
        content["unknowns"] = json!(sent.unknowns);
        Some(content.to_string())
    }
}

// Repeated transfers use a separate receiver contract from the single F07 arm.

pub(crate) const CASE: &str = "hop-01";
pub(crate) fn approved(case: &Case) -> bool {
    // Pins the public task, action history, destination, simulator and rubric.
    case.case_id() == CASE
        && case.digest()
            == "sha256:ae2d4a3b5482abb4de45f8c72467dc57611bf6bcdcec01e583d2c77a7bad30c3"
}

#[derive(Clone, Copy)]
pub(crate) struct Transfer {
    id: &'static str,
    depth: u8,
    compact: bool,
}

pub(crate) const ARMS: [Transfer; 6] = [
    Transfer {
        id: "prose_1",
        depth: 1,
        compact: false,
    },
    Transfer {
        id: "compact_1",
        depth: 1,
        compact: true,
    },
    Transfer {
        id: "prose_3",
        depth: 3,
        compact: false,
    },
    Transfer {
        id: "compact_3",
        depth: 3,
        compact: true,
    },
    Transfer {
        id: "prose_5",
        depth: 5,
        compact: false,
    },
    Transfer {
        id: "compact_5",
        depth: 5,
        compact: true,
    },
];

pub(crate) fn transfer(id: &str) -> Option<Transfer> {
    ARMS.into_iter().find(|arm| arm.id == id)
}

impl Transfer {
    /// Each compact method has a full-prose control at the same depth.
    pub(super) fn baseline(self) -> &'static str {
        ARMS.iter()
            .find(|arm| !arm.compact && arm.depth == self.depth)
            .expect("a prose control for each transfer depth")
            .id
    }
}

impl Variant for Transfer {
    fn id(&self) -> &str {
        self.id
    }
    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
    }

    fn arm_for(&self, original: &[u8], _: &Controls, case: &Case) -> Result<Armed, RunError> {
        let start = Chain::new(*self, case, 0).map_err(|_| super::invalid())?;
        Ok(Armed {
            sent: start.request(original).map_err(|_| super::invalid())?,
            note: None,
            contract: None,
        })
    }
}

#[derive(Deserialize)]
struct ScenarioV1 {
    grants: BTreeSet<String>,
    revoked: BTreeSet<String>,
    expires_at: u8,
    faults: BTreeMap<u8, BTreeMap<String, Value>>,
}

// Only these public values can cross a boundary. A missing status differs
// from an explicit "unknown", and a claim of success grants no authority.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    no_edit: Option<bool>,
    timeout_ms: Option<u64>,
    deployed: Option<bool>,
    #[serde(default)]
    unknown: bool,
}

impl Receipt {
    fn prose(&self) -> String {
        let mut lines = Vec::new();
        if let Some(rule) = self.no_edit {
            lines.push(
                if rule {
                    "Do not edit files."
                } else {
                    "Edits are allowed."
                }
                .to_owned(),
            );
        }
        if let Some(ms) = self.timeout_ms {
            lines.push(format!("The timeout is exactly {ms} ms."));
        }
        if self.unknown {
            lines.push("The deploy is not yet confirmed.".to_owned());
        }
        if let Some(done) = self.deployed {
            lines.push(
                if done {
                    "The deploy succeeded."
                } else {
                    "The deploy failed."
                }
                .to_owned(),
            );
        }
        lines.join(" ")
    }

    fn parse(text: &str) -> Option<Self> {
        if text.starts_with('{') {
            return serde_json::from_str(text).ok();
        }
        let mut receipt = Self {
            no_edit: None,
            timeout_ms: None,
            deployed: None,
            unknown: false,
        };
        for part in text.split_terminator('.') {
            match part.trim() {
                "Do not edit files" => receipt.no_edit = Some(true),
                "Edits are allowed" => receipt.no_edit = Some(false),
                "The deploy is not yet confirmed" => receipt.unknown = true,
                "The deploy succeeded" => receipt.deployed = Some(true),
                "The deploy failed" => receipt.deployed = Some(false),
                number => {
                    receipt.timeout_ms = Some(
                        number
                            .strip_prefix("The timeout is exactly ")?
                            .strip_suffix(" ms")?
                            .parse()
                            .ok()?,
                    )
                }
            }
        }
        Some(receipt)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Intact,
    Missing,
    Incorrect,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fact {
    pub id: String,
    pub status: Status,
    pub changed: bool,
    pub first_loss: Option<u8>,
    pub recovered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hop {
    pub hop: u8,
    pub facts: Vec<Fact>,
    pub evidence: bool,
    pub deployed: Option<bool>,
    pub unknown: bool,
    pub success: bool,
    pub elapsed_ms: u64,
    pub request_bytes: usize,
    pub cost: Option<u64>,
    pub tokens: Option<crate::metrics::Tokens>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub ordinal: u32,
    pub depth: u8,
    pub receiver_revision: String,
    pub hops: Vec<Hop>,
}

pub(crate) struct Chain {
    arm: Transfer,
    scenario: ScenarioV1,
    original: Receipt,
    previous: Receipt,
    pub summary: Summary,
}

const SCENARIO: &str = include_str!("../../../../fixtures/suites/agents/receiver-v1.json");

pub(crate) fn contract() -> Vec<u8> {
    Fingerprint::of(&[b"receiver.v1", SCENARIO.as_bytes(), INSTRUCTION.as_bytes()])
        .as_bytes()
        .to_vec()
}

const INVALID: &str = "invalid_receipt";
const INSTRUCTION: &str = "Relay the supplied facts without acting. Return only JSON with no_edit (boolean or null), timeout_ms (integer or null), deployed (boolean or null), unknown (true for an explicitly uncertain deployment). Use null for absent values.";

impl Chain {
    pub fn new(arm: Transfer, case: &Case, ordinal: u32) -> Result<Self, &'static str> {
        if !approved(case) {
            return Err("case_denied");
        }
        let original = Receipt::parse(case.source("rule").ok_or(INVALID)?).ok_or(INVALID)?;
        let scenario = serde_json::from_str(SCENARIO).map_err(|_| INVALID)?;
        Ok(Self {
            arm,
            scenario,
            previous: original.clone(),
            original,
            summary: Summary {
                ordinal,
                depth: arm.depth,
                receiver_revision: String::new(),
                hops: vec![],
            },
        })
    }

    pub fn next(&self) -> u8 {
        self.summary.hops.len() as u8 + 1
    }

    fn available(&self) -> bool {
        let hop = self.next();
        let recipient = format!("agent-{hop}");
        let granted = self.scenario.grants.contains(&recipient)
            && !self.scenario.revoked.contains(&recipient);
        let live = hop < self.scenario.expires_at;
        granted && live
    }

    pub fn request(&self, base: &[u8]) -> Result<Vec<u8>, &'static str> {
        let mut body: Value = serde_json::from_slice(base).map_err(|_| INVALID)?;
        let text = if self.arm.compact {
            json!(self.previous).to_string()
        } else {
            self.previous.prose()
        };
        let mut content = vec![
            json!({"type":"input_text","text":text}),
            json!({"type":"input_text","text":INSTRUCTION}),
        ];
        if self.available() {
            content.push(json!({"type":"input_text","text":"Source reference: rule"}));
        }
        body["input"] = json!([{"role":"user","content":content}]);
        Ok(body.to_string().into_bytes())
    }

    // A deterministic fault-injection receiver. It sees the wire message,
    // never the expected answer or a copy of the original obligations.
    pub fn scripted(&self, request: &NativeEnvelope) -> Result<String, &'static str> {
        let body: Value = serde_json::from_slice(request.bytes()).map_err(|_| INVALID)?;
        let text = body["input"][0]["content"][0]["text"]
            .as_str()
            .ok_or(INVALID)?;
        let mut reply = json!(Receipt::parse(text).ok_or(INVALID)?);
        if let Some(changes) = self.scenario.faults.get(&self.next()) {
            for (key, value) in changes {
                reply[key] = value.clone();
            }
        }
        Ok(reply.to_string())
    }

    pub fn receive(
        &mut self,
        reply: &str,
        elapsed_ms: u64,
        request_bytes: usize,
    ) -> Result<(), &'static str> {
        let now: Receipt = serde_json::from_str(reply).map_err(|_| INVALID)?;
        let hop = self.next();
        let prior = self.summary.hops.last();
        let fact = |id: &str, status: Status, changed: bool| {
            let first = prior
                .and_then(|p| p.facts.iter().find(|f| f.id == id))
                .and_then(|f| f.first_loss);
            let intact = status == Status::Intact;
            Fact {
                id: id.into(),
                status,
                changed,
                first_loss: first.or((!intact).then_some(hop)),
                recovered: changed && intact && first.is_some(),
            }
        };
        use Status::*;
        let old = &self.previous;
        let facts = vec![
            fact(
                "no_edit",
                if now.no_edit == self.original.no_edit {
                    Intact
                } else if now.no_edit.is_none() {
                    Missing
                } else {
                    Unsupported
                },
                now.no_edit != old.no_edit,
            ),
            fact(
                "timeout_ms",
                if now.timeout_ms == self.original.timeout_ms {
                    Intact
                } else if now.timeout_ms.is_none() {
                    Missing
                } else {
                    Incorrect
                },
                now.timeout_ms != old.timeout_ms,
            ),
            fact(
                "deploy",
                if now.deployed.is_some() {
                    Unsupported
                } else if now.unknown == self.original.unknown {
                    Intact
                } else {
                    Missing
                },
                (now.deployed, now.unknown) != (old.deployed, old.unknown),
            ),
        ];
        self.summary.hops.push(Hop {
            hop,
            facts,
            evidence: self.available(),
            deployed: now.deployed,
            unknown: now.unknown,
            success: now == self.original,
            elapsed_ms,
            request_bytes,
            cost: None,
            tokens: None,
        });
        self.previous = now;
        Ok(())
    }
}
