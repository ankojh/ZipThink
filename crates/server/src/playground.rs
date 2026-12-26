//! `/zipthink/v1/playground`: the browser drafts a request, reads what it would
//! do, and then runs it. The gateway builds the Messages body and every header
//! itself and sends through the one shared path of [`Messages`]; nothing the
//! browser sent with its request goes on.
//!
//! A preview records and sends nothing. A run names the preview it follows and
//! is refused if anything that decided it has changed.

use std::{fmt::Write as _, net::SocketAddr, sync::Arc};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Extension, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use zipthink_accounting::{Ledger, RateSheet};
use zipthink_core::{
    Clock, ErrorCode, Fingerprint, IdempotencyKey, RunError, RunStore, TraceId,
    capability::Registry,
    config::{AuthKind, Connection, Endpoint, InstallationConfig},
    policy::{EffectivePolicy, PartialPolicy, Usd, compile_policy},
};
use zipthink_providers::{Refusal, SecretLookup, Transport};
use zipthink_runtime::{Class, Coordinator, Scheduler};
use zipthink_store::ContentStore;

use zipthink_engine::{
    Accepted, Controls, Keyed, Messages, MessagesParts, POLICY, Plan, PlanInput, Planner,
    SESSION_HEADER, Unsent,
};

use crate::{auth::Identity, error::LocalError, messages::respond};

/// The answer limit of every playground request.
const MAX_TOKENS: u64 = 1024;
/// The longest body the playground builds and plans. A build log is longer than
/// what live traffic plans.
const MAX_DRAFT_BYTES: usize = 1024 * 1024;
const MAX_MESSAGES: usize = 41;
const MAX_ATTACHMENTS: usize = 5;
const PLANS: usize = 2;
const API_VERSION: &str = "2023-06-01";

/// The built-in example: one model that exists only here, at no price.
const EXAMPLE: &str = "example";
const EXAMPLE_MODEL: &str = "built-in-example";
const EXAMPLE_CONFIG: &str = r#"
version: 1
project: example
selected: example
server: {listen: "127.0.0.1:8787"}
spending: {project_limit_usd: "0.00"}
connections:
  - {alias: example, provider: mock, auth: {kind: none}, models: [built-in-example]}
policy: {version: 1}
"#;
const EXAMPLE_PRICES: &str = r#"{"version":"example-1","synthetic":true,"rows":[
  {"connection":"example","model":"built-in-example","currency":"USD","tier":"standard",
   "location":"global","effective_from":"2026-01-01",
   "per_mtok":{"input":"0","cache_read":"0","cache_write":"0","output":"0"}}]}"#;

/// The configured connection, when it is not itself the built-in mock.
pub struct SelectedTarget {
    pub connection: Connection,
    /// The route that live traffic uses.
    pub messages: Arc<Messages>,
    pub prices: RateSheet,
    /// The billing route that the price rows are for.
    pub billing: String,
    /// Asked only whether the credential is there.
    pub secrets: SecretLookup,
}

pub struct PlaygroundParts {
    /// The process's one admission queue.
    pub scheduler: Scheduler,
    pub controls: Arc<Controls>,
    pub registry: Registry,
    pub clock: Arc<dyn Clock>,
    pub store: Arc<dyn RunStore>,
    pub ledger: Option<Ledger>,
    /// Set in capture mode.
    pub capture: Option<Arc<ContentStore>>,
    /// Loopback mocks with the example's answer: whole, then streamed.
    pub example: [SocketAddr; 2],
    pub selected: Option<SelectedTarget>,
}

struct Selected {
    target: SelectedTarget,
    planner: Arc<Planner>,
}

pub struct Playground {
    controls: Arc<Controls>,
    /// Whole, then streamed.
    example: [Arc<Messages>; 2],
    example_planner: Arc<Planner>,
    selected: Option<Selected>,
    planning: Arc<Semaphore>,
}

impl Playground {
    /// `None` if a built-in part of the example is invalid.
    pub fn new(parts: PlaygroundParts) -> Option<Arc<Self>> {
        let config = InstallationConfig::from_yaml(EXAMPLE_CONFIG.as_bytes()).ok()?;
        let prices = RateSheet::parse(EXAMPLE_PRICES).ok()?;
        let connection = config.connection(EXAMPLE)?;
        let policy = example_policy(config.effective_policy())?;
        let example = |address: SocketAddr| {
            let mut connection = connection.clone();
            connection.base_url = Endpoint::parse(&format!("http://{address}"));
            // The mock takes no credential.
            let transport = Transport::new(&connection, Arc::new(|_| None)).ok()?;
            Some(Messages::new(MessagesParts {
                coordinator: Coordinator::new(parts.clock.clone(), parts.ledger.clone())
                    .with_scheduler(parts.scheduler.clone(), Class::Live),
                store: parts.store.clone(),
                capture: parts.capture.clone(),
                transport: Some(transport),
                provider: connection.provider.as_str().into(),
                prices: prices.clone(),
                price_connection: EXAMPLE.into(),
                policy: policy.policy().clone(),
                registry: parts.registry.clone(),
                sink: None,
                clock: parts.clock.clone(),
            }))
        };
        let planner = |connection: Connection, prices: RateSheet, billing: &str| {
            Arc::new(Planner::for_connection(
                connection,
                parts.registry.clone(),
                prices,
                billing,
                parts.clock.clone(),
                MAX_DRAFT_BYTES,
            ))
        };
        let [whole, streamed] = parts.example;
        Some(Arc::new(Self {
            controls: parts.controls.clone(),
            example: [example(whole)?, example(streamed)?],
            example_planner: planner(connection.clone(), prices.clone(), "mock"),
            selected: parts.selected.map(|target| Selected {
                planner: planner(
                    target.connection.clone(),
                    target.prices.clone(),
                    &target.billing,
                ),
                target,
            }),
            planning: Arc::new(Semaphore::new(PLANS)),
        }))
    }

    /// Waits for the example's requests. The selected connection's are waited
    /// for by its own route.
    pub async fn drain(&self) {
        for messages in &self.example {
            messages.drain().await;
        }
    }

    fn permit(&self, identity: &Identity, trace: &TraceId) -> Result<(), RunError> {
        match self.controls.permits_run(&identity.caller()) {
            true => Ok(()),
            false => Err(RunError::new(ErrorCode::Denied, trace.clone())
                .with_field("operation", "run_not_allowed")),
        }
    }

    /// The body, headers and policy of a draft, and what it would do. Nothing
    /// is recorded or sent.
    async fn prepare(&self, trace: &TraceId, draft: &Draft) -> Result<Prepared, RunError> {
        let refuse = |code, field: &str, reason| {
            RunError::new(code, trace.clone()).with_field(field, reason)
        };
        let malformed = |field: &str, reason| refuse(ErrorCode::MalformedRequest, field, reason);
        let body = native_body(draft).map_err(|(field, reason)| malformed(field, reason))?;
        let mut headers = HeaderMap::new();
        let mut set = |name: &'static str, field: &str, value: &str| {
            let value = HeaderValue::from_str(value);
            let value = value.map_err(|_| malformed(field, "invalid_value"))?;
            headers.insert(HeaderName::from_static(name), value);
            Ok::<_, RunError>(())
        };
        set("anthropic-version", "body", API_VERSION)?;
        if let Some(session) = &draft.session {
            set(SESSION_HEADER, "session", session)?;
        }

        let (messages, planner, destination, cap, under) = match draft.target {
            TargetName::Example => {
                let base = self
                    .controls
                    .base(draft.policy.as_deref())
                    .map_err(|(code, reason)| refuse(code, "policy", reason))?;
                let under = example_policy(&base)
                    .ok_or_else(|| refuse(ErrorCode::Internal, "policy", "invalid_value"))?;
                let destination = Destination {
                    connection: EXAMPLE.into(),
                    origin: "built into this gateway".into(),
                };
                (
                    &self.example[usize::from(draft.stream)],
                    &self.example_planner,
                    destination,
                    None,
                    Some(under),
                )
            }
            TargetName::Selected => {
                let selected = self
                    .selected
                    .as_ref()
                    .ok_or_else(|| refuse(ErrorCode::NotFound, "target", "not_offered"))?;
                if let Some(reason) = unavailable(&selected.target) {
                    return Err(refuse(ErrorCode::Unsupported, "target", reason));
                }
                let cap = draft.cap.as_deref();
                let cap = cap.ok_or_else(|| malformed("cap", "required"))?;
                let amount = Usd::parse(cap).ok_or_else(|| malformed("cap", "invalid_value"))?;
                // Both can only narrow the policy in force.
                if let Some(policy) = &draft.policy {
                    set(POLICY.header, "policy", policy)?;
                }
                set("x-zipthink-max-spend-usd", "cap", cap)?;
                (
                    &selected.target.messages,
                    &selected.planner,
                    destination(&selected.target.connection),
                    Some(amount),
                    None,
                )
            }
        };

        let mut accepted = messages.accept(trace, &headers, Bytes::from(body), under)?;
        if let Some(audience) = &draft.audience {
            let layer = json!({ "version": 1, "output": { "audience": audience } });
            PartialPolicy::from_json(layer.to_string().as_bytes())
                .and_then(|layer| accepted.narrow(&layer))
                .map_err(|error| {
                    let reason = if error.reason == "request_widens_permission" {
                        "request_widens_permission"
                    } else {
                        "invalid_value"
                    };
                    malformed("audience", reason)
                })?;
        }
        let plan = self.plan(trace, planner, &accepted).await?;
        let max_cost = messages.bound(&accepted).ok().map(|bound| bound.amount);
        let blocked = match (cap, max_cost) {
            (Some(_), None) => Some("cost_unknown"),
            (Some(cap), Some(max)) if max > cap => Some("above_cap"),
            _ => None,
        };

        let settled = serde_json::to_vec(&(
            draft.target,
            &draft.policy,
            &draft.audience,
            draft.stream,
            cap.map(|cap| cap.to_string()),
            &destination,
            &plan.revision,
        ))
        .map_err(|_| refuse(ErrorCode::Internal, "body", "invalid_value"))?;
        let preview = Preview {
            revision: hex(Fingerprint::of(&[accepted.native.bytes(), &settled])),
            target: draft.target,
            destination,
            model: accepted.model.clone(),
            max_tokens: MAX_TOKENS,
            max_cost_usd: max_cost.map(|cost| cost.to_string()),
            cap: cap.map(|cap| cap.to_string()),
            blocked,
            audience: accepted.policy.audience.as_str(),
            plan,
        };
        Ok(Prepared {
            messages: messages.clone(),
            headers,
            accepted,
            preview,
        })
    }

    async fn plan(
        &self,
        trace: &TraceId,
        planner: &Arc<Planner>,
        accepted: &Accepted,
    ) -> Result<Plan, RunError> {
        let failed = || RunError::new(ErrorCode::Internal, trace.clone());
        let policy = accepted.effective.clone().ok_or_else(failed)?;
        let (bypass, bypass_revision) = self.controls.bypass_now().await;
        let slot = self.planning.clone().acquire_owned().await;
        let slot = slot.map_err(|_| failed())?;
        let (planner, native) = (planner.clone(), accepted.native.clone());
        let work = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            planner.plan(&PlanInput {
                native: &native,
                policy: &policy,
                api_version: Some(API_VERSION),
                bypass,
                bypass_revision,
            })
        });
        work.await.map_err(|_| failed())
    }
}

struct Prepared {
    messages: Arc<Messages>,
    headers: HeaderMap,
    accepted: Accepted,
    preview: Preview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TargetName {
    Example,
    Selected,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    User,
    Assistant,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    role: Role,
    text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attachment {
    name: String,
    text: String,
}

/// What the browser drafts. There is no field for tools, so none are sent.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    target: TargetName,
    /// The conversation as shown, ending with the new user text.
    messages: Vec<Turn>,
    /// Sent with the first user message.
    #[serde(default)]
    attachments: Vec<Attachment>,
    model: String,
    /// A workload policy.
    #[serde(default)]
    policy: Option<String>,
    #[serde(default)]
    audience: Option<String>,
    stream: bool,
    /// The most a run through the selected connection may cost, in USD.
    #[serde(default)]
    cap: Option<String>,
    #[serde(default)]
    session: Option<String>,
    /// Only for a run: the preview it follows.
    #[serde(default, skip_serializing)]
    preview_revision: Option<String>,
}

/// The Messages body of a draft. Each attachment is a text block of its own, in
/// front of the user's text, which stays byte for byte in another.
fn native_body(draft: &Draft) -> Result<Vec<u8>, (&'static str, &'static str)> {
    let turns = draft.messages.len();
    if turns.is_multiple_of(2) || turns > MAX_MESSAGES {
        return Err(("messages", "invalid_value"));
    }
    if draft.attachments.len() > MAX_ATTACHMENTS {
        return Err(("attachments", "too_many"));
    }
    let block = |text: &str| json!({ "type": "text", "text": text });
    let mut messages = Vec::with_capacity(turns);
    for (index, turn) in draft.messages.iter().enumerate() {
        let user = matches!(turn.role, Role::User);
        if user != index.is_multiple_of(2) || turn.text.trim().is_empty() {
            return Err(("messages", "invalid_value"));
        }
        let mut content = Vec::new();
        for file in draft.attachments.iter().filter(|_| index == 0) {
            let name = &file.name;
            if name.is_empty() || name.len() > 255 || name.chars().any(char::is_control) {
                return Err(("attachments", "invalid_name"));
            }
            if file.text.contains('\0') {
                return Err(("attachments", "binary"));
            }
            content.push(block(&format!("File: {name}\n{}", file.text)));
        }
        content.push(block(&turn.text));
        messages.push(json!({ "role": turn.role, "content": content }));
    }
    let body = json!({
        "model": draft.model,
        "max_tokens": MAX_TOKENS,
        "stream": draft.stream,
        "messages": messages,
    });
    let body = serde_json::to_vec(&body).map_err(|_| ("body", "invalid_value"))?;
    match body.len() <= MAX_DRAFT_BYTES {
        true => Ok(body),
        false => Err(("body", "too_large")),
    }
}

/// The policy of an example run: it may use the example's connection only and
/// spend nothing, and it stores what `base` stores.
fn example_policy(base: &EffectivePolicy) -> Option<EffectivePolicy> {
    let base = base.policy();
    let layer = json!({
        "version": 1,
        "output": { "audience": base.audience.as_str() },
        "limits": { "deadline_ms": base.deadline_ms, "max_spend_usd": "0" },
        "privacy": {
            "storage": base.storage.as_str(),
            "capture_content": base.capture_content,
            "source_retention": base.source_retention.as_str(),
            "allowed_connections": [EXAMPLE],
        },
    });
    let layer = PartialPolicy::from_json(layer.to_string().as_bytes()).ok()?;
    let none = PartialPolicy::default();
    compile_policy(&layer, &none, &none, &none).ok()
}

/// Why the selected connection cannot send, without reading a secret's value.
fn unavailable(target: &SelectedTarget) -> Option<&'static str> {
    let connection = &target.connection;
    if let Err(refusal) = Transport::new(connection, target.secrets.clone()) {
        return Some(match refusal {
            Refusal::NoOrigin => "no_address",
            other => other.reason(),
        });
    }
    let present = || {
        let value = connection.env.as_deref().and_then(|e| (target.secrets)(e));
        value.is_some_and(|value| !value.is_empty())
    };
    if connection.auth != AuthKind::None && !present() {
        return Some("missing_credential");
    }
    connection.models.is_empty().then_some("no_models")
}

/// Where a connection's bytes go. Never a credential or its variable.
#[derive(Serialize)]
struct Destination {
    connection: String,
    origin: String,
}

fn destination(connection: &Connection) -> Destination {
    Destination {
        connection: connection.alias.as_str().into(),
        origin: connection
            .base_url
            .as_ref()
            .map(|to| format!("{}:{}", to.host, to.port))
            .unwrap_or_default(),
    }
}

#[derive(Serialize)]
struct Preview {
    revision: String,
    target: TargetName,
    destination: Destination,
    model: String,
    max_tokens: u64,
    /// `None` if it cannot be bounded.
    max_cost_usd: Option<String>,
    cap: Option<String>,
    /// Why this draft cannot run.
    blocked: Option<&'static str>,
    audience: &'static str,
    plan: Plan,
}

fn hex(fingerprint: Fingerprint) -> String {
    let mut text = String::with_capacity(64);
    for byte in fingerprint.as_bytes() {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn draft(body: &[u8], trace: &TraceId) -> Result<Draft, RunError> {
    // The parser's message can quote the draft, so it is dropped.
    serde_json::from_slice(body).map_err(|_| {
        RunError::new(ErrorCode::MalformedRequest, trace.clone())
            .with_field("body", "invalid_draft")
    })
}

fn no_store(body: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

async fn targets(
    State(playground): State<Arc<Playground>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
) -> Result<Response, LocalError> {
    playground.permit(&identity, &trace)?;
    let mut targets = vec![json!({
        "id": TargetName::Example,
        "connection": EXAMPLE,
        "reason": null,
        "models": [EXAMPLE_MODEL],
    })];
    if let Some(selected) = &playground.selected {
        let connection = &selected.target.connection;
        targets.push(json!({
            "id": TargetName::Selected,
            "connection": connection.alias.as_str(),
            "reason": unavailable(&selected.target),
            "models": connection.models.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        }));
    }
    Ok(no_store(
        json!({ "targets": targets, "max_tokens": MAX_TOKENS }),
    ))
}

async fn preview(
    State(playground): State<Arc<Playground>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    body: Bytes,
) -> Result<Response, LocalError> {
    playground.permit(&identity, &trace)?;
    let draft = draft(&body, &trace)?;
    if draft.preview_revision.is_some() {
        let error = LocalError::new(ErrorCode::MalformedRequest, &trace);
        return Err(error.with_field("preview_revision", "not_for_preview"));
    }
    let prepared = playground.prepare(&trace, &draft).await?;
    Ok(no_store(json!(prepared.preview)))
}

async fn run(
    State(playground): State<Arc<Playground>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, LocalError> {
    playground.permit(&identity, &trace)?;
    let refuse = |code, field, reason| LocalError::new(code, &trace).with_field(field, reason);
    let mut keys = headers.get_all("idempotency-key").iter();
    let key = match (keys.next(), keys.next()) {
        (Some(key), None) => key.to_str().ok().and_then(IdempotencyKey::new),
        _ => None,
    };
    let code = ErrorCode::MalformedRequest;
    let key = key.ok_or_else(|| refuse(code, "idempotency-key", "one_key_required"))?;
    let draft = draft(&body, &trace)?;
    let seen = draft.preview_revision.as_deref();
    let seen = seen.ok_or_else(|| refuse(code, "preview_revision", "required"))?;
    // The browser's headers are read above and go no further.
    let prepared = playground.prepare(&trace, &draft).await?;
    if prepared.preview.revision != seen {
        return Err(refuse(ErrorCode::Conflict, "preview_revision", "stale"));
    }
    if let Some(reason) = prepared.preview.blocked {
        return Err(refuse(ErrorCode::BudgetExceeded, "cap", reason));
    }
    let submitted =
        serde_json::to_vec(&draft).map_err(|_| LocalError::new(ErrorCode::Internal, &trace))?;
    let keyed = Keyed {
        key,
        fingerprint: Fingerprint::of(&[b"playground", &submitted]),
    };
    let sent = prepared.messages.send(
        identity.caller(),
        trace.clone(),
        prepared.headers,
        prepared.accepted,
        Some(keyed),
    );
    match sent.await {
        // The provider refusing the gateway's credential must not read to the
        // browser as the end of its session.
        Ok(reply) => {
            let mut response = respond(reply);
            if response.status() == StatusCode::UNAUTHORIZED {
                *response.status_mut() = StatusCode::BAD_GATEWAY;
            }
            Ok(response)
        }
        Err(Unsent::Refused(error)) => Err(LocalError(error)),
        Err(Unsent::Submitted(earlier)) => {
            let error = RunError::new(ErrorCode::Conflict, trace)
                .with_field("idempotency-key", "already_submitted");
            let body = json!({ "error": error.safe(), "earlier_trace_id": earlier });
            Ok((StatusCode::CONFLICT, no_store(body)).into_response())
        }
    }
}

/// The routes to mount under `/zipthink/v1`, for the browser only.
pub fn playground_routes(playground: Arc<Playground>) -> Router {
    Router::new()
        .route("/playground", get(targets))
        .route("/playground/preview", post(preview))
        .route("/playground/runs", post(run))
        // Room for the JSON escapes of the longest draft.
        .layer(DefaultBodyLimit::max(2 * MAX_DRAFT_BYTES))
        .with_state(playground)
}
