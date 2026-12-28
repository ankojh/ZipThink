//! One compact main call, then the form of the answer the client opted into:
//! checked text for a person, or a [`HandoffV1`] record for an agent, with no
//! renderer call.
//!
//! [`deliver_output`] is a library path. Live `/v1/responses` traffic does not
//! use it. It never changes the caller's request and never makes a fallback
//! call: it says whether one is permitted. It logs nothing.

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json, value::RawValue};
use zipthink_accounting::{Reservation, Unbounded};
use zipthink_core::{
    ActionReport, BoxFuture, ByteRange, Clock, DeliveryState, ErrorCode, NativeEnvelope, Protocol,
    Resolve, RunError, SourceCaller, SourceHandle, SourceStore, policy::Alias,
};
use zipthink_decision::{
    Allowlist, ArtifactScope, Artifacts, ClientOffer, Delivered, Disposition, EXPANSION_MAX_TOKENS,
    ExpansionRequest, FailureClass, Fallback, Grounds, HandoffV1, MissingContext, NativeCause,
    Outcome, Prepared, ProvisionalExpansion, Receipts, RecipientScope, RequestContext, Route,
    SourceLabel, Status, StopClass, Task, TemplateId, ValidatedDecision, generate,
    negotiate_handoff, prepare, template, validate, verify_render,
};
use zipthink_providers::{Transport, header::HeaderMap, openai::responses::Response};

use crate::{
    attempt::{Admit, Call, Coordinator, Kind},
    cancel::RunBudget,
    evidence::{Retained, source_texts},
    pipeline::Event,
    recovery::{Queue, may_replace},
    repair::{RepairError, RepairStep, Settle, repair},
    switch::refused_by_bypass,
};

/// Largest reply that is read.
const MAX_REPLY: usize = 1 << 20;

/// The two strategies, each off unless turned on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Switches {
    /// Checked text for people.
    pub output: bool,
    /// Records for agents.
    pub handoff: bool,
}

/// The smaller model that may explain a decision to a person.
#[derive(Clone, Copy)]
pub struct Renderer<'a> {
    pub transport: &'a Transport,
    /// A model the policy permits on that connection.
    pub model: &'a str,
    pub price: &'a (dyn Fn(&NativeEnvelope) -> Result<Reservation, Unbounded> + Send + Sync),
    pub settle: &'a Settle,
}

/// The agent an envelope is for, from server-side facts only.
#[derive(Clone, Copy)]
pub struct Recipient<'a> {
    /// As it will read sources: its own run, not the originating one.
    pub caller: &'a SourceCaller,
    /// Where it may send what it reads.
    pub destination: &'a Alias,
    /// The aliases of the sources it is authorized to receive.
    pub references: &'a BTreeSet<String>,
}

#[derive(Clone, Copy)]
pub struct OutputStep<'a> {
    pub coordinator: &'a Coordinator,
    pub budget: &'a RunBudget,
    /// The caller's request. It is read, never changed.
    pub native: &'a NativeEnvelope,
    pub transport: &'a Transport,
    pub headers: &'a HeaderMap,
    pub data_class: &'a str,
    pub origin: Option<&'a str>,
    pub actions: &'a ActionReport,
    pub price: &'a (dyn Fn(&NativeEnvelope) -> Result<Reservation, Unbounded> + Send + Sync),
    pub admit: Option<&'a Queue>,
    pub settle: &'a Settle,
    pub switches: Switches,
    pub task: Task,
    pub client: ClientOffer<'a>,
    /// The sources as the model is told of them, and as the store holds them.
    pub labels: &'a [SourceLabel],
    pub retained: &'a [Retained],
    pub store: &'a dyn SourceStore,
    /// The originating run.
    pub caller: &'a SourceCaller,
    /// The connection of `transport`, as sources name it.
    pub destination: &'a Alias,
    pub receipts: &'a Receipts,
    pub artifacts: &'a Artifacts,
    pub template: TemplateId,
    pub renderer: Option<Renderer<'a>>,
    pub recipient: Option<Recipient<'a>>,
}

/// One extra call that may have reached a provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelperAttempt {
    /// Its `usage` object as written. `None` is unknown, never zero.
    pub usage: Option<Vec<u8>>,
}

/// What each call reported, kept apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Accounting {
    /// The main call's `usage` alone, as written. `None` is unknown.
    pub native_usage: Option<Vec<u8>>,
    pub repair: Option<HelperAttempt>,
    pub expansion: Option<HelperAttempt>,
    /// No judge is asked here, so there is none.
    pub verification: Option<HelperAttempt>,
    /// The other calls of the combined pipeline; [`deliver_output`] makes none.
    pub compressor: Option<HelperAttempt>,
    pub recovery: Option<HelperAttempt>,
    /// The one direct call made instead of a failed answer.
    pub fallback: Option<HelperAttempt>,
}

/// Why nothing can be delivered.
#[derive(Debug)]
pub enum NoResult {
    /// A main call with no reply to check.
    Call(RunError),
    /// The provider answered with this error status.
    Status(u16),
    /// The reply did not validate, also after any repair.
    Invalid(FailureClass),
    /// Not even the checked template may be shown.
    NoSafeOutput,
    /// Cancelled or past the deadline before the final check.
    Stopped,
}

#[derive(Debug)]
pub enum Answered {
    /// Nothing was sent. Forward the original request and its response as they
    /// are, streamed if it asks for that.
    Native(NativeCause),
    Text {
        /// Only text that passed the final check.
        text: Delivered,
        status: Status,
        disposition: Disposition,
    },
    Record(Box<HandoffV1>),
    NoResult {
        reason: NoResult,
        /// Whether one direct call may still answer the run: still safe and
        /// affordable. The caller decides whether to make it.
        fallback_permitted: bool,
    },
}

#[derive(Debug)]
pub struct OutputResult {
    pub answer: Answered,
    /// How the main reply ended. `None` if it did not arrive whole.
    pub stop: Option<StopClass>,
    pub spent: Accounting,
}

/// A request of ZipThink's own: one instruction and one text, answered in one
/// piece, not stored, at the tier the prices are for. Reasoning counts toward
/// `max_tokens`, so it is kept low to leave room for the text.
pub fn helper_request(model: &str, max_tokens: u64, instructions: &str, text: &str) -> Value {
    json!({
        "model": model,
        "max_output_tokens": max_tokens,
        "stream": false,
        "store": false,
        "service_tier": "default",
        "reasoning": {"effort": "low"},
        "instructions": instructions,
        "input": [{"role": "user", "content": text}],
    })
}

/// The text of a finished answer to a [`helper_request`]. A refusal, a cut
/// answer or a tool call has none.
pub fn helper_text(body: &[u8]) -> Option<String> {
    let reply: Value = serde_json::from_slice(body).ok()?;
    if reply["status"] != "completed" {
        return None;
    }
    let mut text = String::new();
    for item in reply["output"].as_array()? {
        match item["type"].as_str()? {
            "reasoning" => {}
            "message" => {
                for part in item["content"].as_array()? {
                    text.push_str(
                        part["text"]
                            .as_str()
                            .filter(|_| part["type"] == "output_text")?,
                    );
                }
            }
            _ => return None,
        }
    }
    Some(text)
}

/// The body of the one renderer call: the instruction and the approved fields.
pub fn renderer_body(model: &str, request: &ExpansionRequest) -> Vec<u8> {
    let (system, user) = (request.system(), request.user());
    helper_request(model, EXPANSION_MAX_TOKENS, system, user)
        .to_string()
        .into_bytes()
}

/// Runs a helper call within half of the time the run has left, so that the
/// rest of the run keeps the other half. `None` if it took longer; the dropped
/// call keeps its hold as unresolved.
pub async fn half_time<F: Future>(
    clock: &dyn Clock,
    budget: &RunBudget,
    work: F,
) -> Option<F::Output> {
    let limit = budget.remaining() / 2;
    let now = clock.now().ok()?;
    tokio::select! {
        biased;
        done = work => Some(done),
        _ = clock.sleep_until(now.monotonic + limit) => None,
    }
}

/// The reply to a second call: the request it answered and its body.
pub(crate) type Recovered = Result<(NativeEnvelope, Vec<u8>), NoResult>;

/// What the combined pipeline adds between the steps of one delivery. The
/// defaults add nothing.
pub(crate) trait Stages {
    /// Records a transition. `false` stops the run before the step.
    async fn enter(&mut self, _event: Event) -> bool {
        true
    }

    /// The body to send in place of the compact request.
    async fn shorten(
        &mut self,
        compact: NativeEnvelope,
        _spent: &mut Accounting,
    ) -> NativeEnvelope {
        compact
    }

    /// Makes the one second call for text the model asked for. `None` if none
    /// was sent.
    async fn recover(
        &mut self,
        _missing: &MissingContext,
        _spent: &mut Accounting,
    ) -> Option<Recovered> {
        None
    }
}

impl Stages for () {}

/// Makes the answer of one admitted run, or says why the native one stands.
pub async fn deliver_output(step: OutputStep<'_>) -> OutputResult {
    deliver_staged(step, &mut ()).await
}

pub(crate) async fn deliver_staged(step: OutputStep<'_>, stages: &mut impl Stages) -> OutputResult {
    let mut spent = Accounting::default();
    let mut stop = None;
    let answer = answer(step, stages, &mut spent, &mut stop).await;
    OutputResult {
        answer,
        stop,
        spent,
    }
}

async fn answer(
    step: OutputStep<'_>,
    stages: &mut impl Stages,
    spent: &mut Accounting,
    stop: &mut Option<StopClass>,
) -> Answered {
    let budget = step.budget;
    let route = match negotiate_handoff(step.task, &step.client) {
        Route::Native(cause) => return Answered::Native(cause),
        route => route,
    };
    let (contract, record) = match &route {
        Route::Record(contract) if step.switches.handoff => match step.recipient {
            Some(recipient) => (contract, Some(recipient)),
            None => return Answered::Native(NativeCause::NoRecipient),
        },
        Route::Text(contract) if step.switches.output => (contract, None),
        _ => return Answered::Native(NativeCause::Disabled),
    };
    let prepared = prepare(&RequestContext {
        native: step.native,
        client: contract,
        task: step.task,
        sources: step.labels,
        structured: None,
    });
    let (body, profile) = match prepared {
        Prepared::Compact { body, profile, .. } => (body, profile),
        Prepared::Native(reason) => return Answered::Native(NativeCause::Contract(reason)),
    };
    let sent = unstreamed(body)
        .and_then(|body| NativeEnvelope::parse(Protocol::OpenaiResponses, body).ok());
    let Some(sent) = sent else {
        let reason = zipthink_decision::NativeReason::UnsupportedRequest;
        return Answered::Native(NativeCause::Contract(reason));
    };

    let mut sent = stages.shorten(sent, spent).await;
    if !stages.enter(Event::Send).await {
        return refused(&step, NoResult::Stopped);
    }
    let body = match main_call(&step, &sent).await {
        Ok(body) => body,
        // The switch was set while it waited: the original goes instead.
        Err(NoResult::Call(error)) if refused_by_bypass(&error) && !budget.main_started() => {
            return Answered::Native(NativeCause::Bypass);
        }
        Err(reason) => return refused(&step, reason),
    };
    let texts = source_texts(step.store, step.caller, step.destination, step.retained).await;
    let mut generated = generate(profile, &body, true, &texts);
    spent.native_usage = generated.usage.take();
    *stop = generated.stop;
    if let Outcome::MissingContext(missing) = &generated.outcome
        && let Some(second) = stages.recover(missing, spent).await
    {
        match second {
            Ok((request, body)) => {
                sent = request;
                generated = generate(profile, &body, true, &texts);
                *stop = generated.stop;
            }
            Err(reason) => return refused(&step, reason),
        }
    }
    let scope = ArtifactScope::of(step.caller);
    let grounds = Grounds {
        sources: &texts,
        receipts: step.receipts,
        artifacts: step.artifacts,
        scope: &scope,
    };
    let decision = match validate(generated.outcome, &grounds, &texts) {
        Ok(decision) => decision,
        Err(failure) => {
            if failure.class == FailureClass::Repairable && !stages.enter(Event::Correct).await {
                return refused(&step, NoResult::Stopped);
            }
            let used = Arc::new(Mutex::new(None));
            let (kept, settle) = (used.clone(), step.settle);
            let observed = |id: &_, status, body: &[u8]| {
                *kept.lock().unwrap_or_else(|e| e.into_inner()) = Some(usage_of(body));
                settle(id, status, body)
            };
            let outcome = repair(
                failure,
                RepairStep {
                    coordinator: step.coordinator,
                    budget,
                    sent: &sent,
                    transport: step.transport,
                    headers: step.headers,
                    data_class: step.data_class,
                    origin: step.origin,
                    actions: step.actions,
                    price: step.price,
                    admit: step.admit,
                    settle: &observed,
                    profile,
                    grounds,
                    evidence: &texts,
                },
            )
            .await;
            let used = used.lock().unwrap_or_else(|e| e.into_inner()).take();
            let unread = matches!(&outcome.result, Err(RepairError::Call(error))
                if error.safe().delivery != DeliveryState::NotSent);
            spent.repair = used
                .or(unread.then_some(None))
                .map(|usage| HelperAttempt { usage });
            match outcome.result {
                Ok(decision) => decision,
                Err(error) => {
                    let class = match &error {
                        RepairError::Blocked(_, f) | RepairError::Exhausted(f) => f.class,
                        _ => FailureClass::Repairable,
                    };
                    return Answered::NoResult {
                        reason: NoResult::Invalid(class),
                        fallback_permitted: outcome.fallback_permitted,
                    };
                }
            }
        }
    };
    if !stages.enter(Event::Accept).await || stopped(budget) {
        return refused(&step, NoResult::Stopped);
    }

    if let Some(recipient) = record {
        let envelope = envelope(&step, &decision, recipient).await;
        if !stages.enter(Event::Check).await || stopped(budget) {
            return refused(&step, NoResult::Stopped);
        }
        budget.commit();
        if !stages.enter(Event::Deliver).await {
            return refused(&step, NoResult::Stopped);
        }
        return Answered::Record(Box::new(envelope));
    }

    let Some(template) = template(decision.task(), step.template) else {
        return refused(&step, NoResult::NoSafeOutput);
    };
    let expansion = match step.renderer {
        Some(renderer) => expand(&step, renderer, &decision, spent).await,
        None => None,
    };
    let fallback = Fallback {
        template: &template,
        artifacts: step.artifacts,
        scope: &scope,
    };
    if !stages.enter(Event::Check).await {
        return refused(&step, NoResult::Stopped);
    }
    let found = verify_render(&decision, expansion.as_ref(), &fallback, None);
    if stopped(budget) {
        return refused(&step, NoResult::Stopped);
    }
    let disposition = found.output.disposition();
    let Some(text) = found.output.delivered().cloned() else {
        return refused(&step, NoResult::NoSafeOutput);
    };
    budget.commit();
    if !stages.enter(Event::Deliver).await {
        return refused(&step, NoResult::Stopped);
    }
    Answered::Text {
        text,
        status: decision.status(),
        disposition,
    }
}

pub(crate) fn stopped(budget: &RunBudget) -> bool {
    budget.is_cancelled() || budget.remaining().is_zero()
}

fn refused(step: &OutputStep<'_>, reason: NoResult) -> Answered {
    Answered::NoResult {
        reason,
        fallback_permitted: may_replace(step.budget, step.actions)
            && !step.budget.remaining().is_zero(),
    }
}

/// The compact request is read whole before it is checked. The client chose
/// buffered delivery, so a streaming request is asked for in one piece. Every
/// other value keeps its bytes.
fn unstreamed(body: Vec<u8>) -> Option<Vec<u8>> {
    let mut fields: BTreeMap<String, &RawValue> = serde_json::from_slice(&body).ok()?;
    if fields.get("stream").is_none_or(|v| v.get() != "true") {
        return Some(body);
    }
    fields.insert("stream".into(), serde_json::from_str("false").ok()?);
    serde_json::to_vec(&fields).ok()
}

pub(crate) fn usage_of(body: &[u8]) -> Option<Vec<u8>> {
    Response::read(body).usage.map(|usage| usage.to_vec())
}

/// Sends the main call, reads it whole and settles it.
async fn main_call(step: &OutputStep<'_>, sent: &NativeEnvelope) -> Result<Vec<u8>, NoResult> {
    let bound = (step.price)(sent);
    let queued = step
        .admit
        .map(|queue| move || -> BoxFuture<'_, _> { queue() });
    let call = Call {
        kind: Kind::Main,
        transport: step.transport,
        native: sent,
        headers: step.headers,
        data_class: step.data_class,
        origin: step.origin,
        bound: &bound,
        admit: queued.as_ref().map(|admit| admit as Admit<'_>),
    };
    step.budget.optimized_main(true);
    let dispatched = step.coordinator.dispatch(step.budget, call).await;
    step.budget.optimized_main(false);
    let mut attempt = dispatched.map_err(NoResult::Call)?;
    let body = match attempt.read_to_end(MAX_REPLY).await {
        Ok(body) => body,
        Err(error) => {
            attempt.finish(None).await.map_err(NoResult::Call)?;
            return Err(NoResult::Call(error));
        }
    };
    let status = attempt.status();
    let evidence = (step.settle)(attempt.id(), status, &body);
    attempt.finish(evidence).await.map_err(NoResult::Call)?;
    match status {
        200..=299 => Ok(body),
        _ => Err(NoResult::Status(status)),
    }
}

/// The one renderer call. Any failure leaves the checked template.
async fn expand(
    step: &OutputStep<'_>,
    renderer: Renderer<'_>,
    decision: &ValidatedDecision,
    spent: &mut Accounting,
) -> Option<ProvisionalExpansion> {
    let budget = step.budget;
    // Nothing more is spent while a cost is unknown.
    if !budget.unresolved().is_empty() {
        return None;
    }
    let allowed = match renderer.transport.destination().renderer_fields() {
        Some(fields) => Allowlist::only(fields.iter().map(Alias::as_str)),
        None => Allowlist::all(),
    };
    let request = ExpansionRequest::new(decision, &allowed).ok()?;
    let body = renderer_body(renderer.model, &request);
    let native = NativeEnvelope::parse(Protocol::OpenaiResponses, body).ok()?;
    let bound = (renderer.price)(&native);
    // The client's headers belong to the main connection.
    let headers = HeaderMap::new();
    let call = Call {
        kind: Kind::Renderer,
        transport: renderer.transport,
        native: &native,
        headers: &headers,
        data_class: step.data_class,
        origin: step.origin,
        bound: &bound,
        admit: None,
    };
    let exchange = async {
        let mut attempt = step.coordinator.dispatch(budget, call).await?;
        spent.expansion = Some(HelperAttempt::default());
        let body = match attempt.read_to_end(MAX_REPLY).await {
            Ok(body) => body,
            Err(error) => {
                attempt.finish(None).await?;
                return Err(error);
            }
        };
        let status = attempt.status();
        spent.expansion = Some(HelperAttempt {
            usage: usage_of(&body),
        });
        let evidence = (renderer.settle)(attempt.id(), status, &body);
        attempt.finish(evidence).await?;
        match status {
            200..=299 => Ok(body),
            _ => Err(RunError::new(
                ErrorCode::UpstreamRejected,
                budget.trace_id().clone(),
            )),
        }
    };
    let reply = half_time(&*budget.0.clock, budget, exchange).await;
    // Dropped or failed after it may have left: its cost is unknown.
    if spent.expansion.is_none() && !budget.unresolved().is_empty() {
        spent.expansion = Some(HelperAttempt::default());
    }
    request.parse(&reply?.ok()?).ok()
}

/// The record, with a handle only for a source the recipient is authorized for
/// and can still read once the originating run has ended.
async fn envelope(
    step: &OutputStep<'_>,
    decision: &ValidatedDecision,
    recipient: Recipient<'_>,
) -> HandoffV1 {
    let mut live: BTreeMap<String, SourceHandle> = BTreeMap::new();
    // Request memory answers its own run only, so a recipient that claims to be
    // that run is given nothing.
    let later = recipient.caller.run != step.caller.run;
    for source in step.retained {
        let cited = decision.revisions().get(&source.alias) == Some(&source.revision);
        if !later || !cited || !recipient.references.contains(&source.alias) {
            continue;
        }
        let read = Resolve {
            handle: source.handle.clone(),
            revision: source.revision,
            ranges: vec![ByteRange::new(0, source.bytes)],
            destination: recipient.destination.clone(),
        };
        if step.store.resolve(recipient.caller, &read).await.is_ok() {
            live.insert(source.alias.clone(), source.handle.clone());
        }
    }
    let scope = RecipientScope {
        audience: zipthink_decision::Audience::Agent,
        project: recipient.caller.project().as_str().to_owned(),
        principal: recipient.caller.principal().as_str().to_owned(),
        session: recipient
            .caller
            .session
            .as_ref()
            .map(|s| s.as_str().to_owned()),
    };
    HandoffV1::new(decision, scope, recipient.references, &live)
}
