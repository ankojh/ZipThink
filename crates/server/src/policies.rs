//! Workload policies: immutable revisions of a document that narrows the
//! installation policy, and which of them is active.
//!
//! A request reads the compiled snapshot in memory, never the database. A
//! change validates against the installation as it is now, writes the pointer
//! and its audit event together, and then replaces the snapshot, one change at
//! a time so that memory follows the commits.

use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, Path, State},
    http::{HeaderMap, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use zipthink_core::{
    AuditId, Clock, ErrorCode, EvidenceRef, FieldError, InstallationConfig, PrincipalId, ProjectId,
    Protocol, ReasonCode, RunError, StoreError, TraceId,
    capability::Registry,
    config::Connection,
    policy::{
        Alias, EffectivePolicy, Mode, POLICY_VERSION, PartialPolicy, Storage, Strategy,
        compile_policy,
    },
};
use zipthink_store::{ActivePointer, PolicyEvent, PolicyRevision, SqliteStore};

use crate::{auth::Identity, controls::Controls, error::LocalError};

/// The policy of a request that names none.
const DEFAULT_ID: &str = "default";
const MAX_ID: usize = 64;
const MAX_CHANGE_BYTES: usize = 4096;
/// The longest document the parser takes.
const MAX_DOCUMENT_BYTES: usize = 64 * 1024;

/// What a promotion approval would have to cover.
#[derive(Debug, Clone, Copy)]
pub struct GateAsk<'a> {
    pub workload: &'a str,
    /// The effective main model, `requested` for the client's own.
    pub model: &'a str,
    pub protocol: Protocol,
    /// The effective revision, as runs record it.
    pub policy_revision: &'a str,
}

/// Whether live optimization has passed its promotion gate.
pub trait Gate: Send + Sync {
    fn approves(&self, ask: &GateAsk<'_>) -> bool;
}

/// Nothing is approved until there is evidence to judge.
pub struct DenyAll;

impl Gate for DenyAll {
    fn approves(&self, _: &GateAsk<'_>) -> bool {
        false
    }
}

/// An active policy: its snapshot, or why it no longer compiles.
type Slot = Result<Arc<EffectivePolicy>, FieldError>;

/// Why a change or a read was refused. Holds no input value.
enum Refused {
    Invalid(ErrorCode, FieldError),
    /// The pointer is not where the caller thought. Holds where it is.
    Stale(Option<String>),
    NotFound,
    Store,
}

impl From<StoreError> for Refused {
    fn from(_: StoreError) -> Self {
        Self::Store
    }
}

fn rejected(field: &str, reason: &str) -> FieldError {
    FieldError {
        field: field.into(),
        reason: reason.into(),
    }
}

fn invalid(field: &str, reason: &str) -> Refused {
    Refused::Invalid(ErrorCode::MalformedRequest, rejected(field, reason))
}

struct Change {
    rollback: bool,
    revision: String,
    expected: Option<String>,
    evidence: Option<EvidenceRef>,
    reason: String,
    actor: PrincipalId,
}

/// The project's workload policies.
pub struct Policies {
    project: ProjectId,
    /// The installation policy layer, under every workload.
    installation: PartialPolicy,
    /// What applies where no workload policy does.
    base: Arc<EffectivePolicy>,
    connections: Vec<Connection>,
    registry: Registry,
    gate: Box<dyn Gate>,
    store: Arc<SqliteStore>,
    clock: Arc<dyn Clock>,
    live: RwLock<BTreeMap<String, Slot>>,
    /// Held across a change, from its validation to the new snapshot.
    changes: Mutex<()>,
}

impl Policies {
    /// Compiles every active policy against this installation. One that no
    /// longer compiles is kept as refused.
    pub async fn open(
        config: &InstallationConfig,
        registry: Registry,
        store: Arc<SqliteStore>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, StoreError> {
        let pointers = store.active_policies(&config.project).await?;
        let policies = Self {
            project: config.project.clone(),
            installation: config.policy.clone(),
            base: Arc::new(config.effective_policy().clone()),
            connections: config.connections.clone(),
            registry,
            gate: Box::new(DenyAll),
            store,
            clock,
            live: RwLock::default(),
            changes: Mutex::new(()),
        };
        for pointer in pointers {
            policies.install(&pointer.policy_id, Some(policies.load(&pointer)));
        }
        Ok(policies)
    }

    /// The snapshot for a request that names `named`, or no policy. An unknown
    /// name is refused, never replaced by another policy.
    pub(crate) fn select(
        &self,
        named: Option<&str>,
    ) -> Result<Arc<EffectivePolicy>, (ErrorCode, &'static str)> {
        let live = self.live.read().unwrap_or_else(|e| e.into_inner());
        match live.get(named.unwrap_or(DEFAULT_ID)) {
            Some(Ok(policy)) => Ok(policy.clone()),
            Some(Err(_)) => Err((ErrorCode::Unsupported, "stored_policy_not_valid")),
            None if named.is_none() => Ok(self.base.clone()),
            None => Err((ErrorCode::MalformedRequest, "unknown_policy")),
        }
    }

    fn install(&self, id: &str, slot: Option<Slot>) {
        let mut live = self.live.write().unwrap_or_else(|e| e.into_inner());
        match slot {
            Some(slot) => live.insert(id.to_owned(), slot),
            None => live.remove(id),
        };
    }

    fn problem(&self, id: &str) -> Option<FieldError> {
        let live = self.live.read().unwrap_or_else(|e| e.into_inner());
        live.get(id).and_then(|slot| slot.clone().err())
    }

    fn load(&self, pointer: &ActivePointer) -> Slot {
        let document = PartialPolicy::from_json(pointer.document.as_bytes())?;
        if document.revision() != pointer.revision {
            return Err(rejected("$", "stored_document_changed"));
        }
        let effective = self.compile(&document)?;
        self.gated(&pointer.policy_id, &effective)?;
        Ok(Arc::new(effective))
    }

    /// The document over the installation policy, refusing whatever could not
    /// be honoured for one workload or served by a configured connection.
    fn compile(&self, document: &PartialPolicy) -> Result<EffectivePolicy, FieldError> {
        // Storage is opened once, at start, for the whole installation.
        let installed = self.base.policy().storage;
        if document.storage == Some(Storage::None) && installed != Storage::None {
            let reason = "set_for_the_whole_installation";
            return Err(rejected("privacy.storage", reason));
        }
        let named = document.allowed_connections.iter().flatten();
        let mut named = named.map(|alias| self.connections.iter().any(|c| &c.alias == alias));
        if !named.all(|known| known) {
            let field = "privacy.allowed_connections";
            return Err(rejected(field, "unknown_connection"));
        }
        let none = PartialPolicy::default();
        let effective = compile_policy(&self.installation, &none, document, &none)?;
        let models = [
            ("models.main", &document.main_model),
            ("models.compressor", &document.compressor_model),
            ("models.renderer", &document.renderer_model),
        ];
        let listed = document.allowed_models.iter().flatten();
        let models = models
            .into_iter()
            .filter_map(|(field, model)| Some((field, model.as_ref()?)))
            .chain(listed.map(|model| ("models.allowed", model)));
        for (field, model) in models {
            if model.is_model() && !self.served(&effective, model) {
                return Err(rejected(field, "model_unavailable"));
            }
        }
        Ok(effective)
    }

    /// Whether an allowed connection lists the model or what it pins to.
    fn served(&self, policy: &EffectivePolicy, model: &Alias) -> bool {
        let allowed = &policy.policy().allowed_connections;
        self.connections
            .iter()
            .filter(|c| allowed.contains(&c.alias))
            .any(|c| {
                let pin = |name| self.registry.pin(c.provider.as_str(), name);
                c.models.iter().any(|listed| {
                    listed == model
                        || pin(listed.as_str()) == Some(model.as_str())
                        || pin(model.as_str()) == Some(listed.as_str())
                })
            })
    }

    /// A stored revision compiled for a preview, active or not. It passes no
    /// gate, so only the planner may see it.
    pub(crate) async fn stored(
        &self,
        id: &str,
        revision: &str,
        trace: &TraceId,
    ) -> Result<Arc<EffectivePolicy>, Response> {
        let result = async {
            policy_id(id)?;
            let document = self.document(id, revision).await?;
            let unprocessable = |error| Refused::Invalid(ErrorCode::Unsupported, error);
            let document = PartialPolicy::from_json(document.as_bytes()).map_err(unprocessable)?;
            self.compile(&document).map(Arc::new).map_err(unprocessable)
        };
        result.await.map_err(|refused| refusal(trace, refused))
    }

    fn needs_approval(effective: &EffectivePolicy) -> bool {
        // The effective values: an inherited active mode counts.
        let policy = effective.policy();
        policy.mode == Mode::Active && policy.strategy != Strategy::Direct
    }

    fn gated(&self, id: &str, effective: &EffectivePolicy) -> Result<(), FieldError> {
        let ask = GateAsk {
            workload: id,
            model: effective.policy().main_model.as_str(),
            protocol: Protocol::AnthropicMessages,
            policy_revision: effective.revision(),
        };
        if Self::needs_approval(effective) && !self.gate.approves(&ask) {
            return Err(rejected("mode", "promotion_not_approved"));
        }
        Ok(())
    }

    fn read(
        &self,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<(PartialPolicy, EffectivePolicy), Refused> {
        if body.len() > MAX_DOCUMENT_BYTES {
            let error = rejected("body", "too_large");
            return Err(Refused::Invalid(ErrorCode::TooLarge, error));
        }
        let kind = headers.get(header::CONTENT_TYPE);
        let yaml = kind
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("yaml"));
        let document = if yaml {
            PartialPolicy::from_yaml(body)
        } else {
            PartialPolicy::from_json(body)
        };
        let refused = |error| Refused::Invalid(ErrorCode::MalformedRequest, error);
        let document = document.map_err(refused)?;
        let effective = self.compile(&document).map_err(refused)?;
        Ok((document, effective))
    }

    fn now(&self) -> Result<i64, Refused> {
        let at = self.clock.now().map_err(|_| Refused::Store)?;
        i64::try_from(at.unix_ms).map_err(|_| Refused::Store)
    }

    async fn create(
        &self,
        id: &str,
        document: &PartialPolicy,
        reason: String,
        actor: PrincipalId,
    ) -> Result<bool, Refused> {
        let revision = PolicyRevision {
            revision: document.revision(),
            parent: None,
            actor: actor.into(),
            reason_code: reason,
            created_at_unix_ms: self.now()?,
        };
        let stored = self
            .store
            .add_policy_revision(&self.project, id, document.export(), revision);
        Ok(stored.await?)
    }

    async fn document(&self, id: &str, revision: &str) -> Result<String, Refused> {
        let found = self.store.policy_document(&self.project, id, revision);
        found.await?.ok_or(Refused::NotFound)
    }

    /// Activation and rollback: the same checks, the same single write.
    async fn change(&self, id: &str, change: Change) -> Result<String, Refused> {
        let _held = self.changes.lock().await;
        let document = self.document(id, &change.revision).await?;
        if change.rollback
            && !self
                .store
                .policy_was_active(&self.project, id, &change.revision)
                .await?
        {
            return Err(invalid("revision", "never_active"));
        }
        let current = self.refresh(id).await?.map(|p| p.revision);
        if current != change.expected {
            return Err(Refused::Stale(current));
        }
        let unprocessable = |error| Refused::Invalid(ErrorCode::Unsupported, error);
        let document = PartialPolicy::from_json(document.as_bytes()).map_err(unprocessable)?;
        let effective = self.compile(&document).map_err(unprocessable)?;
        self.gated(id, &effective).map_err(unprocessable)?;
        let audit_id: String = AuditId::generate().map_err(|_| Refused::Store)?.into();
        let event = PolicyEvent {
            audit_id: audit_id.clone(),
            action: if change.rollback {
                "rollback".into()
            } else {
                "activate".into()
            },
            revision: change.revision,
            previous: None,
            effective_revision: effective.revision().into(),
            evidence_id: change.evidence.map(Into::into),
            actor: change.actor.into(),
            reason_code: change.reason,
            at_unix_ms: self.now()?,
        };
        let written = self
            .store
            .activate_policy(&self.project, id, change.expected, event);
        match written.await {
            Ok(()) => {
                self.install(id, Some(Ok(Arc::new(effective))));
                Ok(audit_id)
            }
            // The result may be unknown: read it rather than guess.
            Err(error) => match self.refresh(id).await? {
                Some(pointer) if pointer.audit_id == audit_id => Ok(audit_id),
                pointer if error == StoreError::Conflict => {
                    Err(Refused::Stale(pointer.map(|p| p.revision)))
                }
                _ => Err(Refused::Store),
            },
        }
    }

    /// Reads the pointer behind all queued writes and serves what it names. On
    /// failure the last snapshot stays.
    async fn refresh(&self, id: &str) -> Result<Option<ActivePointer>, StoreError> {
        let pointer = self.store.settled_policy(&self.project, id).await?;
        self.install(id, pointer.as_ref().map(|p| self.load(p)));
        Ok(pointer)
    }
}

pub(crate) fn routes() -> Router<Arc<Controls>> {
    Router::new()
        .route("/policies", get(list))
        .route("/policies/{id}", get(show))
        .route("/policies/{id}/validate", post(validate))
        .route("/policies/{id}/revisions", post(create))
        .route("/policies/{id}/export", get(export))
        .route("/policies/{id}/activate", post(activate))
        .route("/policies/{id}/rollback", post(rollback))
}

fn refusal(trace: &TraceId, refused: Refused) -> Response {
    match refused {
        Refused::Invalid(code, field) => {
            LocalError(RunError::new(code, trace.clone()).with_rejected(field)).into_response()
        }
        Refused::Stale(active) => {
            let error =
                LocalError::new(ErrorCode::Conflict, trace).with_field("expected_active", "stale");
            let status = error.0.http_status();
            let body = Json(json!({ "error": error.0.safe(), "active": active }));
            let mut response = body.into_response();
            if let Ok(status) = status.try_into() {
                *response.status_mut() = status;
            }
            response
        }
        Refused::NotFound => LocalError::new(ErrorCode::NotFound, trace).into_response(),
        Refused::Store => LocalError::new(ErrorCode::StoreUnavailable, trace).into_response(),
    }
}

fn answer(trace: &TraceId, result: Result<Value, Refused>) -> Response {
    match result {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(refused) => refusal(trace, refused),
    }
}

fn policy_id(id: &str) -> Result<(), Refused> {
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
    if (1..=MAX_ID).contains(&id.len()) && id.bytes().all(allowed) {
        Ok(())
    } else {
        Err(invalid("id", "invalid_id"))
    }
}

/// A short lower-case code, so that no sentence or key passes as a reason.
fn reason_code(given: Option<&str>) -> Result<String, Refused> {
    let code = given.unwrap_or("operator_request");
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    if code.len() <= MAX_ID && code.bytes().all(allowed) && ReasonCode::new(code).is_ok() {
        Ok(code.into())
    } else {
        Err(invalid("reason_code", "invalid_value"))
    }
}

fn parameter(uri: &Uri, name: &str) -> Option<String> {
    form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

async fn list(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity, &trace)?;
    let result = async {
        #[derive(Serialize)]
        struct Listed {
            id: String,
            active: Option<String>,
            problem: Option<FieldError>,
        }
        let ids = policies.store.policy_ids(&policies.project).await?;
        let listed: Vec<Listed> = ids
            .into_iter()
            .map(|(id, active)| Listed {
                problem: policies.problem(&id),
                id,
                active,
            })
            .collect();
        Ok(json!({
            "version": POLICY_VERSION,
            "installation": policies.base.sources(),
            "policies": listed,
        }))
    };
    Ok(answer(&trace, result.await))
}

async fn show(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity, &trace)?;
    let result = async {
        policy_id(&id)?;
        let (store, project) = (&policies.store, &policies.project);
        let revisions = store.policy_revisions(project, &id).await?;
        if revisions.is_empty() {
            return Err(Refused::NotFound);
        }
        let history = store.policy_history(project, &id).await?;
        Ok(json!({
            "version": POLICY_VERSION,
            "id": id,
            "active": history.first().map(|event| &event.revision),
            "problem": policies.problem(&id),
            "revisions": revisions,
            "history": history,
        }))
    };
    Ok(answer(&trace, result.await))
}

async fn validate(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity, &trace)?;
    let result = policy_id(&id).and_then(|()| {
        let (document, effective) = policies.read(&headers, &body)?;
        Ok(json!({
            "revision": document.revision(),
            "effective_revision": effective.revision(),
            "needs_approval": Policies::needs_approval(&effective),
            "effective": effective.sources(),
            // Canonical, so that an imported file becomes the draft as read here.
            "document": serde_json::from_str::<Value>(&document.export()).ok(),
        }))
    });
    Ok(answer(&trace, result))
}

/// Stores a revision without activating it: a draft, or an import. With
/// `?expected_active=` (empty for none), a caller whose draft started from
/// another active revision is told so before anything is stored.
async fn create(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity, &trace)?;
    let result = async {
        policy_id(&id)?;
        let reason = reason_code(parameter(&uri, "reason_code").as_deref())?;
        let (document, effective) = policies.read(&headers, &body)?;
        let _held = policies.changes.lock().await;
        if let Some(expected) = parameter(&uri, "expected_active") {
            let current = policies.refresh(&id).await?.map(|p| p.revision);
            if current.as_deref().unwrap_or_default() != expected {
                return Err(Refused::Stale(current));
            }
        }
        let created = policies
            .create(&id, &document, reason, identity.principal)
            .await?;
        Ok(json!({
            "revision": document.revision(),
            "created": created,
            "effective_revision": effective.revision(),
        }))
    };
    Ok(answer(&trace, result.await))
}

/// The canonical document of `?revision=`, or of the active one.
async fn export(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    uri: Uri,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity, &trace)?;
    let result = async {
        policy_id(&id)?;
        let revision = match parameter(&uri, "revision") {
            Some(revision) => revision,
            None => {
                let active = policies.store.settled_policy(&policies.project, &id);
                active.await?.ok_or(Refused::NotFound)?.revision
            }
        };
        policies.document(&id, &revision).await
    };
    Ok(match result.await {
        Ok(document) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            document,
        )
            .into_response(),
        Err(refused) => refusal(&trace, refused),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asked {
    revision: String,
    /// `null` means that nothing is active yet.
    expected_active: Option<String>,
    evidence_id: Option<String>,
    reason_code: Option<String>,
}

async fn activate(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity, &trace)?;
    Ok(apply(policies, trace, identity, id, body, false).await)
}

async fn rollback(
    State(controls): State<Arc<Controls>>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity, &trace)?;
    Ok(apply(policies, trace, identity, id, body, true).await)
}

async fn apply(
    policies: Arc<Policies>,
    trace: TraceId,
    identity: Identity,
    id: String,
    body: Bytes,
    rollback: bool,
) -> Response {
    let result = async {
        policy_id(&id)?;
        let asked: Asked = Some(body)
            .filter(|body| body.len() <= MAX_CHANGE_BYTES)
            .and_then(|body| serde_json::from_slice(&body).ok())
            .ok_or_else(|| invalid("body", "not_an_activation"))?;
        // Only a reference is kept: nothing else passes as one.
        let evidence = match asked.evidence_id {
            None => None,
            Some(given) => Some(
                EvidenceRef::new(given)
                    .ok()
                    .filter(|e| e.as_str().starts_with("evd_"))
                    .ok_or_else(|| invalid("evidence_id", "invalid_id"))?,
            ),
        };
        let change = Change {
            rollback,
            reason: reason_code(asked.reason_code.as_deref())?,
            revision: asked.revision,
            expected: asked.expected_active,
            evidence,
            actor: identity.principal,
        };
        let revision = change.revision.clone();
        // Runs to its end even if the caller goes away, so that the snapshot
        // and the record stay together.
        let changed = tokio::spawn(async move { policies.change(&id, change).await });
        let audit_id = changed.await.unwrap_or(Err(Refused::Store))?;
        Ok(json!({ "active": revision, "audit_id": audit_id }))
    };
    let result = result.await;
    answer(&trace, result)
}
