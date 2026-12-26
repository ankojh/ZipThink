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

use http::{HeaderMap, header};
use tokio::sync::Mutex;
use zipthink_core::{
    AuditId, Clock, ErrorCode, EvidenceRef, FieldError, InstallationConfig, PrincipalId, ProjectId,
    ReasonCode, StoreError,
    capability::Registry,
    config::Connection,
    policy::{Alias, EffectivePolicy, Mode, PartialPolicy, Storage, Strategy, compile_policy},
};
use zipthink_eval::gates::EvidenceKey;
use zipthink_store::{ActivePointer, PolicyEvent, PolicyRevision, SqliteStore};

use crate::promotion::{Declined, Promotion, Promotions};

/// The policy of a request that names none.
pub(crate) const DEFAULT_ID: &str = "default";
const MAX_ID: usize = 64;
/// The longest document the parser takes.
const MAX_DOCUMENT_BYTES: usize = 64 * 1024;

/// An active policy: its snapshot, or why it no longer compiles.
type Slot = Result<Arc<EffectivePolicy>, FieldError>;

/// Why a change or a read was refused. Holds no input value.
pub enum Refused {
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

pub fn invalid(field: &str, reason: &str) -> Refused {
    Refused::Invalid(ErrorCode::MalformedRequest, rejected(field, reason))
}

/// One activation or rollback.
pub struct Change {
    pub rollback: bool,
    pub revision: String,
    pub expected: Option<String>,
    pub evidence: Option<EvidenceRef>,
    pub reason: String,
    pub actor: PrincipalId,
}

/// The project's workload policies.
pub struct Policies {
    pub project: ProjectId,
    /// The installation policy layer, under every workload.
    installation: PartialPolicy,
    /// What applies where no workload policy does.
    pub base: Arc<EffectivePolicy>,
    connections: Vec<Connection>,
    registry: Registry,
    /// Without it nothing that needs approval can be activated.
    promotions: Option<Arc<Promotions>>,
    pub store: Arc<SqliteStore>,
    clock: Arc<dyn Clock>,
    live: RwLock<BTreeMap<String, Slot>>,
    /// Held across a change, from its validation to the new snapshot.
    pub changes: Mutex<()>,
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
            promotions: None,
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
    pub fn select(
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

    pub fn problem(&self, id: &str) -> Option<FieldError> {
        let live = self.live.read().unwrap_or_else(|e| e.into_inner());
        live.get(id).and_then(|slot| slot.clone().err())
    }

    fn load(&self, pointer: &ActivePointer) -> Slot {
        let document = PartialPolicy::from_json(pointer.document.as_bytes())?;
        if document.revision() != pointer.revision {
            return Err(rejected("$", "stored_document_changed"));
        }
        // An approval that has lapsed does not stop the policy from loading:
        // each request is admitted or sent as it came.
        Ok(Arc::new(self.compile(&document)?))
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
    pub async fn stored(&self, id: &str, revision: &str) -> Result<Arc<EffectivePolicy>, Refused> {
        let result = async {
            policy_id(id)?;
            let document = self.document(id, revision).await?;
            let unprocessable = |error| Refused::Invalid(ErrorCode::Unsupported, error);
            let document = PartialPolicy::from_json(document.as_bytes()).map_err(unprocessable)?;
            self.compile(&document).map(Arc::new).map_err(unprocessable)
        };
        result.await
    }

    pub fn needs_approval(effective: &EffectivePolicy) -> bool {
        // The effective values: an inherited active mode counts.
        let policy = effective.policy();
        policy.mode == Mode::Active && policy.strategy != Strategy::Direct
    }

    /// What a stored revision resolves to under the installation policy.
    pub async fn effective(&self, id: &str, revision: &str) -> Result<EffectivePolicy, Refused> {
        let document = self.document(id, revision).await?;
        let document = PartialPolicy::from_json(document.as_bytes()).map_err(|_| Refused::Store)?;
        self.compile(&document)
            .map_err(|field| invalid("revision", &field.reason))
    }

    pub fn with_promotions(mut self, promotions: Arc<Promotions>) -> Self {
        self.promotions = Some(promotions);
        self
    }

    pub fn promotions(&self) -> Option<&Arc<Promotions>> {
        self.promotions.as_ref()
    }

    /// The approval that activating `effective` under `evidence` rests on: the
    /// records, the one named, and what would run.
    fn approval(
        &self,
        id: &str,
        effective: &EffectivePolicy,
        evidence: Option<&EvidenceRef>,
    ) -> Result<(&Arc<Promotions>, String, EvidenceKey), FieldError> {
        let policy = effective.policy();
        if !matches!(policy.strategy, Strategy::Input | Strategy::Adaptive) {
            return Err(rejected("strategy", "strategy_has_no_live_route"));
        }
        let none = || rejected("mode", "promotion_not_approved");
        let promotions = self.promotions.as_ref().ok_or_else(none)?;
        let record = evidence
            .and_then(|e| promotions.get(e.as_str()).ok())
            .ok_or_else(none)?;
        let model = policy.main_model.as_str();
        let model = (model != Alias::REQUESTED).then_some(model);
        let now = promotions.activation_key(&record, id, effective.revision(), model);
        match promotions.blockers(&record, Some(&now)).first() {
            Some(first) => Err(rejected("evidence_id", first)),
            None => Ok((promotions, record.id, now)),
        }
    }

    pub fn read(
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

    pub async fn create(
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

    pub async fn document(&self, id: &str, revision: &str) -> Result<String, Refused> {
        let found = self.store.policy_document(&self.project, id, revision);
        found.await?.ok_or(Refused::NotFound)
    }

    /// Activation and rollback: the same checks, the same single write.
    pub async fn change(&self, id: &str, change: Change) -> Result<String, Refused> {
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
        let approval = match Self::needs_approval(&effective) {
            true => Some(
                self.approval(id, &effective, change.evidence.as_ref())
                    .map_err(unprocessable)?,
            ),
            false => None,
        };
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
        let written = match approval {
            None => {
                let store = &self.store;
                store
                    .activate_policy(&self.project, id, change.expected, event)
                    .await
            }
            Some((promotions, record, now)) => {
                let (revision, expected) = (&event.revision, change.expected.as_deref());
                let row = promotions
                    .activation_row(&record, revision, expected, &event.actor)
                    .map_err(|_| Refused::Store)?;
                let guard = promotions.guard(&record, now);
                let written = self
                    .store
                    .activate_promoted(&self.project, id, change.expected, event, row, guard)
                    .await;
                promotions.refresh().await?;
                if written.is_ok() {
                    promotions.restarted(&record);
                }
                written
            }
        };
        match written {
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

    /// Withdraws an approval after a critical event. Memory first, so that no
    /// further request is optimized even if the write fails; then the record,
    /// and the pointer back to a rollback target that needs no approval.
    pub async fn withdraw(
        &self,
        record_id: &str,
        reason: &str,
        actor: &PrincipalId,
    ) -> Result<(), Declined> {
        let promotions = self.promotions.as_ref().ok_or(Declined::NotFound)?;
        let record = promotions.get(record_id)?;
        promotions.mark_withdrawn(record_id, reason);
        let _held = self.changes.lock().await;
        let actor = String::from(actor.clone());
        let row = promotions.withdrawal_row(record_id, reason, &actor)?;
        let workload = record.plan.key.workload.clone();
        let rollback = self.rollback_of(&record, reason, actor).await;
        self.store
            .withdraw_promotion(&self.project, row, rollback)
            .await?;
        promotions.refresh().await?;
        self.refresh(&workload).await?;
        Ok(())
    }

    /// The pointer move of a withdrawal, if the target can be served without
    /// approval.
    async fn rollback_of(
        &self,
        record: &Promotion,
        reason: &str,
        actor: String,
    ) -> Option<(String, String, PolicyEvent)> {
        let cohort = record.cohort.as_ref()?;
        let workload = record.plan.key.workload.clone();
        let target = cohort.rollback.clone()?;
        let document = self.document(&workload, &target).await.ok()?;
        let document = PartialPolicy::from_json(document.as_bytes()).ok()?;
        let effective = self.compile(&document).ok()?;
        if Self::needs_approval(&effective) {
            return None;
        }
        let event = PolicyEvent {
            audit_id: AuditId::generate().ok()?.into(),
            action: "rollback".into(),
            revision: target,
            previous: None,
            effective_revision: effective.revision().into(),
            evidence_id: Some(record.id.clone()),
            actor,
            reason_code: reason.into(),
            at_unix_ms: self.now().ok()?,
        };
        Some((workload, cohort.revision.clone(), event))
    }

    /// Reads the pointer behind all queued writes and serves what it names. On
    /// failure the last snapshot stays.
    pub async fn refresh(&self, id: &str) -> Result<Option<ActivePointer>, StoreError> {
        let pointer = self.store.settled_policy(&self.project, id).await?;
        self.install(id, pointer.as_ref().map(|p| self.load(p)));
        Ok(pointer)
    }
}

pub fn policy_id(id: &str) -> Result<(), Refused> {
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
    if (1..=MAX_ID).contains(&id.len()) && id.bytes().all(allowed) {
        Ok(())
    } else {
        Err(invalid("id", "invalid_id"))
    }
}

/// A short lower-case code, so that no sentence or key passes as a reason.
pub fn reason_code(given: Option<&str>) -> Result<String, Refused> {
    let code = given.unwrap_or("operator_request");
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    if code.len() <= MAX_ID && code.bytes().all(allowed) && ReasonCode::new(code).is_ok() {
        Ok(code.into())
    } else {
        Err(invalid("reason_code", "invalid_value"))
    }
}
