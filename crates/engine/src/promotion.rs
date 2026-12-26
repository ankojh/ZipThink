//! Which workloads may be served by the optimized route, and for which tasks.
//!
//! A promotion record is the fold of its stored rows. A request reads that fold
//! from memory, never the database. A withdrawal takes effect in memory before
//! it is written, and stays if the write fails.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock, RwLock},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zipthink_core::{
    Clock, Fingerprint, NativeEnvelope, ProjectId, StoreError,
    capability::{NativeFeatures, Registry},
    config::Connection,
};
use zipthink_eval::{
    gates::{
        Attestation, Decision, EvidenceKey, Record, SamplePlan, Study, assess, scorer_revision,
        source_revision,
    },
    metrics::Evidence,
};
use zipthink_store::{PromotionRow, SqliteStore};

/// Runs of one arm that are needed, and kept, to judge a cohort.
const MIN_SAMPLES: usize = 10;
const MAX_SAMPLES: usize = 1_000;
const BASIS_POINTS: u32 = 10_000;

/// The revision of what turns a request into the one that is sent.
pub fn adapter_revision() -> String {
    // Asked for on every request of a promoted workload.
    static REVISION: LazyLock<String> = LazyLock::new(|| {
        let mut sources: Vec<&[u8]> = vec![
            include_bytes!("messages.rs"),
            include_bytes!("dialect.rs"),
            include_bytes!("../../runtime/src/input.rs"),
        ];
        sources.extend(zipthink_context::SOURCES);
        source_revision(&sources)
    });
    REVISION.clone()
}

/// The connection live requests are sent on, as configured: before a built-in
/// mock was given an address.
#[derive(Debug, Clone)]
pub struct LiveRoute {
    pub connection: String,
    pub provider: String,
    /// The mock provider inside this process, which spends nothing.
    pub built_in_mock: bool,
    /// The version of its price sheet.
    pub pricing: String,
}

impl LiveRoute {
    pub fn of(connection: &Connection, pricing: &str) -> Self {
        Self {
            connection: connection.alias.as_str().to_owned(),
            provider: connection.provider.as_str().to_owned(),
            built_in_mock: connection.provider.as_str() == "mock" && connection.base_url.is_none(),
            pricing: pricing.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cohort {
    /// The stored policy revision that was activated.
    pub revision: String,
    pub basis_points: u32,
    pub started_at_unix_ms: u64,
    /// What was active before, or `None` for the installation policy.
    pub rollback: Option<String>,
    /// Why growth stopped and every task went back to the direct route.
    pub paused: Option<String>,
    /// The order of activations: the latest one for a workload counts.
    #[serde(skip)]
    order: usize,
}

/// One record as its rows make it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Promotion {
    pub id: String,
    pub plan: SamplePlan,
    /// The stored policy revision the plan names.
    pub document_revision: String,
    pub job_id: Option<String>,
    pub evidence: Option<Evidence>,
    pub studies: Vec<Study>,
    pub attested: Vec<Attestation>,
    pub invalidated: Option<String>,
    pub cohort: Option<Cohort>,
}

impl Promotion {
    pub fn decision(&self) -> Option<Decision> {
        self.evidence
            .map(|_| assess(&self.plan, &self.studies, &self.attested))
    }

    pub fn record(&self) -> Record {
        Record {
            plan: self.plan.clone(),
            evidence: self.evidence,
            decision: self.decision(),
            invalidated: self.invalidated.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Planned {
    document_revision: String,
    plan: SamplePlan,
}

#[derive(Serialize, Deserialize)]
struct Attached {
    job_id: String,
    evidence: Evidence,
    studies: Vec<Study>,
}

fn fold(rows: &[PromotionRow]) -> BTreeMap<String, Promotion> {
    let mut found: BTreeMap<String, Promotion> = BTreeMap::new();
    for (order, row) in rows.iter().enumerate() {
        let body = || serde_json::from_str::<Value>(&row.body).unwrap_or_default();
        if row.kind == "planned" {
            if let Ok(planned) = serde_json::from_str::<Planned>(&row.body) {
                found.insert(
                    row.record_id.clone(),
                    Promotion {
                        id: row.record_id.clone(),
                        plan: planned.plan,
                        document_revision: planned.document_revision,
                        job_id: None,
                        evidence: None,
                        studies: Vec::new(),
                        attested: Vec::new(),
                        invalidated: None,
                        cohort: None,
                    },
                );
            }
            continue;
        }
        let Some(record) = found.get_mut(&row.record_id) else {
            continue;
        };
        let text = |field: &str| body()[field].as_str().map(str::to_owned);
        match row.kind.as_str() {
            "attached" if record.job_id.is_none() => {
                if let Ok(attached) = serde_json::from_str::<Attached>(&row.body) {
                    record.job_id = Some(attached.job_id);
                    record.evidence = Some(attached.evidence);
                    record.studies = attached.studies;
                }
            }
            "attested" => {
                if let Ok(attestation) = serde_json::from_str::<Attestation>(&row.body) {
                    record.attested.retain(|a| a.drill != attestation.drill);
                    record.attested.push(attestation);
                }
            }
            "invalidated" => {
                let why = text("reason").unwrap_or_else(|| "invalidated".into());
                record.invalidated.get_or_insert(why);
            }
            "activated" => {
                let basis_points = body()["basis_points"].as_u64().unwrap_or(0);
                record.cohort = Some(Cohort {
                    revision: text("revision").unwrap_or_default(),
                    basis_points: u32::try_from(basis_points).unwrap_or(0),
                    started_at_unix_ms: u64::try_from(row.at_unix_ms).unwrap_or(0),
                    rollback: text("rollback"),
                    paused: None,
                    order,
                });
            }
            "grown" => {
                if let (Some(cohort), Some(to)) =
                    (&mut record.cohort, body()["basis_points"].as_u64())
                {
                    cohort.basis_points = u32::try_from(to).unwrap_or(0);
                    cohort.started_at_unix_ms = u64::try_from(row.at_unix_ms).unwrap_or(0);
                }
            }
            "paused" => {
                if let Some(cohort) = &mut record.cohort {
                    cohort.paused = text("reason");
                }
            }
            _ => {}
        }
    }
    found
}

/// What one live request is, for admission.
pub struct Ask<'a> {
    pub workload: &'a str,
    /// The effective revision of the workload policy, before request headers.
    pub policy_revision: &'a str,
    /// The model that will be sent.
    pub model: &'a str,
    pub native: &'a NativeEnvelope,
    pub task: Option<&'a str>,
    pub bypass: bool,
}

/// A request of a promoted workload. `refused` is why it goes as it came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    pub record_id: String,
    pub refused: Option<&'static str>,
}

/// How one run of a promoted workload went.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub optimized: bool,
    pub latency_ms: u64,
    /// `None` when the charge is not known.
    pub cost_nanos: Option<u64>,
}

#[derive(Default)]
struct Samples {
    optimized: Vec<Sample>,
    direct: Vec<Sample>,
}

#[derive(Default)]
struct Memory {
    /// How many rows `records` was made from. Rows are only ever added.
    rows: usize,
    records: BTreeMap<String, Promotion>,
    /// Withdrawn or paused here, whether or not that was written.
    withdrawn: BTreeMap<String, String>,
    paused: BTreeMap<String, String>,
    /// Since the last activation or growth, in this process.
    samples: BTreeMap<String, Samples>,
}

/// Why a promotion step was refused. Holds no input value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Declined {
    NotFound,
    Store,
    Rule(&'static str, &'static str),
}

impl From<StoreError> for Declined {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Conflict => Self::Rule("record", "changed_meanwhile"),
            _ => Self::Store,
        }
    }
}

/// The project's promotion records, and the route they are about.
pub struct Promotions {
    pub project: ProjectId,
    pub route: LiveRoute,
    registry: Registry,
    store: Arc<SqliteStore>,
    clock: Arc<dyn Clock>,
    memory: RwLock<Memory>,
}

impl Promotions {
    pub async fn open(
        project: ProjectId,
        route: LiveRoute,
        registry: Registry,
        store: Arc<SqliteStore>,
        clock: Arc<dyn Clock>,
    ) -> Result<Arc<Self>, StoreError> {
        let promotions = Self {
            project,
            route,
            registry,
            store,
            clock,
            memory: RwLock::default(),
        };
        promotions.refresh().await?;
        Ok(Arc::new(promotions))
    }

    fn memory(&self) -> std::sync::RwLockReadGuard<'_, Memory> {
        self.memory.read().unwrap_or_else(|e| e.into_inner())
    }

    fn memory_mut(&self) -> std::sync::RwLockWriteGuard<'_, Memory> {
        self.memory.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads the rows behind all queued writes.
    pub async fn refresh(&self) -> Result<(), StoreError> {
        let rows = self.store.promotion_rows(&self.project).await?;
        let mut memory = self.memory_mut();
        // Another refresh may have read more rows and got here first.
        if rows.len() >= memory.rows {
            memory.rows = rows.len();
            memory.records = fold(&rows);
        }
        Ok(())
    }

    pub fn now(&self) -> Result<u64, Declined> {
        let at = self.clock.now().map_err(|_| Declined::Store)?;
        Ok(at.unix_ms)
    }

    /// The model as evidence names it.
    pub fn pin(&self, model: &str) -> String {
        let pinned = self.registry.pin(&self.route.provider, model);
        pinned.unwrap_or(model).to_owned()
    }

    fn overlay(memory: &Memory, mut record: Promotion) -> Promotion {
        if let Some(why) = memory.withdrawn.get(&record.id) {
            record.invalidated.get_or_insert_with(|| why.clone());
        }
        if let (Some(cohort), Some(why)) = (&mut record.cohort, memory.paused.get(&record.id)) {
            cohort.paused.get_or_insert_with(|| why.clone());
        }
        record
    }

    pub fn list(&self) -> Vec<Promotion> {
        let memory = self.memory();
        let records = memory.records.values().cloned();
        records.map(|r| Self::overlay(&memory, r)).collect()
    }

    pub fn get(&self, id: &str) -> Result<Promotion, Declined> {
        let memory = self.memory();
        let record = memory.records.get(id).cloned().ok_or(Declined::NotFound)?;
        Ok(Self::overlay(&memory, record))
    }

    /// What would run now for this record's workload, apart from the model,
    /// features and policy revision, which each request or activation brings.
    fn now_key(&self, plan: &SamplePlan) -> EvidenceKey {
        EvidenceKey {
            project: self.project.as_str().to_owned(),
            connection: self.route.connection.clone(),
            pricing: self.route.pricing.clone(),
            adapter: adapter_revision(),
            scorer: scorer_revision(),
            ..plan.key.clone()
        }
    }

    /// Why the record does not approve `record.plan.key.workload` as things are
    /// now. Empty means it does.
    pub fn blockers(&self, record: &Promotion, now: Option<&EvidenceKey>) -> Vec<String> {
        let at = self.now().unwrap_or(u64::MAX);
        let current = self.now_key(&record.plan);
        let now = now.unwrap_or(&current);
        record.record().blockers(now, self.route.built_in_mock, at)
    }

    /// The key that activating `policy_revision` of `workload` asks for.
    pub fn activation_key(
        &self,
        record: &Promotion,
        workload: &str,
        policy_revision: &str,
        model: Option<&str>,
    ) -> EvidenceKey {
        let mut now = self.now_key(&record.plan);
        now.workload = workload.to_owned();
        now.policy_revision = policy_revision.to_owned();
        if let Some(model) = model {
            now.models.insert("main".into(), self.pin(model));
        }
        now
    }

    /// Admission of one request, from memory. `Err` is why the original request
    /// is sent with no record to watch.
    pub fn admit(&self, ask: &Ask<'_>) -> Result<Admitted, &'static str> {
        let memory = self.memory();
        let latest = memory
            .records
            .values()
            .filter(|r| r.plan.key.workload == ask.workload)
            .filter_map(|r| Some((r.cohort.as_ref()?.order, r)))
            .max_by_key(|(order, _)| *order);
        let Some((_, record)) = latest else {
            return Err("promotion_not_approved");
        };
        let record = Self::overlay(&memory, record.clone());
        drop(memory);
        let mut now = self.now_key(&record.plan);
        now.policy_revision = ask.policy_revision.to_owned();
        now.models = [("main".to_owned(), self.pin(ask.model))].into();
        let features = NativeFeatures::of(ask.native);
        let Some(features) = features.features() else {
            return Err("unsupported_request");
        };
        let used: BTreeSet<String> = features.iter().map(|f| f.as_str().to_owned()).collect();
        if !used.is_subset(&record.plan.key.features) {
            now.features = used;
        }
        let blocked = self.blockers(&record, Some(&now));
        let refused = if ask.bypass {
            Some("bypass")
        } else if let Some(first) = blocked.first() {
            Some(code(first))
        } else {
            let cohort = record.cohort.as_ref();
            match (cohort, ask.task) {
                (Some(c), _) if c.paused.is_some() => Some("cohort_paused"),
                (_, None) => Some("no_task"),
                (Some(c), Some(task)) if bucket(&self.project, task) < c.basis_points => None,
                _ => Some("outside_cohort"),
            }
        };
        Ok(Admitted {
            record_id: record.id,
            refused,
        })
    }

    /// Whether an admitted request may still be optimized.
    pub fn still(&self, record_id: &str) -> bool {
        let memory = self.memory();
        !memory.withdrawn.contains_key(record_id)
            && !memory.paused.contains_key(record_id)
            && memory
                .records
                .get(record_id)
                .is_some_and(|r| r.invalidated.is_none())
    }

    fn row(
        &self,
        id: &str,
        kind: &str,
        body: Value,
        actor: &str,
    ) -> Result<PromotionRow, Declined> {
        Ok(PromotionRow {
            record_id: id.to_owned(),
            kind: kind.to_owned(),
            body: body.to_string(),
            actor: actor.to_owned(),
            at_unix_ms: i64::try_from(self.now()?).map_err(|_| Declined::Store)?,
        })
    }

    pub(crate) fn activation_row(
        &self,
        id: &str,
        revision: &str,
        rollback: Option<&str>,
        actor: &str,
    ) -> Result<PromotionRow, Declined> {
        let basis_points = self.get(id)?.plan.cohort_basis_points;
        let body = json!({
            "revision": revision,
            "basis_points": basis_points,
            "rollback": rollback,
        });
        self.row(id, "activated", body, actor)
    }

    /// A guard that judges the rows as the writing transaction reads them.
    pub(crate) fn guard(
        self: &Arc<Self>,
        id: &str,
        now: EvidenceKey,
    ) -> zipthink_store::PromotionGuard {
        let (this, id) = (self.clone(), id.to_owned());
        Box::new(move |rows| {
            fold(rows).remove(&id).is_some_and(|record| {
                let record = Self::overlay(&this.memory(), record);
                this.blockers(&record, Some(&now)).is_empty()
            })
        })
    }

    /// A new activation starts its cohort over: what was counted and what
    /// paused it belong to the one before.
    pub(crate) fn restarted(&self, id: &str) {
        let mut memory = self.memory_mut();
        memory.samples.remove(id);
        memory.paused.remove(id);
    }

    async fn append(
        &self,
        row: PromotionRow,
        guard: zipthink_store::PromotionGuard,
    ) -> Result<(), Declined> {
        self.store
            .append_promotion(&self.project, row, guard)
            .await?;
        Ok(self.refresh().await?)
    }

    /// Freezes a plan before its cases are run.
    pub async fn plan(
        &self,
        id: &str,
        document_revision: &str,
        plan: SamplePlan,
        actor: &str,
    ) -> Result<(), Declined> {
        let planned = Planned {
            document_revision: document_revision.to_owned(),
            plan,
        };
        let body = serde_json::to_value(planned).map_err(|_| Declined::Store)?;
        let row = self.row(id, "planned", body, actor)?;
        self.append(row, Box::new(|_| true)).await
    }

    /// Attaches the one study of a record. A second job is refused, so that
    /// results cannot be picked.
    pub async fn attach(
        &self,
        id: &str,
        job_id: String,
        evidence: Evidence,
        studies: Vec<Study>,
        actor: &str,
    ) -> Result<(), Declined> {
        self.get(id)?;
        let attached = Attached {
            job_id,
            evidence,
            studies,
        };
        let body = serde_json::to_value(attached).map_err(|_| Declined::Store)?;
        let row = self.row(id, "attached", body, actor)?;
        let wanted = id.to_owned();
        let once: zipthink_store::PromotionGuard = Box::new(move |rows| {
            let mut mine = rows.iter().filter(|r| r.record_id == wanted);
            !mine.any(|r| r.kind == "attached")
        });
        self.append(row, once).await.map_err(|error| match error {
            Declined::Rule(..) => Declined::Rule("job_id", "already_attached"),
            other => other,
        })
    }

    pub async fn attest(&self, id: &str, attestation: Attestation) -> Result<(), Declined> {
        self.get(id)?;
        let actor = attestation.actor.clone();
        let body = serde_json::to_value(attestation).map_err(|_| Declined::Store)?;
        let row = self.row(id, "attested", body, &actor)?;
        self.append(row, Box::new(|_| true)).await
    }

    /// Stops the record from approving, in memory, at once.
    pub(crate) fn mark_withdrawn(&self, id: &str, reason: &str) {
        let mut memory = self.memory_mut();
        memory
            .withdrawn
            .entry(id.to_owned())
            .or_insert_with(|| reason.to_owned());
    }

    pub(crate) fn withdrawal_row(
        &self,
        id: &str,
        reason: &str,
        actor: &str,
    ) -> Result<PromotionRow, Declined> {
        self.row(id, "invalidated", json!({ "reason": reason }), actor)
    }

    /// Widens the cohort, only after its window and its sample.
    pub async fn grow(&self, id: &str, basis_points: u32, actor: &str) -> Result<(), Declined> {
        let record = self.get(id)?;
        let refuse = |reason| Err(Declined::Rule("basis_points", reason));
        let Some(cohort) = &record.cohort else {
            return refuse("not_activated");
        };
        if basis_points > BASIS_POINTS || basis_points <= cohort.basis_points {
            return refuse("not_a_larger_share");
        }
        if !self.blockers(&record, None).is_empty() {
            return refuse("approval_not_current");
        }
        if cohort.paused.is_some() {
            return refuse("cohort_paused");
        }
        let until = cohort
            .started_at_unix_ms
            .saturating_add(record.plan.window_ms);
        if self.now()? < until {
            return refuse("window_not_complete");
        }
        let seen = self
            .memory()
            .samples
            .get(id)
            .map_or(0, |s| s.optimized.len());
        if (seen as u64) < record.plan.cohort_runs {
            return refuse("sample_not_complete");
        }
        let row = self.row(id, "grown", json!({ "basis_points": basis_points }), actor)?;
        self.append(row, Box::new(|_| true)).await?;
        self.memory_mut().samples.remove(id);
        Ok(())
    }

    /// Optimized runs counted toward the current window.
    pub fn cohort_runs(&self, id: &str) -> u64 {
        let memory = self.memory();
        memory
            .samples
            .get(id)
            .map_or(0, |s| s.optimized.len() as u64)
    }

    /// Takes one run, and pauses the cohort if latency or cost got worse.
    pub async fn observe(&self, id: &str, sample: Sample) {
        let regression = {
            let mut memory = self.memory_mut();
            let Some(budget) = memory.records.get(id).map(|r| r.plan.p95_budget_ms) else {
                return;
            };
            let samples = memory.samples.entry(id.to_owned()).or_default();
            let arm = if sample.optimized {
                &mut samples.optimized
            } else {
                &mut samples.direct
            };
            if arm.len() == MAX_SAMPLES {
                arm.remove(0);
            }
            arm.push(sample);
            let found = regression(samples, budget);
            match found {
                Some(why) if !memory.paused.contains_key(id) => {
                    memory.paused.insert(id.to_owned(), why.to_owned());
                    Some(why)
                }
                _ => None,
            }
        };
        if let Some(why) = regression
            && let Ok(row) = self.row(id, "paused", json!({ "reason": why }), "prn_gate")
        {
            // Memory already holds it, so a failed write changes nothing here.
            let _ = self.append(row, Box::new(|_| true)).await;
        }
    }
}

/// A blocker as a static reason code.
fn code(reason: &str) -> &'static str {
    const KNOWN: [&str; 16] = [
        "changed_project",
        "changed_workload",
        "changed_models",
        "changed_connection",
        "changed_features",
        "changed_policy_revision",
        "changed_adapter",
        "changed_suite",
        "changed_pricing",
        "changed_scorer",
        "expired",
        "not_metered",
        "gates_failed",
        "gates_inconclusive",
        "critical_failure",
        "restored",
    ];
    let found = KNOWN.into_iter().find(|known| *known == reason);
    found.unwrap_or("approval_withdrawn")
}

/// The task's place among [`BASIS_POINTS`], the same for every request of it.
fn bucket(project: &ProjectId, task: &str) -> u32 {
    let digest = Fingerprint::of(&[project.as_str().as_bytes(), task.as_bytes()]);
    let [a, b, c, d, ..] = *digest.as_bytes();
    u32::from_be_bytes([a, b, c, d]) % BASIS_POINTS
}

fn p95(samples: &[Sample]) -> u64 {
    let mut times: Vec<u64> = samples.iter().map(|s| s.latency_ms).collect();
    times.sort_unstable();
    let rank = (times.len() * 95).div_ceil(100);
    times.get(rank.saturating_sub(1)).copied().unwrap_or(0)
}

/// The mean of the known costs as a fraction.
fn cost(samples: &[Sample]) -> Option<(u128, u128)> {
    let known = samples.iter().filter_map(|s| s.cost_nanos);
    let (sum, count) = known.fold((0, 0), |(s, n), c| (s + u128::from(c), n + 1));
    (count >= MIN_SAMPLES as u128).then_some((sum, count))
}

fn regression(samples: &Samples, budget_ms: u64) -> Option<&'static str> {
    if samples.optimized.len() < MIN_SAMPLES {
        return None;
    }
    let optimized = p95(&samples.optimized);
    if optimized > budget_ms {
        return Some("latency_over_budget");
    }
    if samples.direct.len() >= MIN_SAMPLES && optimized * 10 > p95(&samples.direct) * 12 {
        return Some("latency_regression");
    }
    let (a, b) = (cost(&samples.optimized)?, cost(&samples.direct)?);
    (a.0 * b.1 > b.0 * a.1).then_some("cost_regression")
}
