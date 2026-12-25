//! Local, reference-only event projection. No transport or content access.
mod live;
pub use live::{Bridge, Subscription};

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use zipthink_core::{
    AttemptId, DeliveryState, ErrorCode, Event, EventKind, InstallationConfig, ProjectId, RunId,
    Stage, Usage,
    events::{AttemptView, CostBasis, CostStatus},
    policy::{Alias, Usd},
};

pub type Error = &'static str;
const DENIED: Error = "export_not_granted";
const INVALID: Error = "invalid_cursor";

#[derive(Clone)]
pub struct Grant {
    project: ProjectId,
    name: Alias,
}

impl Grant {
    pub fn from_config(config: &InstallationConfig) -> Result<Self, Error> {
        Ok(Self {
            project: config.project.clone(),
            name: config.export_grant.clone().ok_or(DENIED)?,
        })
    }

    fn key(&self, run: &RunId) -> String {
        digest(&["zipthink.export.run.1", self.project.as_str(), run.as_str()])
    }

    fn cursor(&self, key: &str, seq: u64) -> String {
        let tag = digest(&[
            "zipthink.export.cursor.1",
            self.name.as_str(),
            key,
            &seq.to_string(),
        ]);
        format!("{seq}.{tag}")
    }

    fn position(&self, key: &str, after: Option<&str>) -> Result<u64, Error> {
        let Some(cursor) = after else { return Ok(0) };
        let (seq, _) = cursor.split_once('.').ok_or(INVALID)?;
        let seq = seq.parse().map_err(|_| INVALID)?;
        if self.cursor(key, seq) != cursor {
            return Err(INVALID);
        }
        Ok(seq)
    }

    /// Export one complete, ordered history snapshot. Process the prefix too,
    /// so resumed events retain their original parents and attempt numbers.
    pub fn export(
        &self,
        run: &RunId,
        events: &[(u64, Event)],
        attempts: &[AttemptView],
        after: Option<&str>,
    ) -> Result<Vec<Line>, Error> {
        let key = self.key(run);
        let position = self.position(&key, after)?;
        let mut state = Timeline::default();
        let mut lines = Vec::new();
        for (seq, event) in events {
            if event.project_id != self.project || event.run_id != *run {
                return Err(DENIED);
            }
            let line = state.project(&key, *seq, event)?;
            if *seq > position {
                lines.push(line)
            }
        }
        if position > state.last {
            return Err(INVALID);
        }
        // Live observers only know the event order. Number ledger-only
        // attempts after those observed, even if they were reserved first.
        for a in attempts {
            let (attempt, _) = state.attempt(&a.attempt_id);
            let cost = &a.cost;
            lines.push(Line::new(
                &key,
                Body::Charge {
                    attempt: *attempt,
                    status: cost.status,
                    amount_nanousd: cost.amount_nanousd,
                    estimated_nanousd: cost.estimated_nanousd,
                    reserved_bound_nanousd: cost.reserved_bound_nanousd,
                    basis: cost.basis,
                },
            ));
        }
        lines.push(state.end(self, &key));
        Ok(lines)
    }
}

fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    use std::fmt::Write;
    let mut key = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(key, "{byte:02x}").unwrap();
    }
    key
}

#[derive(Debug, Serialize)]
pub struct Line {
    version: &'static str,
    run_id: String,
    #[serde(flatten)]
    body: Body,
}

impl Line {
    fn new(key: &str, body: Body) -> Self {
        Self {
            version: "1.0",
            run_id: key.into(),
            body,
        }
    }
    pub fn jsonl(&self) -> String {
        let mut s = serde_json::to_string(self).expect("only JSON primitives");
        s.push('\n');
        s
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Body {
    Event {
        seq: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        attempt: Option<u32>,
        stage: Stage,
        at_unix_ms: u64,
        kind: EventKind,
        status: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        delivery: Option<DeliveryState>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason_code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
    },
    Charge {
        attempt: u32,
        status: CostStatus,
        amount_nanousd: Option<Usd>,
        estimated_nanousd: Option<Usd>,
        reserved_bound_nanousd: Option<Usd>,
        basis: Option<CostBasis>,
    },
    Gap {
        first_missing_seq: u64,
        reason: &'static str,
    },
    End {
        last_seq: u64,
        terminal: bool,
        cursor: String,
    },
}

fn reason(code: &str) -> String {
    if matches!(
        code,
        "completed_transport"
            | "refusal"
            | "truncated"
            | "paused"
            | "unknown_outcome"
            | "client_disconnected"
            | "deadline"
            | "upstream_error"
    ) || serde_json::from_value::<ErrorCode>(code.into()).is_ok()
    {
        code.into()
    } else {
        "other".into()
    }
}

#[derive(Default)]
struct Timeline {
    admitted: Option<u64>,
    attempts: BTreeMap<AttemptId, (u32, Option<u64>)>,
    last: u64,
    terminal: bool,
}
impl Timeline {
    fn attempt(&mut self, id: &AttemptId) -> &mut (u32, Option<u64>) {
        let number = self.attempts.len() as u32 + 1;
        self.attempts.entry(id.clone()).or_insert((number, None))
    }

    fn project(&mut self, key: &str, seq: u64, e: &Event) -> Result<Line, Error> {
        if seq == 0 || seq <= self.last {
            return Err("invalid_sequence");
        }
        self.last = seq;
        let mut parent = None;
        let mut attempt = None;
        if let Some(id) = &e.attempt_id {
            let (n, dispatch) = self.attempt(id);
            attempt = Some(*n);
            parent = *dispatch;
            if e.kind == EventKind::DispatchIntent {
                *dispatch = Some(seq)
            }
        }
        let status = match e.kind {
            EventKind::Admitted => {
                self.admitted = Some(seq);
                "admitted"
            }
            EventKind::DispatchIntent => {
                parent = self.admitted;
                "dispatched"
            }
            EventKind::Delivered => {
                self.terminal = true;
                "delivered"
            }
            EventKind::Failed if e.stage == Stage::Storage => "storage_failed",
            EventKind::Failed => {
                self.terminal = true;
                "failed"
            }
            _ => "progress",
        };
        Ok(Line::new(
            key,
            Body::Event {
                seq,
                parent,
                attempt,
                stage: e.stage,
                at_unix_ms: e.at_unix_ms,
                kind: e.kind,
                status,
                delivery: e.delivery,
                reason_code: e.reason_code.as_ref().map(|r| reason(r.as_str())),
                usage: e.usage,
            },
        ))
    }
    fn end(&self, grant: &Grant, key: &str) -> Line {
        Line::new(
            key,
            Body::End {
                last_seq: self.last,
                terminal: self.terminal,
                cursor: grant.cursor(key, self.last),
            },
        )
    }
}
