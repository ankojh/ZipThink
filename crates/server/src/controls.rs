//! What a person or a request may change at run time: the `X-ZipThink-*`
//! request headers, which can only narrow the policy, and the emergency bypass.
//!
//! The switch is on or off for the whole installation. It is read from the
//! store once, at start: this process is the store's only writer. A switch
//! that cannot be read is on. On stops optional calls only; every hard limit
//! stays as it is.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Semaphore};
use zipthink_core::{
    Clock, ErrorCode, NativeEnvelope, Operation, PrincipalId, ProjectId, ReasonCode, StoreError,
    TraceId,
    policy::{EffectivePolicy, PartialPolicy},
};
use zipthink_runtime::Switch;
use zipthink_store::{BypassChange, SqliteStore};

use crate::{
    auth::Identity,
    error::LocalError,
    messages::{SESSION_HEADER, TASK_HEADER},
    policies::{self, Policies},
    preview::{Plan, PlanInput, Planner, preview},
};

/// How long a live request waits for its plan before it goes on without it.
const PLAN_WAIT: Duration = Duration::from_millis(100);
/// Plans made at once. More are skipped rather than queued.
const PLANS: usize = 4;
const MAX_CHANGE_BYTES: usize = 4096;
const PREFIX: &str = "x-zipthink-";

/// How a refusal names one override.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Name {
    pub header: &'static str,
    pub option: &'static str,
}

/// Which workload's policy applies. Not an override: it selects the base.
pub(crate) const POLICY: Name = Name {
    header: "x-zipthink-policy",
    option: "options.policy",
};

const MODE: Name = Name {
    header: "x-zipthink-mode",
    option: "options.mode",
};
const STRATEGY: Name = Name {
    header: "x-zipthink-strategy",
    option: "options.strategy",
};
const MAX_SPEND: Name = Name {
    header: "x-zipthink-max-spend-usd",
    option: "options.max_spend_usd",
};
const DEADLINE: Name = Name {
    header: "x-zipthink-deadline-ms",
    option: "options.deadline_ms",
};

/// The policy one request names and the settings it may narrow.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Overrides {
    pub(crate) policy: Option<String>,
    /// A stored revision of that policy. A preview option only: no header sets
    /// it, so a live request cannot run one.
    pub(crate) policy_revision: Option<String>,
    mode: Option<String>,
    strategy: Option<String>,
    max_spend_usd: Option<String>,
    deadline_ms: Option<u64>,
}

impl Overrides {
    /// Reads the headers. Any other `x-zipthink-*` name is refused, and so is
    /// a repeated one. The error names the header, never its value.
    pub(crate) fn from_headers(headers: &HeaderMap) -> Result<Self, (String, &'static str)> {
        let mut found = Self::default();
        for name in headers.keys() {
            let name = name.as_str();
            if !name.starts_with(PREFIX) || [SESSION_HEADER, TASK_HEADER].contains(&name) {
                continue;
            }
            // Header names are ASCII.
            let field = || name[..name.len().min(64)].to_owned();
            if ![POLICY, MODE, STRATEGY, MAX_SPEND, DEADLINE]
                .iter()
                .any(|known| known.header == name)
            {
                return Err((field(), "unknown_control"));
            }
            let mut values = headers.get_all(name).iter();
            let (Some(value), None) = (values.next(), values.next()) else {
                return Err((field(), "repeated"));
            };
            let value = value.to_str().map_err(|_| (field(), "invalid_value"))?;
            if name == POLICY.header {
                found.policy = Some(value.into());
            } else if name == MODE.header {
                found.mode = Some(value.into());
            } else if name == STRATEGY.header {
                found.strategy = Some(value.into());
            } else if name == MAX_SPEND.header {
                found.max_spend_usd = Some(value.into());
            } else {
                let value = value.parse().map_err(|_| (field(), "invalid_value"))?;
                found.deadline_ms = Some(value);
            }
        }
        Ok(found)
    }

    /// The policy with these as its request layer, which can only narrow it.
    pub(crate) fn apply(
        &self,
        base: &EffectivePolicy,
    ) -> Result<EffectivePolicy, (Name, &'static str)> {
        let layers = [
            (MODE, self.mode.as_ref().map(|v| json!({ "mode": v }))),
            (
                STRATEGY,
                self.strategy.as_ref().map(|v| json!({ "strategy": v })),
            ),
            (
                MAX_SPEND,
                self.max_spend_usd
                    .as_ref()
                    .map(|v| json!({ "limits": { "max_spend_usd": v } })),
            ),
            (
                DEADLINE,
                self.deadline_ms
                    .map(|v| json!({ "limits": { "deadline_ms": v } })),
            ),
        ];
        let mut policy = base.clone();
        for (name, layer) in layers {
            let Some(mut layer) = layer else {
                continue;
            };
            layer["version"] = Value::from(1);
            let layer = PartialPolicy::from_json(layer.to_string().as_bytes())
                .map_err(|_| (name, "invalid_value"))?;
            policy = policy.restrict(&layer).map_err(|error| {
                let reason = if error.reason == "request_widens_permission" {
                    "request_widens_permission"
                } else {
                    "invalid_value"
                };
                (name, reason)
            })?;
        }
        Ok(policy)
    }
}

/// The switch as `GET` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Bypass {
    pub enabled: bool,
    pub revision: u64,
    pub reason_code: Option<ReasonCode>,
    pub actor: Option<PrincipalId>,
    pub changed_at_unix_ms: Option<u64>,
    /// `false` without storage: a restart then forgets it.
    pub durable: bool,
}

type Operations = dyn Fn(&Identity) -> BTreeSet<Operation> + Send + Sync;
type Observed = dyn Fn(&TraceId, &Plan) + Send + Sync;

/// What [`Controls::open`] needs.
pub struct ControlsParts {
    pub project: ProjectId,
    /// The installation's policy, which requests narrow.
    pub policy: EffectivePolicy,
    pub planner: Planner,
    /// `None` without storage.
    pub store: Option<Arc<SqliteStore>>,
    pub clock: Arc<dyn Clock>,
}

pub struct Controls {
    parts: ControlsParts,
    switch: Switch,
    /// Held across a change, so that two cannot both take one revision.
    state: Mutex<Bypass>,
    planner_slots: Arc<Semaphore>,
    operations: Box<Operations>,
    observed: Option<Box<Observed>>,
    /// Set with storage.
    policies: Option<Arc<Policies>>,
}

impl Controls {
    /// Reads the switch. The local user, in the browser or with the project
    /// key, may change it.
    pub async fn open(parts: ControlsParts) -> Self {
        let mut state = Bypass {
            enabled: false,
            revision: 0,
            reason_code: None,
            actor: None,
            changed_at_unix_ms: None,
            durable: parts.store.is_some(),
        };
        if let Some(store) = &parts.store {
            match store.bypass(&parts.project).await {
                Ok(None) => {}
                Ok(Some(record)) => {
                    state.revision = record.revision;
                    match record.change {
                        Some(change) => {
                            state.enabled = change.enabled;
                            state.reason_code = Some(change.reason_code);
                            state.actor = Some(change.principal);
                            state.changed_at_unix_ms = Some(change.at_unix_ms);
                        }
                        None => unreadable(&mut state),
                    }
                }
                Err(_) => unreadable(&mut state),
            }
        }
        let switch = Switch::default();
        switch.set(state.enabled);
        Self {
            parts,
            switch,
            state: Mutex::new(state),
            planner_slots: Arc::new(Semaphore::new(PLANS)),
            operations: Box::new(|_| {
                BTreeSet::from([Operation::Run, Operation::Bypass, Operation::ManagePolicies])
            }),
            observed: None,
            policies: None,
        }
    }

    /// Serves the workload policies. Without them, requests use the
    /// installation policy and naming one is refused.
    pub fn with_policies(mut self, policies: Arc<Policies>) -> Self {
        self.policies = Some(policies);
        self
    }

    /// Who may do what, in place of the single local user.
    pub fn with_operations(
        mut self,
        operations: impl Fn(&Identity) -> BTreeSet<Operation> + Send + Sync + 'static,
    ) -> Self {
        self.operations = Box::new(operations);
        self
    }

    /// Takes the plan of each live request that was planned.
    pub fn observed_by(
        mut self,
        observed: impl Fn(&TraceId, &Plan) + Send + Sync + 'static,
    ) -> Self {
        self.observed = Some(Box::new(observed));
        self
    }

    /// Whether this caller may send a request in this project.
    pub(crate) fn permits_run(&self, identity: &Identity) -> bool {
        identity.project == self.parts.project
            && (self.operations)(identity).contains(&Operation::Run)
    }

    /// Whether the switch holds requests back, and the revision of that state.
    pub(crate) async fn bypass_now(&self) -> (bool, u64) {
        let revision = self.state.lock().await.revision;
        (self.switch.is_on(), revision)
    }

    /// For the coordinator that sends live requests.
    pub fn switch(&self) -> Switch {
        self.switch.clone()
    }

    /// The snapshot a request starts from, read once. The error is why the
    /// named policy cannot be used.
    pub(crate) fn base(
        &self,
        named: Option<&str>,
    ) -> Result<Arc<EffectivePolicy>, (ErrorCode, &'static str)> {
        match (&self.policies, named) {
            (Some(policies), _) => policies.select(named),
            (None, None) => Ok(Arc::new(self.parts.policy.clone())),
            (None, Some(_)) => Err((ErrorCode::MalformedRequest, "unknown_policy")),
        }
    }

    /// The policies, for a caller who may manage them.
    pub(crate) fn manage(
        &self,
        identity: &Identity,
        trace: &TraceId,
    ) -> Result<Arc<Policies>, LocalError> {
        let refuse = |code, field, reason| LocalError::new(code, trace).with_field(field, reason);
        if !(self.operations)(identity).contains(&Operation::ManagePolicies) {
            return Err(refuse(
                ErrorCode::Denied,
                "operation",
                "policies_not_allowed",
            ));
        }
        if identity.project != self.parts.project {
            return Err(LocalError::new(ErrorCode::NotFound, trace));
        }
        self.policies.clone().ok_or_else(|| {
            let code = ErrorCode::Unsupported;
            refuse(code, "privacy.storage", "policies_need_storage")
        })
    }

    /// Plans on a blocking thread, with the switch as it is now. `trace` marks
    /// a live request, whose plan goes to [`Controls::observed_by`]. A live
    /// request does not queue: `None` if too many plans are being made, or if
    /// the planner failed.
    pub(crate) async fn plan(
        self: &Arc<Self>,
        native: NativeEnvelope,
        policy: EffectivePolicy,
        trace: Option<(TraceId, Option<String>)>,
    ) -> Option<Plan> {
        let revision = self.state.lock().await.revision;
        let slots = self.planner_slots.clone();
        let slot = match &trace {
            Some(_) => slots.try_acquire_owned().ok()?,
            None => slots.acquire_owned().await.ok()?,
        };
        let controls = self.clone();
        let work = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let plan = controls.parts.planner.plan(&PlanInput {
                native: &native,
                policy: &policy,
                api_version: trace.as_ref().and_then(|t| t.1.as_deref()),
                bypass: controls.switch.is_on(),
                bypass_revision: revision,
            });
            if let (Some((trace, _)), Some(observed)) = (&trace, &controls.observed) {
                observed(trace, &plan);
            }
            plan
        });
        work.await.ok()
    }

    /// The reason code of a live request's plan. Never fails, and waits no
    /// longer than [`PLAN_WAIT`]; the request is sent as it came either way.
    pub(crate) async fn observe(
        self: &Arc<Self>,
        trace: TraceId,
        native: NativeEnvelope,
        policy: EffectivePolicy,
        api_version: Option<String>,
    ) -> String {
        let plan = self.plan(native, policy, Some((trace, api_version)));
        match tokio::time::timeout(PLAN_WAIT, plan).await {
            Ok(Some(plan)) => plan.primary_reason,
            Ok(None) => "planning_skipped".into(),
            Err(_) => "planning_timed_out".into(),
        }
    }

    async fn current(&self) -> Bypass {
        self.state.lock().await.clone()
    }

    /// Turning on takes effect before the write, and stays if the write fails.
    /// Turning off takes effect only after it is written.
    async fn change(
        &self,
        expected: u64,
        enabled: bool,
        reason_code: ReasonCode,
        actor: PrincipalId,
    ) -> Result<Bypass, ErrorCode> {
        let mut state = self.state.lock().await;
        if state.revision != expected {
            return Err(ErrorCode::Conflict);
        }
        let at_unix_ms = match self.parts.clock.now() {
            Ok(at) => at.unix_ms,
            // Turning on must not wait for a clock.
            Err(_) if enabled => 0,
            Err(_) => return Err(ErrorCode::Internal),
        };
        let change = BypassChange {
            enabled,
            reason_code,
            principal: actor,
            at_unix_ms,
        };
        if enabled {
            self.switch.set(true);
            state.enabled = true;
            state.reason_code = Some(change.reason_code.clone());
            state.actor = Some(change.principal.clone());
            state.changed_at_unix_ms = Some(at_unix_ms);
        }
        let revision = match &self.parts.store {
            None => expected + 1,
            Some(store) => store
                .set_bypass(&self.parts.project, expected, &change)
                .await
                .map_err(|error| match error {
                    StoreError::Conflict => ErrorCode::Conflict,
                    _ => ErrorCode::StoreUnavailable,
                })?,
        };
        self.switch.set(enabled);
        *state = Bypass {
            enabled,
            revision,
            reason_code: Some(change.reason_code),
            actor: Some(change.principal),
            changed_at_unix_ms: Some(change.at_unix_ms),
            durable: state.durable,
        };
        Ok(state.clone())
    }
}

fn unreadable(state: &mut Bypass) {
    state.enabled = true;
    state.reason_code = ReasonCode::new("state_unreadable").ok();
}

/// `POST /preview`, `GET` and `PUT /bypass` and the `/policies` routes, for
/// [`Gateway::local_routes`](crate::Gateway::local_routes).
pub fn control_api(controls: Arc<Controls>) -> Router {
    Router::new()
        .route("/preview", post(preview))
        .route("/bypass", get(read).put(write))
        .merge(policies::routes())
        .with_state(controls)
}

fn answer(state: Bypass) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(state)).into_response()
}

async fn read(State(controls): State<Arc<Controls>>) -> Response {
    answer(controls.current().await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    enabled: bool,
    reason_code: String,
    /// The revision being replaced.
    revision: u64,
}

async fn write(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    body: Bytes,
) -> Result<Response, LocalError> {
    let refuse = |code, field, reason| LocalError::new(code, &trace).with_field(field, reason);
    if identity.project != controls.parts.project
        || !(controls.operations)(&identity).contains(&Operation::Bypass)
    {
        return Err(refuse(ErrorCode::Denied, "operation", "bypass_not_allowed"));
    }
    let change: Change = Some(body)
        .filter(|body| body.len() <= MAX_CHANGE_BYTES)
        .and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| refuse(ErrorCode::MalformedRequest, "body", "not_a_change"))?;
    let reason = ReasonCode::new(change.reason_code)
        .map_err(|_| refuse(ErrorCode::MalformedRequest, "reason_code", "invalid_value"))?;
    // Runs to its end even if the caller goes away, so that the switch and
    // the record stay together.
    let owned = controls.clone();
    let changed = tokio::spawn(async move {
        owned
            .change(change.revision, change.enabled, reason, identity.principal)
            .await
    });
    match changed.await.unwrap_or(Err(ErrorCode::Internal)) {
        Ok(state) => Ok(answer(state)),
        Err(ErrorCode::Conflict) => Err(refuse(ErrorCode::Conflict, "revision", "stale")),
        Err(code) => Err(LocalError::new(code, &trace)),
    }
}
