//! What a job can compare. A variant runs one trial of one case, and reaches a
//! model only through what it is handed: a scripted [`ReplayContext`] offline,
//! or a [`PaidCell`] that goes through the coordinator and the ledger.

use std::{collections::BTreeMap, sync::Arc};

use serde_json::json;
use zipthink_accounting::{Limits, Query, RateSheet, Reservation, Tool, Unbounded};
use zipthink_core::{
    BoxFuture, Clock, ErrorCode, NativeEnvelope, Protocol, RunError, Stage,
    config::DEFAULT_DATA_CLASS,
};
use zipthink_fixtures::Scenario;
use zipthink_providers::{anthropic::messages::Request, header::HeaderMap};
use zipthink_runtime::{Attempt, Call, Kind, RunBudget};

use super::{JobMode, PaidDeps, TrialKey};
use crate::{
    cases::Case,
    replay::{ReplayContext, SendError, admit_request},
};

/// One arm of a comparison. Each cell is one call of one of the two `run`
/// methods; neither may repeat a call that may have been sent.
pub trait Variant: Send + Sync {
    /// Stable, and the name a submission uses.
    fn id(&self) -> &str;

    /// The modes it can really run.
    fn modes(&self) -> &[JobMode];

    /// The scripted responses of an offline trial.
    fn script(&self, _case: &Case) -> Option<Scenario> {
        None
    }

    fn run_offline<'a>(
        &'a self,
        _trial: &'a TrialKey,
        _replay: &'a mut ReplayContext,
    ) -> BoxFuture<'a, Result<(), RunError>> {
        Box::pin(std::future::ready(Err(unsupported())))
    }

    /// The model of its paid calls. A submission is refused unless the price
    /// sheet covers it.
    fn paid_model(&self) -> Option<&str> {
        None
    }

    fn run_paid<'a>(
        &'a self,
        _trial: &'a TrialKey,
        _cell: &'a mut PaidCell<'_>,
    ) -> BoxFuture<'a, Result<(), RunError>> {
        Box::pin(std::future::ready(Err(unsupported())))
    }
}

fn unsupported() -> RunError {
    error(ErrorCode::Unsupported)
}

fn error(code: ErrorCode) -> RunError {
    // A variant has no trace of its own; only the code is kept.
    let trace = zipthink_core::TraceId::new("trc_00000000000000000000000000000000");
    RunError::new(code, trace.expect("a valid ID")).with_stage(Stage::Validation)
}

/// The registered variants, by ID.
#[derive(Clone, Default)]
pub struct Variants(BTreeMap<String, Arc<dyn Variant>>);

impl Variants {
    /// What can run today: the offline direct baseline.
    pub fn builtin() -> Self {
        let mut variants = Self::default();
        variants.register(Arc::new(OfflineDirect));
        variants
    }

    /// Replaces any variant of the same ID.
    pub fn register(&mut self, variant: Arc<dyn Variant>) {
        self.0.insert(variant.id().to_owned(), variant);
    }

    pub fn get(&self, id: &str) -> Option<&Arc<dyn Variant>> {
        self.0.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Variant>> {
        self.0.values()
    }
}

/// Sends the case's input once to a scripted answer. It checks that the harness
/// works; it measures nothing about a model, and replays no tool step.
struct OfflineDirect;

const OFFLINE_SCRIPT: &str = r#"{"version":1,"name":"offline-direct","steps":[{"id":"answer",
"method":"POST","path":"/v1/messages","response":{"chunks":[{"text":
"{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Scripted answer.\"}]}"}]}}]}"#;

impl Variant for OfflineDirect {
    fn id(&self) -> &str {
        "direct"
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline]
    }

    fn script(&self, _case: &Case) -> Option<Scenario> {
        Scenario::from_json(OFFLINE_SCRIPT.as_bytes()).ok()
    }

    fn run_offline<'a>(
        &'a self,
        _trial: &'a TrialKey,
        replay: &'a mut ReplayContext,
    ) -> BoxFuture<'a, Result<(), RunError>> {
        Box::pin(async move {
            let input =
                serde_json::to_string(replay.input()).map_err(|_| error(ErrorCode::Internal))?;
            let body = json!({
                "model": "offline-direct",
                "max_tokens": 1024,
                "messages": [{"role": "user", "content": input}],
            });
            let native =
                NativeEnvelope::parse(Protocol::AnthropicMessages, body.to_string().into_bytes())
                    .map_err(|_| error(ErrorCode::Internal))?;
            match replay.send(native).await {
                Ok(_) => Ok(()),
                Err(SendError::Run(error)) => Err(error),
                Err(SendError::Denied(_)) => Err(error(ErrorCode::Denied)),
                Err(SendError::Diverged(_)) => Err(error(ErrorCode::Conflict)),
            }
        })
    }
}

/// One paid cell. Every send is bounded from the job's price sheet, held
/// against the project, job and run limits, and recorded with the cell in the
/// same transaction as its dispatch intent.
pub struct PaidCell<'a> {
    pub(super) deps: &'a PaidDeps,
    pub(super) clock: &'a dyn Clock,
    pub(super) case: &'a Case,
    pub(super) budget: RunBudget,
}

impl PaidCell<'_> {
    /// The only part of the case a model may be given.
    pub fn input(&self) -> crate::cases::ProviderInput {
        self.case.provider_input()
    }

    /// For usage evidence, with [`PaidCell::price_connection`].
    pub fn prices(&self) -> &RateSheet {
        &self.deps.prices
    }

    pub fn price_connection(&self) -> &str {
        &self.deps.price_connection
    }

    /// Dispatches once through the coordinator. Read the attempt and
    /// [`Attempt::finish`] it with its evidence; dropped, its cost stays held
    /// as unresolved.
    pub async fn send(
        &mut self,
        kind: Kind,
        native: &NativeEnvelope,
        headers: &HeaderMap,
    ) -> Result<Attempt, RunError> {
        admit_request(self.case.case_id(), native).map_err(|_| error(ErrorCode::Denied))?;
        let bound = self.bound(native);
        let call = Call {
            kind,
            transport: &self.deps.transport,
            native,
            headers,
            data_class: DEFAULT_DATA_CLASS,
            origin: None,
            bound: &bound,
            // Jobs take none of the live requests' permits: their own workers
            // bound them.
            admit: None,
        };
        self.deps.coordinator.dispatch(&self.budget, call).await
    }

    /// The dearest price of what the body itself asks for.
    fn bound(&self, native: &NativeEnvelope) -> Result<Reservation, Unbounded> {
        let facts = Request::read(native.bytes()).ok_or(Unbounded::Overflow)?;
        let limits = Limits {
            max_input_tokens: facts.max_input_tokens.ok_or(Unbounded::Tool(Tool::Other))?,
            max_output_tokens: facts.max_tokens.ok_or(Unbounded::Overflow)?,
            tools: &[],
        };
        let model = native.view().model.clone().ok_or(Unbounded::NoRow)?;
        let tier = if facts.fast { "fast" } else { "standard" };
        let at = self.clock.now().map_err(|_| Unbounded::Overflow)?;
        dearest(
            &self.deps.prices,
            &self.deps.price_connection,
            (&model, tier, facts.inference_geo.as_deref()),
            &limits,
            at.unix_ms,
        )
    }
}

/// Without a named location the dearer of the two applies.
pub(super) fn dearest(
    prices: &RateSheet,
    connection: &str,
    (model, tier, geo): (&str, &str, Option<&str>),
    limits: &Limits,
    at_ms: u64,
) -> Result<Reservation, Unbounded> {
    let locations: &[&str] = match geo {
        Some("global") => &["global"],
        Some("us") => &["us"],
        _ => &["global", "us"],
    };
    let mut dearest = Err(Unbounded::NoRow);
    for location in locations {
        let query = Query {
            connection,
            model,
            currency: "USD",
            tier,
            location,
        };
        match prices.upper_bound(&query, limits, at_ms) {
            Ok(bound)
                if dearest
                    .as_ref()
                    .is_ok_and(|d: &Reservation| d.amount >= bound.amount) => {}
            Ok(bound) => dearest = Ok(bound),
            Err(error) if dearest.is_err() => dearest = Err(error),
            Err(_) => {}
        }
    }
    dearest
}
