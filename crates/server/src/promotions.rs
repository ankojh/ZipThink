//! The `/promotions` routes. The server derives every number, key and decision:
//! a client names a plan, a job or an event, and reads what was concluded.

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Extension, Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use zipthink_core::{EvidenceRef, JobId, TraceId, policy::Strategy};
use zipthink_engine::{
    Controls, Declined, Policies, PolicyRefused as Refused, Promotion, Promotions,
    adapter_revision, invalid, policy_id, reason_code,
};
use zipthink_eval::{
    cases::TaskProfile,
    gates::{
        Attestation, DRILLS, EvidenceKey, SamplePlan, Study, families_needed, scorer_revision,
    },
    jobs::{JobMode, JobState, Jobs},
};

use crate::{auth::Identity, error::LocalError, policies::refusal};

const MAX_BODY_BYTES: usize = 4096;
const DAY_MS: u64 = 86_400_000;

type Shared = (Arc<Controls>, Arc<Jobs>);

pub fn promotion_routes(controls: Arc<Controls>, jobs: Arc<Jobs>) -> Router {
    Router::new()
        .route("/promotions", get(list).post(plan))
        .route("/promotions/{id}", get(show))
        .route("/promotions/{id}/job", post(attach))
        .route("/promotions/{id}/attestations", post(attest))
        .route("/promotions/{id}/critical", post(critical))
        .route("/promotions/{id}/grow", post(grow))
        .with_state((controls, jobs))
}

fn declined(declined: Declined) -> Refused {
    match declined {
        Declined::NotFound => Refused::NotFound,
        Declined::Store => Refused::Store,
        Declined::Rule(field, reason) => invalid(field, reason),
    }
}

fn asked<T: DeserializeOwned>(body: &Bytes) -> Result<T, Refused> {
    Some(body)
        .filter(|body| body.len() <= MAX_BODY_BYTES)
        .and_then(|body| serde_json::from_slice(body).ok())
        .ok_or_else(|| invalid("body", "not_understood"))
}

fn answer(trace: &TraceId, result: Result<Value, Refused>) -> Response {
    match result {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(refused) => refusal(trace, refused),
    }
}

fn promotions(policies: &Policies) -> Result<&Arc<Promotions>, Refused> {
    policies.promotions().ok_or(Refused::NotFound)
}

/// One record as both the screen and the command line show it.
async fn shown(
    policies: &Policies,
    promotions: &Promotions,
    record: Promotion,
) -> Result<Value, Refused> {
    let workload = &record.plan.key.workload;
    let pointer = policies.store.settled_policy(&policies.project, workload);
    let pointer = pointer.await?.map(|p| p.revision);
    let active = record.cohort.as_ref().is_some_and(|c| {
        record.invalidated.is_none() && pointer.as_deref() == Some(c.revision.as_str())
    });
    let cohort = record.cohort.as_ref().map(|cohort| {
        let mut shown = json!(cohort);
        shown["runs"] = json!(promotions.cohort_runs(&record.id));
        shown
    });
    Ok(json!({
        "id": record.id,
        "policy_id": workload,
        "revision": record.document_revision,
        "plan": record.plan,
        "job_id": record.job_id,
        "evidence": record.evidence,
        "studies": record.studies,
        "decision": record.decision(),
        "attested": record.attested,
        "invalidated": record.invalidated,
        "blockers": promotions.blockers(&record, None),
        "cohort": cohort,
        "active": active,
    }))
}

async fn list(
    State((controls, _)): State<Shared>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        let promotions = promotions(&policies)?;
        let mut records = Vec::new();
        for record in promotions.list() {
            records.push(shown(&policies, promotions, record).await?);
        }
        Ok(json!({ "promotions": records, "drills": DRILLS }))
    };
    Ok(answer(&trace, result.await))
}

async fn show(
    State((controls, _)): State<Shared>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        let promotions = promotions(&policies)?;
        let record = promotions.get(&id).map_err(declined)?;
        shown(&policies, promotions, record).await
    };
    Ok(answer(&trace, result.await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    policy_id: String,
    revision: String,
    /// The model the workload's requests name.
    main_model: String,
    population: TaskProfile,
    suite_digest: String,
    variant: String,
    pilot_discordance_basis_points: u32,
    p95_budget_ms: u64,
    expires_in_days: u32,
    cohort_basis_points: u32,
    window_ms: u64,
    cohort_runs: u64,
}

async fn plan(
    State((controls, jobs)): State<Shared>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        let promotions = promotions(&policies)?;
        let asked: Plan = asked(&body)?;
        policy_id(&asked.policy_id)?;
        if !(1..=365).contains(&asked.expires_in_days) {
            return Err(invalid("expires_in_days", "out_of_range"));
        }
        if !(1..=10_000).contains(&asked.cohort_basis_points) {
            return Err(invalid("cohort_basis_points", "out_of_range"));
        }
        for (field, value) in [
            ("cohort_runs", asked.cohort_runs),
            ("p95_budget_ms", asked.p95_budget_ms),
            ("window_ms", asked.window_ms),
        ] {
            if value == 0 {
                return Err(invalid(field, "out_of_range"));
            }
        }
        let effective = policies
            .effective(&asked.policy_id, &asked.revision)
            .await?;
        let policy = effective.policy();
        if !matches!(policy.strategy, Strategy::Input | Strategy::Adaptive) {
            return Err(invalid("strategy", "strategy_has_no_live_route"));
        }
        let model = promotions.pin(&asked.main_model);
        let pinned = policy.main_model.as_str();
        if pinned != "requested" && promotions.pin(pinned) != model {
            return Err(invalid("main_model", "differs_from_the_policy"));
        }
        let features = jobs
            .held_out_features(&asked.suite_digest, &asked.main_model)
            .await
            .filter(|f| !f.is_empty())
            .ok_or_else(|| invalid("suite_digest", "no_held_out_cases"))?;
        let now = promotions.now().map_err(declined)?;
        let plan = SamplePlan {
            key: EvidenceKey {
                project: promotions.project.as_str().to_owned(),
                workload: asked.policy_id,
                models: [("main".to_owned(), model)].into(),
                connection: promotions.route.connection.clone(),
                features,
                policy_revision: effective.revision().to_owned(),
                adapter: adapter_revision(),
                suite: asked.suite_digest,
                pricing: promotions.route.pricing.clone(),
                scorer: scorer_revision(),
            },
            population: asked.population,
            variant: asked.variant,
            pilot_discordance_basis_points: asked.pilot_discordance_basis_points,
            families_target: families_needed(asked.pilot_discordance_basis_points),
            p95_budget_ms: asked.p95_budget_ms,
            cohort_basis_points: asked.cohort_basis_points,
            window_ms: asked.window_ms,
            cohort_runs: asked.cohort_runs,
            created_at_unix_ms: now,
            expires_at_unix_ms: now.saturating_add(u64::from(asked.expires_in_days) * DAY_MS),
        };
        let id = EvidenceRef::generate().map_err(|_| Refused::Store)?;
        let id = id.as_str().to_owned();
        let actor = String::from(identity.principal.clone());
        promotions
            .plan(&id, &asked.revision, plan, &actor)
            .await
            .map_err(declined)?;
        let record = promotions.get(&id).map_err(declined)?;
        shown(&policies, promotions, record).await
    };
    Ok(answer(&trace, result.await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attach {
    job_id: String,
}

/// Reads the job's held-out results itself and keeps what they amount to.
async fn attach(
    State((controls, jobs)): State<Shared>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        let promotions = promotions(&policies)?;
        let asked: Attach = asked(&body)?;
        let record = promotions.get(&id).map_err(declined)?;
        let plan = &record.plan;
        let job = JobId::new(asked.job_id.clone()).map_err(|_| invalid("job_id", "invalid_id"))?;
        let project = &promotions.project;
        let unknown = |_| invalid("job_id", "no_report");
        let events = jobs.events(project, job.clone(), 0, u32::MAX).await;
        let started = events.map_err(unknown)?.0.first().map(|e| e.at_unix_ms);
        // The plan is frozen before its cases are run.
        if started.is_none_or(|at| at < plan.created_at_unix_ms) {
            return Err(invalid("job_id", "ran_before_the_plan"));
        }
        let report = jobs.report_held_out(project, job).await.map_err(unknown)?;
        // A record takes one job, so an unfinished one must not use it up.
        if report.job_state != JobState::Completed {
            return Err(invalid("job_id", "job_not_completed"));
        }
        if report.suite_digest != plan.key.suite {
            return Err(invalid("job_id", "another_suite"));
        }
        if report.mode == JobMode::Paid && report.price_revision.as_ref() != Some(&plan.key.pricing)
        {
            return Err(invalid("job_id", "another_price_revision"));
        }
        let groups: Vec<_> = report
            .groups
            .iter()
            .filter(|g| g.workload == plan.population && g.policy == plan.variant)
            .collect();
        if groups.is_empty() {
            return Err(invalid("job_id", "variant_not_in_job"));
        }
        let model = plan.key.models.get("main");
        // An offline job calls no model, so it names none to compare.
        let other = |name: &str| Some(&promotions.pin(name)) != model;
        if report.mode == JobMode::Paid
            && groups
                .iter()
                .any(|g| other(&g.model) || g.baseline_model.as_deref().is_some_and(other))
        {
            return Err(invalid("job_id", "another_model"));
        }
        let studies = groups.iter().map(|g| Study::of(&report, g)).collect();
        let actor = String::from(identity.principal.clone());
        promotions
            .attach(&id, asked.job_id, report.evidence, studies, &actor)
            .await
            .map_err(declined)?;
        let record = promotions.get(&id).map_err(declined)?;
        shown(&policies, promotions, record).await
    };
    Ok(answer(&trace, result.await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attest {
    drill: String,
    /// Where the drill's record is kept.
    reference: String,
    date: String,
}

async fn attest(
    State((controls, _)): State<Shared>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        let promotions = promotions(&policies)?;
        let asked: Attest = asked(&body)?;
        if !DRILLS.contains(&asked.drill.as_str()) {
            return Err(invalid("drill", "unknown_drill"));
        }
        for (field, value) in [("reference", &asked.reference), ("date", &asked.date)] {
            if value.trim().is_empty() || value.len() > 200 {
                return Err(invalid(field, "out_of_range"));
            }
        }
        let attestation = Attestation {
            drill: asked.drill,
            reference: asked.reference,
            date: asked.date,
            actor: String::from(identity.principal.clone()),
        };
        promotions
            .attest(&id, attestation)
            .await
            .map_err(declined)?;
        let record = promotions.get(&id).map_err(declined)?;
        shown(&policies, promotions, record).await
    };
    Ok(answer(&trace, result.await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Critical {
    reason_code: Option<String>,
}

/// A critical event, or a revocation: no further request is optimized.
async fn critical(
    State((controls, _)): State<Shared>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        let asked: Critical = asked(&body)?;
        let reason = reason_code(asked.reason_code.as_deref().or(Some("critical_failure")))?;
        let (owned, record_id, actor) = (policies.clone(), id.clone(), identity.principal.clone());
        // Runs to its end even if the caller goes away.
        let withdrawn = tokio::spawn(async move {
            let reason = reason.to_string();
            owned.withdraw(&record_id, &reason, &actor).await
        });
        let withdrawn = withdrawn.await.map_err(|_| Refused::Store)?;
        withdrawn.map_err(declined)?;
        let promotions = promotions(&policies)?;
        let record = promotions.get(&id).map_err(declined)?;
        shown(&policies, promotions, record).await
    };
    Ok(answer(&trace, result.await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grow {
    basis_points: u32,
}

async fn grow(
    State((controls, _)): State<Shared>,
    Extension(trace): Extension<TraceId>,
    identity: Identity,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, LocalError> {
    let policies = controls.manage(&identity.caller(), &trace)?;
    let result = async {
        let promotions = promotions(&policies)?;
        let asked: Grow = asked(&body)?;
        let actor = String::from(identity.principal.clone());
        promotions
            .grow(&id, asked.basis_points, &actor)
            .await
            .map_err(declined)?;
        let record = promotions.get(&id).map_err(declined)?;
        shown(&policies, promotions, record).await
    };
    Ok(answer(&trace, result.await))
}
