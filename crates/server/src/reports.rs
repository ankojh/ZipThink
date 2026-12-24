//! `GET /reports/{id}`, for the signed-in browser of the job's project.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    routing::get,
};
use zipthink_core::TraceId;
use zipthink_eval::{jobs::Jobs, metrics::ReportV1};

use crate::{
    auth::Identity,
    compare::{job_id, refuse, scope},
    error::LocalError,
};

pub fn reports_routes(jobs: Arc<Jobs>) -> Router {
    Router::new()
        .route("/reports/{id}", get(report))
        .with_state(jobs)
}

/// The same object `zipthink report --json` prints. A report's ID is its job's.
async fn report(
    State(jobs): State<Arc<Jobs>>,
    Extension(trace): Extension<TraceId>,
    Extension(identity): Extension<Identity>,
    Path(id): Path<String>,
) -> Result<Json<ReportV1>, LocalError> {
    let scope = scope(identity, &trace)?;
    let job = job_id(id, &trace)?;
    let report = jobs.report(&scope.project, job).await;
    Ok(Json(report.map_err(|error| refuse(error, &trace))?))
}
