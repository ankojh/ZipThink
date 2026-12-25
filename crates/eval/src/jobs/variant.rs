//! What a job can compare. A variant runs one trial of one case, and reaches a
//! model only through what it is handed: a scripted [`ReplayContext`] offline,
//! or a [`PaidCell`] that goes through the coordinator and the ledger.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use zipthink_accounting::{
    Evidence, Limits, Measurement, Query, RateSheet, Receipt, Reservation, Tool, Unbounded,
};
use zipthink_context::VerifiedEnvelope;
use zipthink_core::{
    BoxFuture, Clock, DeliveryState, ErrorCode, Measure, NativeEnvelope, RunError, Stage,
    config::DEFAULT_DATA_CLASS,
    policy::{Alias, Usd},
};
use zipthink_decision::{Binding, ValidatedDecision};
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
    variants::{CacheSeen, Controls, Group, input::InputStages},
};

const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Where an arm's helper call would go.
#[derive(Debug, Clone)]
pub struct HelperRoute<'a> {
    pub connection: &'a Alias,
    /// Where the content of this case may be sent.
    pub destinations: BTreeSet<Alias>,
}

/// Turns a helper's reply, which is untrusted, into the verified body of the
/// main call and why parts of it were restored, or says why the original stays.
pub type Accept = Box<dyn FnOnce(&str) -> Result<Accepted, &'static str> + Send>;

pub type Accepted = (VerifiedEnvelope, Option<&'static str>, Option<InputStages>);

/// One helper call an arm asks for. The job makes it: one user message, a
/// system prompt and a bounded reply, with no tools and no headers.
pub struct HelperPlan {
    pub system: &'static str,
    /// Content of the case: never logged or stored.
    pub user: String,
    pub max_tokens: u64,
    /// The reply of the scripted helper of an offline run.
    pub scripted: String,
    pub accept: Accept,
}

/// The request of one trial, and what the arm did to make it.
pub struct Armed {
    pub sent: Vec<u8>,
    /// Why the arm left the original as it is, if it did so on purpose. A
    /// completed cell keeps that as its reason.
    pub note: Option<&'static str>,
    /// Set if the reply must pass [`Variant::verdict`]; kept with the trial.
    pub contract: Option<Binding>,
}

/// A final text made from a validated decision.
pub struct Rendered {
    pub decision: ValidatedDecision,
    /// The template text, which is what is scored.
    pub text: String,
}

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

    /// [`Variant::arm`] for an arm that also needs to know the case.
    fn arm_for(
        &self,
        original: &[u8],
        controls: &Controls,
        _case: &Case,
    ) -> Result<Armed, RunError> {
        let (sent, note) = self.arm(original, controls)?;
        Ok(Armed {
            sent,
            note,
            contract: None,
        })
    }

    /// Whether the reply to a request with a [`Armed::contract`] holds what was
    /// asked for. An error fails the cell, which keeps its cost and usage.
    fn verdict(&self, _case: &Case, _reply: &[u8]) -> Result<Option<&'static str>, &'static str> {
        Ok(None)
    }

    /// The final text of a reply that passed [`Variant::verdict`], for an arm
    /// that makes its own from the decision. Without one the reply is scored.
    fn rendered(&self, _case: &Case, _reply: &[u8]) -> Option<Rendered> {
        None
    }

    /// Whether the job also asks the policy's renderer model to explain that
    /// decision, once, after the main call.
    fn renders(&self) -> bool {
        false
    }

    /// For an arm that calls a helper first, the version of its instruction,
    /// encoder and checks. A job freezes it with the helper's model, and the
    /// body of [`Variant::helper`] is what the arm sends.
    fn encoder(&self) -> Option<&str> {
        None
    }

    /// The call to make, or why none is to be made. It decides without I/O.
    fn helper(
        &self,
        _original: &[u8],
        _route: &HelperRoute<'_>,
    ) -> Result<HelperPlan, &'static str> {
        Err("unsupported_request")
    }

    /// What to send when [`Variant::helper`] refuses the call, if not the
    /// original: an arm that also changes the request by itself.
    fn unasked(&self, _original: &[u8], _route: &HelperRoute<'_>) -> Option<Accepted> {
        None
    }

    /// The stage record of what [`Variant::arm`] did, for an input strategy.
    fn stages(&self, _original: &[u8]) -> Option<InputStages> {
        None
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
    /// The built-in arms: `direct`, `brevity`, `compact`, `template`,
    /// `expand`, `cheap`, `cleanup`, `extract`, `assisted`, `keywords`,
    /// `input_local` and `input_assisted`.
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

/// A whole response whose attempt is settled.
pub(super) struct Reply {
    status: u16,
    pub(super) answer: Response,
    cache: Option<CacheSeen>,
    pub(super) body: Vec<u8>,
}

/// Why a helper call gave no response.
pub(super) enum NoReply {
    /// Nothing left the process.
    NotSent,
    TimedOut,
    Failed,
}

impl Reply {
    /// The model the response named.
    pub(super) fn model(&self) -> Option<String> {
        model_of(&self.body)
    }

    pub(super) fn ok(&self) -> bool {
        (200..=299).contains(&self.status) && self.answer.is_message
    }
}

/// The text of a message that holds nothing but text.
fn text_of(body: &[u8]) -> Option<String> {
    let body: serde_json::Value = serde_json::from_slice(body).ok()?;
    let blocks = body.get("content")?.as_array()?;
    blocks
        .iter()
        .map(|block| {
            (block.get("type")? == "text").then_some(())?;
            block.get("text")?.as_str()
        })
        .collect()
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
    /// the attempt. Anything but a message is an error. What a
    /// [`Kind::Compressor`] or [`Kind::Renderer`] call reports is not the
    /// cell's answer, model or cache state.
    pub async fn call(&mut self, kind: Kind, native: &NativeEnvelope) -> Result<(), RunError> {
        let reply = self.exchange(kind, native).await?;
        if !matches!(kind, Kind::Compressor | Kind::Renderer) {
            if let Some(cache) = reply.cache {
                self.seen.cache = cache;
            }
            if reply.answer.is_message {
                self.seen.model = model_of(&reply.body);
                self.seen.stop = Some(match reply.answer.stop {
                    Stop::Finished => "finished",
                    Stop::Refusal => "refusal",
                    Stop::Truncated => "truncated",
                    Stop::Paused => "paused",
                    Stop::Unknown => "unknown",
                });
            }
            if reply.ok() {
                self.answer = Some(reply.body);
                return Ok(());
            }
        } else if reply.ok() {
            return Ok(());
        }
        Err(variant_error(ErrorCode::UpstreamRejected))
    }

    /// The one helper call of a cell: its text and the model it named.
    pub(super) async fn ask(
        &mut self,
        native: &NativeEnvelope,
    ) -> Result<(String, Option<String>), &'static str> {
        let reply = self.helper_reply(Kind::Compressor, native).await;
        let reply = reply.map_err(|none| match none {
            NoReply::NotSent => "helper_not_sent",
            NoReply::TimedOut => "helper_timeout",
            NoReply::Failed => "helper_failed",
        })?;
        if !reply.ok() || reply.answer.stop != Stop::Finished {
            return Err("helper_failed");
        }
        let text = text_of(&reply.body).ok_or("reply_malformed")?;
        Ok((text, reply.model()))
    }

    /// Sends one compressor or renderer call and reads its response. It gets
    /// half of the time that is left, so that the rest of the cell keeps the
    /// other half.
    pub(super) async fn helper_reply(
        &mut self,
        kind: Kind,
        native: &NativeEnvelope,
    ) -> Result<Reply, NoReply> {
        let limit = self.budget.remaining() / 2;
        let now = self.clock.now().map_err(|_| NoReply::NotSent)?;
        let clock = self.clock;
        let counted = self.helpers;
        let reply = tokio::select! {
            biased;
            reply = self.exchange(kind, native) => Some(reply),
            _ = clock.sleep_until(now.monotonic + limit) => None,
        };
        let Some(reply) = reply else {
            // Dropped mid-call: the attempt stays, with its cost unknown.
            let sent = !self.budget.unresolved().is_empty();
            self.helpers = counted + i64::from(sent);
            return Err(NoReply::TimedOut);
        };
        reply.map_err(|error| {
            if error.safe().delivery == DeliveryState::NotSent {
                return NoReply::NotSent;
            }
            // It may have been sent even if no response came back.
            self.helpers = counted + 1;
            match error.safe().code {
                ErrorCode::Deadline => NoReply::TimedOut,
                _ => NoReply::Failed,
            }
        })
    }

    async fn exchange(&mut self, kind: Kind, native: &NativeEnvelope) -> Result<Reply, RunError> {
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
        let cache = match measured.as_ref().map(|m| m.usage().cache_read_tokens) {
            Some(Measure::Measured(read)) if read > 0 => Some(CacheSeen::Warm),
            Some(Measure::Measured(_)) => Some(CacheSeen::Cold),
            _ => None,
        };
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
        Ok(Reply {
            status,
            answer,
            cache,
            body,
        })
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
    pub(super) fn bound(&self, native: &NativeEnvelope) -> Result<Reservation, Unbounded> {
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
