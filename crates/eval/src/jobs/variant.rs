//! What a job can compare. A variant runs one trial of one case, and reaches a
//! model only through what it is handed: a scripted [`ReplayContext`] offline,
//! or a [`PaidCell`] that goes through the coordinator and the ledger.

use std::{collections::BTreeMap, sync::Arc};

use zipthink_accounting::{
    Evidence, Limits, Measurement, Query, RateSheet, Receipt, Reservation, Tool, Unbounded,
};
use zipthink_core::{
    BoxFuture, Clock, ErrorCode, Measure, NativeEnvelope, RunError, Stage,
    config::DEFAULT_DATA_CLASS,
    policy::{Alias, Usd},
};
use zipthink_fixtures::Scenario;
use zipthink_providers::{
    anthropic::messages::{Request, Response, Stop, unbilled_error},
    header::HeaderMap,
};
use zipthink_runtime::{Attempt, Call, Kind, RunBudget};

use super::{JobMode, PaidDeps, TrialKey};
use crate::{
    cases::Case,
    replay::{ReplayContext, SendError, admit_request},
    variants::{CacheSeen, Controls, Group},
};

const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// One arm of a comparison. Each cell is one call of one of the two `run`
/// methods; neither may repeat a call that may have been sent.
pub trait Variant: Send + Sync {
    /// Stable, and the name a submission uses.
    fn id(&self) -> &str;

    /// The modes it can really run.
    fn modes(&self) -> &[JobMode];

    /// Which comparison it belongs to.
    fn group(&self) -> Group {
        Group::Compression
    }

    /// The request this arm sends, made from the original one. It may differ
    /// only where its [`Group`] allows, or the cell fails before any send.
    fn prepare(&self, original: &[u8], _controls: &Controls) -> Result<Vec<u8>, RunError> {
        Ok(original.to_vec())
    }

    /// [`Variant::prepare`], with why the arm left the original as it is if it
    /// did so on purpose. A completed cell keeps that as its reason.
    fn arm(
        &self,
        original: &[u8],
        controls: &Controls,
    ) -> Result<(Vec<u8>, Option<&'static str>), RunError> {
        Ok((self.prepare(original, controls)?, None))
    }

    /// The scripted responses of an offline trial.
    fn script(&self, _case: &Case) -> Option<Scenario> {
        Scenario::from_json(OFFLINE_SCRIPT.as_bytes()).ok()
    }

    /// Sends [`ReplayContext::request`] once, unless overridden.
    fn run_offline<'a>(
        &'a self,
        _trial: &'a TrialKey,
        replay: &'a mut ReplayContext,
    ) -> BoxFuture<'a, Result<(), RunError>> {
        Box::pin(async move {
            let native = replay.request().cloned().ok_or_else(unsupported)?;
            match replay.send(native).await {
                Ok(_) => Ok(()),
                Err(SendError::Run(error)) => Err(error),
                Err(SendError::Denied(_)) => Err(variant_error(ErrorCode::Denied)),
                Err(SendError::Diverged(_)) => Err(variant_error(ErrorCode::Conflict)),
            }
        })
    }

    /// The model of its paid calls, if it is not the one its group takes from
    /// the job's [`Controls`]. A submission is refused unless the price sheet
    /// covers it.
    fn paid_model(&self) -> Option<&str> {
        None
    }

    /// Sends [`PaidCell::request`] once and settles it, unless overridden.
    fn run_paid<'a>(
        &'a self,
        _trial: &'a TrialKey,
        cell: &'a mut PaidCell<'_>,
    ) -> BoxFuture<'a, Result<(), RunError>> {
        Box::pin(async move {
            let request = cell.request().clone();
            cell.call(Kind::Main, &request).await
        })
    }
}

/// The scripted answer of an offline trial. It checks that the harness works
/// and measures nothing about a model; no tool step is replayed.
const OFFLINE_SCRIPT: &str = r#"{"version":1,"name":"offline","steps":[{"id":"answer",
"method":"POST","path":"/v1/messages","response":{"chunks":[{"text":
"{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Scripted answer.\"}]}"}]}}]}"#;

fn unsupported() -> RunError {
    variant_error(ErrorCode::Unsupported)
}

pub(crate) fn variant_error(code: ErrorCode) -> RunError {
    // A variant has no trace of its own; only the code is kept.
    let trace = zipthink_core::TraceId::new("trc_00000000000000000000000000000000");
    RunError::new(code, trace.expect("a valid ID")).with_stage(Stage::Validation)
}

/// The registered variants, by ID.
#[derive(Clone, Default)]
pub struct Variants(BTreeMap<String, Arc<dyn Variant>>);

impl Variants {
    /// The matched baselines: `direct`, `brevity`, `cheap`, `cleanup` and `extract`.
    pub fn builtin() -> Self {
        let mut variants = Self::default();
        crate::variants::register(&mut variants);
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

/// A safe label for the model a response named.
fn model_of(body: &[u8]) -> Option<String> {
    let body: serde_json::Value = serde_json::from_slice(body).ok()?;
    let model = body.get("model")?.as_str()?;
    Alias::new(model).map(|model| model.as_str().to_owned())
}

/// One paid cell. Every send is bounded from the job's price sheet, held
/// against the project, job and run limits, and recorded with the cell in the
/// same transaction as its dispatch intent.
pub struct PaidCell<'a> {
    pub(super) deps: &'a PaidDeps,
    pub(super) clock: &'a dyn Clock,
    pub(super) case: &'a Case,
    pub(super) budget: RunBudget,
    pub(super) request: NativeEnvelope,
    pub(super) seen: Seen,
    /// The last answering message, for the job to score.
    pub(super) answer: Option<Vec<u8>>,
    /// Compressor and renderer calls.
    pub(super) helpers: i64,
}

/// What a response reported.
#[derive(Debug, Clone, Default)]
pub(super) struct Seen {
    pub model: Option<String>,
    pub cache: CacheSeen,
    pub stop: Option<&'static str>,
}

impl PaidCell<'_> {
    /// The only part of the case a model may be given.
    pub fn input(&self) -> crate::cases::ProviderInput {
        self.case.provider_input()
    }

    /// The prepared request of this arm.
    pub fn request(&self) -> &NativeEnvelope {
        &self.request
    }

    /// Sends once, reads the whole answer, records what it reported and settles
    /// the attempt. Anything but a message is an error.
    pub async fn call(&mut self, kind: Kind, native: &NativeEnvelope) -> Result<(), RunError> {
        let mut attempt = self.send(kind, native, &HeaderMap::new()).await?;
        let body = match attempt.read_to_end(MAX_RESPONSE_BYTES).await {
            Ok(body) => body,
            Err(error) => {
                attempt.finish(None).await?;
                return Err(error);
            }
        };
        let status = attempt.status();
        let answer = Response::read(&body);
        let measured = answer.usage.as_deref().map(Measurement::anthropic_messages);
        if let Some(Measure::Measured(read)) =
            measured.as_ref().map(|m| m.usage().cache_read_tokens)
        {
            self.seen.cache = if read > 0 {
                CacheSeen::Warm
            } else {
                CacheSeen::Cold
            };
        }
        if answer.is_message {
            self.seen.model = model_of(&body);
            self.seen.stop = Some(match answer.stop {
                Stop::Finished => "finished",
                Stop::Refusal => "refusal",
                Stop::Truncated => "truncated",
                Stop::Paused => "paused",
                Stop::Unknown => "unknown",
            });
        }
        let source_id = attempt.id().as_str().to_owned();
        let evidence = match &measured {
            Some(measured) => self.usage_evidence(source_id, native, measured),
            None => (answer.is_error && unbilled_error(status)).then(|| {
                Evidence::Receipt(Receipt {
                    source_id,
                    currency: "USD".into(),
                    amount: Usd::default(),
                })
            }),
        };
        attempt.finish(evidence).await?;
        if (200..=299).contains(&status) && answer.is_message {
            if !matches!(kind, Kind::Compressor | Kind::Renderer) {
                self.answer = Some(body);
            }
            Ok(())
        } else {
            Err(variant_error(ErrorCode::UpstreamRejected))
        }
    }

    fn usage_evidence(
        &self,
        source_id: String,
        native: &NativeEnvelope,
        measured: &Measurement,
    ) -> Option<Evidence> {
        let facts = Request::read(native.bytes())?;
        let model = native.view().model.clone()?;
        let query = Query {
            connection: &self.deps.price_connection,
            model: &model,
            currency: "USD",
            tier: if facts.fast { "fast" } else { "standard" },
            location: facts.inference_geo.as_deref().unwrap_or("global"),
        };
        let at = self.clock.now().ok()?;
        let charge = Box::new(self.deps.prices.price(&query, measured, at.unix_ms));
        Some(Evidence::Usage { source_id, charge })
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
        admit_request(self.case.case_id(), native).map_err(|_| variant_error(ErrorCode::Denied))?;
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
        let attempt = self.deps.coordinator.dispatch(&self.budget, call).await?;
        if matches!(kind, Kind::Compressor | Kind::Renderer) {
            self.helpers += 1;
        }
        Ok(attempt)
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
