//! The planner, and `POST /preview`.
//!
//! A [`Planner`] holds prices, the registry and the connections: no transport,
//! store writer or capture, so planning cannot send or keep anything. The
//! preview route and observe mode call the same [`Planner::plan`]. A
//! [`Plan`] holds codes, counts, ranges and revisions, never request text.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use axum::{
    Json,
    body::Bytes,
    extract::{Extension, State},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue};
use zipthink_accounting::{Limits, RateSheet};
use zipthink_context::{Context, Grant};
use zipthink_core::{
    Clock, ErrorCode, NativeEnvelope, Protocol, RunId, TraceId,
    capability::{Registry, Resolution, Target as Endpoint, Transform},
    config::{Connection, DEFAULT_DATA_CLASS, InstallationConfig},
    policy::{EffectivePolicy, Strategy, Usd},
};
use zipthink_planner::{
    Body, CacheState, Candidate, Confidence, CountCache, Delivery, Estimate, EstimateInput,
    ExpectedCost, History, Original, OutputContract, Purpose, Range, Reason, RequestFacts, Route,
    RouteReason, SelectedRoute, Snapshot, Stage, StageRole, Target, WriteTtl, estimate, select,
};
use zipthink_providers::anthropic::messages::Request;
use zipthink_runtime::{Input, InputOptions, plan_input};

use crate::{
    auth::Identity,
    controls::{Controls, Overrides, POLICY},
    dialect::locations,
    error::LocalError,
    messages::MESSAGES_PATH,
};

/// The largest request that is planned. A larger one gets a reason code, so
/// that planning stays cheap beside a live request.
pub const MAX_PLANNED_BYTES: usize = 256 * 1024;
/// Eligible ranges listed in one plan; the count covers all of them.
const MAX_RANGES: usize = 256;
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// A half-open byte range of the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Span {
    pub start: u64,
    pub end: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProtectedCounts {
    pub blocks: u64,
    /// Blocks that stay exact as a whole.
    pub exact_blocks: u64,
    /// Protected spans by why they are protected.
    pub protected: BTreeMap<&'static str, u64>,
    pub eligible_ranges: u64,
    pub eligible_bytes: u64,
}

/// One edit that local cleanup would make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub transform: &'static str,
    /// The block's position in the request.
    pub block: u64,
    /// Of the block's decoded text.
    pub bytes: Span,
    pub restored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AllowableChanges {
    /// What the registry certifies for this request's shape.
    pub transforms: BTreeSet<Transform>,
    /// The first ranges of the request that may be edited.
    pub eligible: Vec<Span>,
    pub local_cleanup: Vec<Change>,
}

/// A route that was offered, and every rule it failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CandidateRoute {
    pub id: String,
    pub strategy: &'static str,
    pub reasons: BTreeSet<RouteReason>,
}

/// What a route would likely cost and take. `null` is unknown, never zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Projection {
    pub id: String,
    pub cost_usd: Option<ExpectedCost>,
    /// The most it can cost.
    pub max_cost_usd: Option<Usd>,
    pub latency_ms: Option<Range>,
    pub confidence: Confidence,
    pub uncertainty: BTreeSet<Reason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct Revisions {
    pub policy: String,
    pub rates: String,
    pub approval: Option<String>,
    /// Of the emergency switch.
    pub bypass: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub revision: Revisions,
    pub bypass: bool,
    /// `None` if no route may run or the request cannot be planned.
    pub selected: Option<SelectedRoute>,
    pub primary_reason: String,
    pub candidates: Vec<CandidateRoute>,
    pub protected_counts: Option<ProtectedCounts>,
    pub allowable_changes: Option<AllowableChanges>,
    pub estimates: Vec<Projection>,
}

/// What a plan is made of besides the planner's own settings.
pub struct PlanInput<'a> {
    pub native: &'a NativeEnvelope,
    /// With the request's overrides applied.
    pub policy: &'a EffectivePolicy,
    /// The `anthropic-version` the caller sent.
    pub api_version: Option<&'a str>,
    pub bypass: bool,
    pub bypass_revision: u64,
}

/// Cannot send or store: see the module's note.
pub struct Planner {
    connection: Connection,
    connections: Vec<Connection>,
    registry: Registry,
    prices: RateSheet,
    /// The billing route that the price rows are for.
    billing: String,
    clock: Arc<dyn Clock>,
    /// Longer bodies are not planned.
    max_bytes: usize,
}

impl Planner {
    /// `None` if the selected connection is not configured.
    pub fn new(
        config: &InstallationConfig,
        registry: Registry,
        prices: RateSheet,
        billing: &str,
        clock: Arc<dyn Clock>,
    ) -> Option<Self> {
        Some(Self {
            connection: config.connection(config.selected.as_str())?.clone(),
            connections: config.connections.clone(),
            registry,
            prices,
            billing: billing.into(),
            clock,
            max_bytes: MAX_PLANNED_BYTES,
        })
    }

    /// For one connection that is not the configuration's, or to plan longer
    /// bodies than live traffic does.
    pub(crate) fn for_connection(
        connection: Connection,
        registry: Registry,
        prices: RateSheet,
        billing: &str,
        clock: Arc<dyn Clock>,
        max_bytes: usize,
    ) -> Self {
        Self {
            connections: vec![connection.clone()],
            connection,
            registry,
            prices,
            billing: billing.into(),
            clock,
            max_bytes,
        }
    }

    /// Offers the direct request and local input cleanup, and selects as for
    /// live traffic. Nothing here has history, so costs stay uncertain.
    pub fn plan(&self, input: &PlanInput<'_>) -> Plan {
        let mut plan = Plan {
            revision: Revisions {
                policy: input.policy.revision().into(),
                rates: self.prices.version().into(),
                approval: None,
                bypass: input.bypass_revision,
            },
            bypass: input.bypass,
            selected: None,
            primary_reason: String::new(),
            candidates: Vec::new(),
            protected_counts: None,
            allowable_changes: None,
            estimates: Vec::new(),
        };
        if let Err(reason) = self.fill(input, &mut plan) {
            plan.primary_reason = reason.into();
        }
        plan
    }

    fn fill(&self, input: &PlanInput<'_>, plan: &mut Plan) -> Result<(), &'static str> {
        let native = input.native;
        if native.bytes().len() > self.max_bytes {
            return Err("too_large_to_plan");
        }
        let unsupported = "unsupported_request";
        let view = native.view();
        let model = view.model.as_deref().filter(|m| !m.is_empty());
        let model = model.ok_or(unsupported)?;
        let facts = Request::read(native.bytes()).ok_or(unsupported)?;
        let at = self.clock.now().map_err(|_| "clock_unavailable")?;
        let run = RunId::generate().map_err(|_| "planning_failed")?;
        let trace = TraceId::generate().map_err(|_| "planning_failed")?;
        let context = Context::index(native, &run, &trace, &Grant::default());
        let context = context.map_err(|_| unsupported)?;

        let endpoint = Endpoint {
            provider: self.connection.provider.as_str(),
            endpoint: MESSAGES_PATH,
            api_version: input
                .api_version
                .or(self.connection.api_version.as_deref())
                .or(Some(ANTHROPIC_VERSION)),
        };
        let resolve = |body: &NativeEnvelope| self.registry.resolve(&endpoint, body);
        let original = resolve(native);

        let eligible = context.eligible();
        let eligible_bytes = eligible.iter().map(|i| i.raw.range().len() as u64).sum();
        let mut protected = BTreeMap::new();
        for span in context.blocks().iter().flat_map(|b| &b.protected) {
            for reason in &span.reasons {
                *protected.entry(reason.as_str()).or_insert(0) += 1;
            }
        }
        plan.protected_counts = Some(ProtectedCounts {
            blocks: context.blocks().len() as u64,
            exact_blocks: context
                .blocks()
                .iter()
                .filter(|b| b.exact.is_some())
                .count() as u64,
            protected,
            eligible_ranges: eligible.len() as u64,
            eligible_bytes,
        });

        let (mut reduced, mut changes) = (None, Vec::new());
        if let Input::Verified(envelope, record) = plan_input(&context, &InputOptions::local()) {
            reduced =
                NativeEnvelope::parse(Protocol::AnthropicMessages, envelope.body().to_vec()).ok();
            changes = record
                .changes
                .iter()
                .filter_map(|change| {
                    Some(Change {
                        transform: change.transform,
                        block: context.block(&change.block)?.order as u64,
                        bytes: Span {
                            start: change.bytes.start,
                            end: change.bytes.end,
                        },
                        restored: change.restored,
                    })
                })
                .collect();
        }
        plan.allowable_changes = Some(AllowableChanges {
            transforms: original.allowed_ops.clone(),
            eligible: eligible
                .iter()
                .take(MAX_RANGES)
                .map(|interval| Span {
                    start: interval.raw.start as u64,
                    end: interval.raw.end as u64,
                })
                .collect(),
            local_cleanup: changes,
        });

        // Where the client's cache markers end. Whether it is warm is unknown.
        let stable_prefix = context
            .blocks()
            .iter()
            .filter(|b| b.anchors.cached)
            .map(|b| b.byte_range.end)
            .max()
            .unwrap_or(0);
        let target = Target {
            connection: self.connection.alias.as_str(),
            billing: &self.billing,
            model,
            tokenizer: "unrecorded",
            tier: if facts.fast { "fast" } else { "standard" },
            locations: locations(facts.inference_geo.as_deref()),
        };
        let limits = facts.max_input_tokens.zip(facts.max_tokens);
        let stage = |body| Stage {
            role: StageRole::Main,
            body: Body(body),
            target,
            cached: stable_prefix > 0,
            history: History::default(),
            limits: limits.map(|(max_input_tokens, max_output_tokens)| Limits {
                max_input_tokens,
                max_output_tokens,
                tools: &[],
            }),
        };
        let sent = reduced.as_ref().unwrap_or(native);
        let candidates = [
            Candidate {
                id: "direct",
                strategy: Strategy::Direct,
                eligible_bytes: 0,
                stages: vec![stage(native.bytes())],
            },
            Candidate {
                id: "input_cleanup",
                strategy: Strategy::Input,
                eligible_bytes,
                stages: vec![stage(sent.bytes())],
            },
        ];
        let estimates: Vec<Estimate> = estimate(
            &EstimateInput {
                prices: &self.prices,
                at_ms: at.unix_ms,
                original: Original {
                    body: Body(native.bytes()),
                    stable_prefix,
                    target,
                    state: CacheState::Unknown,
                    write: WriteTtl::Unknown,
                },
                calibrations: &[],
                counts: &CountCache::default(),
            },
            &candidates,
        );
        plan.estimates = estimates
            .iter()
            .map(|e| Projection {
                id: e.id.clone(),
                cost_usd: e.expected,
                max_cost_usd: e.exposure.amount(),
                latency_ms: e.latency_ms,
                confidence: e.confidence,
                uncertainty: e.reasons.clone(),
            })
            .collect();

        let resolutions: [[Resolution; 1]; 2] = [[original], [resolve(sent)]];
        let routes: Vec<Route<'_>> = estimates
            .iter()
            .zip(&resolutions)
            .map(|(estimate, resolutions)| Route {
                estimate,
                resolutions,
                approval: None,
            })
            .collect();
        let snapshot = Snapshot {
            policy: input.policy,
            registry: &self.registry,
            registry_revision: None,
            connections: &self.connections,
            request: RequestFacts {
                model,
                data_class: DEFAULT_DATA_CLASS,
                stream: view.stream,
                delivery: Delivery::Immediate,
                output: OutputContract::Native,
                recipient_authorized: false,
            },
            purpose: Purpose::Live,
            bypass: input.bypass,
            adaptive_disabled: false,
        };
        let candidate = |id: &str, strategy: Strategy, reasons| CandidateRoute {
            id: id.into(),
            strategy: strategy.as_str(),
            reasons,
        };
        let rejected = match select(&snapshot, &routes) {
            Ok(route) => {
                let chosen = &route.selected;
                plan.candidates
                    .push(candidate(&chosen.id, chosen.strategy, BTreeSet::new()));
                plan.primary_reason = code(&route.primary_reason);
                plan.selected = Some(route.selected);
                route.rejected
            }
            Err(none) => {
                plan.primary_reason = code(&none.kind);
                none.rejected
            }
        };
        plan.candidates.extend(
            rejected
                .into_iter()
                .map(|r| candidate(&r.id, r.strategy, r.reasons)),
        );
        plan.candidates.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(())
    }
}

/// The wire form of a unit enum.
fn code(value: &impl Serialize) -> String {
    let value = serde_json::to_value(value).ok();
    let text = value.as_ref().and_then(|v| v.as_str());
    text.unwrap_or("planning_failed").to_owned()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asked<'a> {
    /// The native body, kept byte for byte.
    #[serde(borrow)]
    request: &'a RawValue,
    #[serde(default)]
    options: Overrides,
}

/// `POST /preview`. An error names the field and never holds its value.
/// `options.policy_revision` plans with a stored revision of `options.policy`,
/// for a caller who may manage policies.
pub(crate) async fn preview(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    body: Bytes,
) -> Result<Response, LocalError> {
    let malformed = |field: &str, reason| {
        LocalError::new(ErrorCode::MalformedRequest, &trace).with_field(field, reason)
    };
    let asked: Asked<'_> =
        serde_json::from_slice(&body).map_err(|_| malformed("body", "not_a_preview"))?;
    let native = NativeEnvelope::parse(
        Protocol::AnthropicMessages,
        asked.request.get().as_bytes().to_vec(),
    )
    .map_err(|_| malformed("request", "not_a_json_object_with_unique_keys"))?;
    let named = asked.options.policy.as_deref();
    let base = match &asked.options.policy_revision {
        None => controls.base(named).map_err(|(code, reason)| {
            LocalError::new(code, &trace).with_field(POLICY.option, reason)
        })?,
        Some(revision) => {
            let policies = controls.manage(&identity, &trace)?;
            let id = named.ok_or_else(|| malformed(POLICY.option, "required"))?;
            match policies.stored(id, revision, &trace).await {
                Ok(policy) => policy,
                Err(refused) => return Ok(refused),
            }
        }
    };
    let policy = asked
        .options
        .apply(&base)
        .map_err(|(name, reason)| malformed(name.option, reason))?;
    let plan = controls.plan(native, policy, None).await;
    let plan = plan.ok_or_else(|| LocalError::new(ErrorCode::Internal, &trace))?;
    Ok(Json(json!(plan)).into_response())
}
