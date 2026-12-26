//! The combined pipeline: `plan -> prepare -> main -> validate -> render ->
//! verify -> deliver -> terminal`, with one recovery, one repair and one direct
//! fallback inside the run's own budget.
//!
//! [`run_pipeline`] drives [`deliver_output`](crate::deliver_output), shortens
//! the compact request before it is sent, and answers directly when no checked
//! answer can be made. [`transition`] says which step may follow which. Every
//! exit, a dropped future included, releases the run's money hold and revokes
//! its sources. It is a library path that logs nothing; live `/v1/messages`
//! traffic does not use it.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zipthink_accounting::{Reservation, Unbounded};
use zipthink_context::{
    ByteCount, Changes, Context, EditKind, Grant, LineRange, Omission, OmissionReason,
    RunSourcesGuard,
};
use zipthink_core::{
    ActionReport, BoxFuture, ByteRange, CONTEXT_REQUEST_FORMAT, ContextRequest, Field,
    NativeEnvelope, NewSource, Protocol, RecoveryReason, SourceCaller, SourceHandle, SourceMapping,
    SourceStore,
    policy::{Alias, Strategy},
};
use zipthink_decision::{
    Artifacts, ClientOffer, Delivered, Disposition, FailureClass, MissingContext, NativeCause,
    NativeReason, Place, Receipts, SourceLabel, Status, Task, TemplateId,
};
use zipthink_planner::RoutePlan;
use zipthink_providers::{Transport, header::HeaderMap};

use crate::{
    attempt::{Admit, Call, Coordinator, Kind},
    cancel::RunBudget,
    evidence::Retained,
    input::{HelperAsk, Input, InputOptions, draft},
    output::{
        Accounting, Answered, HelperAttempt, NoResult, OutputStep, Recovered, Renderer, Stages,
        Switches, deliver_staged, half_time, stopped, usage_of,
    },
    recovery::{Outcome, Queue, Recovery, RecoveryError, RecoveryLimits, Step, may_replace},
    repair::Settle,
    switch::refused_by_bypass,
};

/// Largest reply that is read.
const MAX_REPLY: usize = 1 << 20;
/// The most a compressor may write.
const MAX_HELPER_TOKENS: u32 = 2048;

/// Where one run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Plan,
    Prepare,
    Main,
    Recover,
    Repair,
    Render,
    Verify,
    /// The run is committed to an answer, or making its one direct fallback.
    Deliver,
    Terminal,
}

/// What moves a run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The revisions are frozen.
    Planned,
    /// The main request is ready to leave.
    Send,
    /// The reply asks for text that was left out.
    Missing,
    /// The reply has the wrong shape.
    Correct,
    /// The reply validated.
    Accept,
    /// The answer goes to the final check.
    Check,
    /// An answer is committed.
    Deliver,
    /// The one direct call replaces the answer.
    FallBack,
    /// The run ends, however it ends.
    Finish,
}

/// The state after `event`, or `None` if it may not happen in `state`.
pub fn transition(state: RunState, event: Event) -> Option<RunState> {
    use Event as E;
    use RunState as S;
    Some(match (state, event) {
        (S::Terminal, _) => return None,
        (_, E::Finish) => S::Terminal,
        (S::Plan, E::Planned) => S::Prepare,
        (S::Prepare, E::Send) => S::Main,
        (S::Main, E::Missing) => S::Recover,
        (S::Main | S::Recover, E::Correct) => S::Repair,
        (S::Main | S::Recover | S::Repair, E::Accept) => S::Render,
        (S::Render, E::Check) => S::Verify,
        // A direct reply needs no check of its own.
        (S::Main | S::Verify, E::Deliver) => S::Deliver,
        (S::Main | S::Recover | S::Repair | S::Render | S::Verify, E::FallBack) => S::Deliver,
        _ => return None,
    })
}

/// Sees each state a run enters, before the step of that state.
pub trait Watch: Sync {
    fn entered(&self, state: RunState) -> BoxFuture<'_, ()>;
}

/// What one run was admitted with, read once. Nothing later reads newer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    /// Whether the request may be shortened.
    pub input: bool,
    /// Whether the answer may be a checked compact one.
    pub output: bool,
    /// Whether a direct route remains to fall back to.
    pub fallback: bool,
    /// Why the run is direct, if it is.
    pub reason: String,
    /// The model the client asked for.
    pub model: String,
    pub policy_revision: String,
    pub rate_version: String,
    pub registry_revision: Option<String>,
}

impl Admitted {
    pub fn of(plan: &RoutePlan, model: &str) -> Self {
        let strategy = plan.selected.strategy;
        let reason = serde_json::to_value(plan.primary_reason).ok();
        Self {
            input: matches!(strategy, Strategy::Input | Strategy::Both),
            output: matches!(strategy, Strategy::Output | Strategy::Both),
            fallback: !plan.allowed_fallbacks.is_empty(),
            reason: reason
                .and_then(|reason| reason.as_str().map(str::to_owned))
                .unwrap_or_default(),
            model: model.to_owned(),
            policy_revision: plan.policy_revision.clone(),
            rate_version: plan.rate_version.clone(),
            registry_revision: plan.registry_revision.clone(),
        }
    }
}

/// The smaller model that may rewrite part of the request.
#[derive(Clone, Copy)]
pub struct Compressor<'a> {
    pub transport: &'a Transport,
    /// A model the policy permits on that connection.
    pub model: &'a str,
    pub price: &'a (dyn Fn(&NativeEnvelope) -> Result<Reservation, Unbounded> + Send + Sync),
    pub settle: &'a Settle,
}

/// One admitted run. The fields it shares with [`OutputStep`] mean the same.
pub struct PipelineStep<'a> {
    pub coordinator: &'a Coordinator,
    pub budget: &'a RunBudget,
    pub admitted: Admitted,
    /// The caller's request: what every fallback sends, byte for byte.
    pub native: &'a NativeEnvelope,
    pub transport: &'a Transport,
    pub headers: &'a HeaderMap,
    pub data_class: &'a str,
    pub origin: Option<&'a str>,
    pub actions: &'a ActionReport,
    pub price: &'a (dyn Fn(&NativeEnvelope) -> Result<Reservation, Unbounded> + Send + Sync),
    pub admit: Option<&'a Queue>,
    pub settle: &'a Settle,
    pub input: InputOptions<'a>,
    pub compressor: Option<Compressor<'a>>,
    /// Where the request's content may go.
    pub grant: &'a Grant,
    /// The context request format the client named, if any.
    pub recovery: Option<&'a str>,
    pub task: Task,
    pub client: ClientOffer<'a>,
    pub destination: &'a Alias,
    pub receipts: &'a Receipts,
    pub artifacts: &'a Artifacts,
    pub template: TemplateId,
    pub renderer: Option<Renderer<'a>>,
    /// The run's own sources; every exit drops them, which revokes all.
    pub sources: RunSourcesGuard,
    pub caller: &'a SourceCaller,
    pub watch: Option<&'a dyn Watch>,
}

/// How the run was answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalRoute {
    Optimized,
    /// The original request, as the plan or the request required.
    Direct,
    /// The original request, after the optimized route gave no answer.
    Fallback,
}

#[derive(Debug)]
pub enum Reply {
    /// Only text that passed the final check.
    Text {
        text: Delivered,
        status: Status,
        disposition: Disposition,
    },
    /// The provider's own reply to the original request.
    Native(Vec<u8>),
}

#[derive(Debug)]
pub struct PipelineResult {
    pub answer: Result<Reply, NoResult>,
    pub route: FinalRoute,
    /// A fixed code: why the route is what it is.
    pub reason: String,
    /// Why the request was sent unshortened, if it was.
    pub input_reason: Option<&'static str>,
    pub spent: Accounting,
    pub admitted: Admitted,
    /// Every state entered, in order.
    pub states: Vec<RunState>,
}

struct Machine<'a> {
    states: Vec<RunState>,
    watch: Option<&'a dyn Watch>,
}

impl Machine<'_> {
    fn state(&self) -> RunState {
        self.states.last().copied().unwrap_or(RunState::Plan)
    }

    async fn advance(&mut self, event: Event) -> bool {
        let Some(next) = transition(self.state(), event) else {
            return false;
        };
        self.states.push(next);
        if let Some(watch) = self.watch {
            watch.entered(next).await;
        }
        true
    }
}

/// Releases what a run holds, on return and on drop alike.
struct Finalizer<'a> {
    budget: &'a RunBudget,
    _sources: RunSourcesGuard,
}

impl Drop for Finalizer<'_> {
    fn drop(&mut self) {
        // Held for a main call that may never be made. Attempts settle or keep
        // their own holds and permits.
        let held = self.budget.0.state().main_hold.take();
        drop(held);
    }
}

struct Optimizer<'a> {
    machine: Machine<'a>,
    coordinator: &'a Coordinator,
    budget: &'a RunBudget,
    transport: &'a Transport,
    headers: &'a HeaderMap,
    data_class: &'a str,
    origin: Option<&'a str>,
    actions: &'a ActionReport,
    price: &'a (dyn Fn(&NativeEnvelope) -> Result<Reservation, Unbounded> + Send + Sync),
    admit: Option<&'a Queue>,
    settle: &'a Settle,
    input: InputOptions<'a>,
    compressor: Option<Compressor<'a>>,
    grant: &'a Grant,
    recovery: Option<&'a str>,
    caller: &'a SourceCaller,
    store: &'a dyn SourceStore,
    /// The handle of each retained block's whole text.
    handles: BTreeMap<String, SourceHandle>,
    /// The shortened request's context and the edits in it.
    shortened: Option<(Context, Changes)>,
    input_reason: Option<&'static str>,
}

/// The pipeline's own steps, driven by the delivery.
impl Stages for Optimizer<'_> {
    async fn enter(&mut self, event: Event) -> bool {
        self.machine.advance(event).await
    }

    async fn shorten(&mut self, compact: NativeEnvelope, spent: &mut Accounting) -> NativeEnvelope {
        let spec = &self.budget.0.spec;
        let Ok(context) = Context::index(&compact, &spec.run, &spec.trace, self.grant) else {
            self.input_reason = Some("unsupported_request");
            return compact;
        };
        let options = self.input;
        let draft = draft(&context, &options);
        let reply = match draft.ask() {
            Some(ask) => Some(self.compress(ask, &compact, spent).await),
            None => None,
        };
        let reply = reply
            .as_ref()
            .map(|reply| reply.as_deref().map_err(|reason| *reason));
        let (input, changes) = draft.finish_keeping(reply);
        let body = match input {
            Input::Original(reason) => {
                self.input_reason = Some(reason);
                return compact;
            }
            Input::Verified(envelope, record) => {
                self.input_reason = record.note;
                envelope.body().to_vec()
            }
        };
        // The system prompt holds the reply contract.
        if !same_system(compact.bytes(), &body) {
            self.input_reason = Some("instruction_changed");
            return compact;
        }
        match NativeEnvelope::parse(Protocol::AnthropicMessages, body) {
            Ok(shortened) => {
                self.shortened = Some((context, changes));
                shortened
            }
            Err(_) => compact,
        }
    }

    async fn recover(
        &mut self,
        missing: &MissingContext,
        spent: &mut Accounting,
    ) -> Option<Recovered> {
        let (context, changes) = self.shortened.as_ref()?;
        let omissions: Vec<Omission> = changes
            .edits
            .iter()
            .zip(&changes.source_map)
            .filter(|(edit, _)| !matches!(edit.kind, EditKind::Marker { .. }))
            .filter_map(|(edit, map)| {
                Some(Omission {
                    block: edit.block.clone(),
                    bytes: *map.ranges.first()?,
                    lines: LineRange { first: 1, last: 1 },
                    reason: OmissionReason::NotRelevant,
                    handle: Some(self.handles.get(edit.block.as_str())?.clone()),
                })
            })
            .collect();
        if omissions.is_empty() {
            return None;
        }
        let mut recovery = Recovery::negotiate(
            self.recovery,
            context,
            changes.clone(),
            &omissions,
            RecoveryLimits::default(),
        )?;
        let request = serde_json::to_vec(&ContextRequest {
            reason: RecoveryReason::MissingEvidence,
            needs_context: missing.requests.clone(),
        })
        .ok()?;
        if !self.machine.advance(Event::Missing).await {
            return None;
        }
        let step = Step {
            coordinator: self.coordinator,
            budget: self.budget,
            store: self.store,
            caller: self.caller,
            transport: self.transport,
            headers: self.headers,
            data_class: self.data_class,
            origin: self.origin,
            actions: self.actions,
            price: self.price,
            counting: &ByteCount,
            admit: self.admit,
        };
        let mut second = match recovery.recover(&request, step).await {
            Ok(Outcome::Recovered(second)) => second,
            Ok(_) | Err(RecoveryError::InvalidContextRequest) => return None,
            Err(RecoveryError::Call(error)) => return Some(Err(NoResult::Call(error))),
        };
        spent.recovery = Some(HelperAttempt::default());
        let status = second.attempt.status();
        let body = match second.attempt.read_to_end(MAX_REPLY).await {
            Ok(body) => body,
            Err(error) => {
                let finished = second.attempt.finish(None).await;
                return Some(Err(NoResult::Call(finished.err().unwrap_or(error))));
            }
        };
        spent.recovery = Some(HelperAttempt {
            usage: usage_of(&body),
        });
        let evidence = (self.settle)(second.attempt.id(), status, &body);
        if let Err(error) = second.attempt.finish(evidence).await {
            return Some(Err(NoResult::Call(error)));
        }
        Some(match status {
            200..=299 => Ok((second.request, body)),
            _ => Err(NoResult::Status(status)),
        })
    }
}

impl Optimizer<'_> {
    /// The one compressor call, or why it gave nothing.
    async fn compress(
        &self,
        ask: HelperAsk,
        compact: &NativeEnvelope,
        spent: &mut Accounting,
    ) -> Result<String, &'static str> {
        let helper = self.compressor.ok_or("no_helper")?;
        let body = json!({
            "model": helper.model,
            "max_tokens": MAX_HELPER_TOKENS,
            "stream": false,
            "system": ask.system,
            "messages": [{"role": "user", "content": ask.user}],
        });
        let native =
            NativeEnvelope::parse(Protocol::AnthropicMessages, body.to_string().into_bytes())
                .map_err(|_| "unsupported_request")?;
        // The answer's money is put aside before a helper may spend any.
        let main = (self.price)(compact);
        self.coordinator
            .hold_main(self.budget, &main)
            .await
            .map_err(|_| "unaffordable")?;
        let bound = (helper.price)(&native);
        // The client's headers belong to the main connection.
        let headers = HeaderMap::new();
        let call = Call {
            kind: Kind::Compressor,
            transport: helper.transport,
            native: &native,
            headers: &headers,
            data_class: self.data_class,
            origin: self.origin,
            bound: &bound,
            admit: None,
        };
        let exchange = async {
            let mut attempt = self.coordinator.dispatch(self.budget, call).await.ok()?;
            spent.compressor = Some(HelperAttempt::default());
            let status = attempt.status();
            let Ok(body) = attempt.read_to_end(MAX_REPLY).await else {
                attempt.finish(None).await.ok()?;
                return None;
            };
            spent.compressor = Some(HelperAttempt {
                usage: usage_of(&body),
            });
            let evidence = (helper.settle)(attempt.id(), status, &body);
            attempt.finish(evidence).await.ok()?;
            (200..300).contains(&status).then_some(body)
        };
        let body = half_time(&*self.budget.0.clock, self.budget, exchange)
            .await
            .flatten()
            .ok_or("helper_failed")?;
        helper_text(&body).ok_or("helper_failed")
    }

    /// Sends a request as it is and takes the provider's reply to it.
    async fn send(
        &self,
        kind: Kind,
        native: &NativeEnvelope,
        usage: &mut Option<HelperAttempt>,
    ) -> Result<Vec<u8>, NoResult> {
        let bound = (self.price)(native);
        let queued = self
            .admit
            .map(|queue| move || -> BoxFuture<'_, _> { queue() });
        let call = Call {
            kind,
            transport: self.transport,
            native,
            headers: self.headers,
            data_class: self.data_class,
            origin: self.origin,
            bound: &bound,
            admit: queued.as_ref().map(|admit| admit as Admit<'_>),
        };
        let mut attempt = self
            .coordinator
            .dispatch(self.budget, call)
            .await
            .map_err(NoResult::Call)?;
        *usage = Some(HelperAttempt::default());
        let status = attempt.status();
        let body = match attempt.read_to_end(MAX_REPLY).await {
            Ok(body) => body,
            Err(error) => {
                attempt.finish(None).await.map_err(NoResult::Call)?;
                return Err(NoResult::Call(error));
            }
        };
        *usage = Some(HelperAttempt {
            usage: usage_of(&body),
        });
        let evidence = (self.settle)(attempt.id(), status, &body);
        attempt.finish(evidence).await.map_err(NoResult::Call)?;
        match status {
            200..=299 => Ok(body),
            _ => Err(NoResult::Status(status)),
        }
    }

    /// Commits to a provider reply, unless the run stopped while it came.
    async fn deliver(&mut self, body: Vec<u8>) -> Result<Reply, NoResult> {
        if stopped(self.budget) {
            return Err(NoResult::Stopped);
        }
        self.budget.commit();
        // Already there after a fallback.
        self.machine.advance(Event::Deliver).await;
        Ok(Reply::Native(body))
    }

    /// The original request as the main call, with `body` in its place if it
    /// was shortened.
    async fn direct(
        &mut self,
        native: &NativeEnvelope,
        spent: &mut Accounting,
    ) -> Result<Reply, NoResult> {
        // Already there if the changed request was refused before it left.
        if self.machine.state() != RunState::Main && !self.machine.advance(Event::Send).await {
            return Err(NoResult::Stopped);
        }
        let mut main = None;
        let reply = self.send(Kind::Main, native, &mut main).await;
        spent.native_usage = main.and_then(|main| main.usage);
        self.deliver(reply?).await
    }

    /// Whether the one direct call may replace a failed answer. The dispatch
    /// itself checks the money.
    fn may_fall_back(&self) -> bool {
        may_replace(self.budget, self.actions)
            && self.budget.extras_left() > 0
            && !self.budget.remaining().is_zero()
    }
}

/// Runs one admitted run to its one answer.
pub async fn run_pipeline(step: PipelineStep<'_>) -> PipelineResult {
    let admitted = step.admitted;
    let store = step.sources.shared();
    let finalizer = Finalizer {
        budget: step.budget,
        _sources: step.sources,
    };
    let mut optimizer = Optimizer {
        machine: Machine {
            states: vec![RunState::Plan],
            watch: step.watch,
        },
        coordinator: step.coordinator,
        budget: step.budget,
        transport: step.transport,
        headers: step.headers,
        data_class: step.data_class,
        origin: step.origin,
        actions: step.actions,
        price: step.price,
        admit: step.admit,
        settle: step.settle,
        input: step.input,
        compressor: step.compressor,
        grant: step.grant,
        recovery: step.recovery.filter(|f| *f == CONTEXT_REQUEST_FORMAT),
        caller: step.caller,
        store: &*store,
        handles: BTreeMap::new(),
        shortened: None,
        input_reason: None,
    };
    if let Some(watch) = step.watch {
        watch.entered(RunState::Plan).await;
    }
    optimizer.machine.advance(Event::Planned).await;

    let mut spent = Accounting::default();
    let mut route = FinalRoute::Direct;
    let mut reason = admitted.reason.clone();
    let answer = if admitted.output {
        let (labels, retained) = retain(&mut optimizer, step.native).await;
        if !admitted.input {
            optimizer.input = InputOptions {
                cleanup: false,
                ..InputOptions::default()
            };
        }
        let delivery = OutputStep {
            coordinator: step.coordinator,
            budget: step.budget,
            native: step.native,
            transport: step.transport,
            headers: step.headers,
            data_class: step.data_class,
            origin: step.origin,
            actions: step.actions,
            price: step.price,
            admit: step.admit,
            settle: step.settle,
            switches: Switches {
                output: true,
                handoff: false,
            },
            task: step.task,
            client: step.client,
            labels: &labels,
            retained: &retained,
            store: &*store,
            caller: step.caller,
            destination: step.destination,
            receipts: step.receipts,
            artifacts: step.artifacts,
            template: step.template,
            renderer: step.renderer,
            recipient: None,
        };
        let result = deliver_staged(delivery, &mut optimizer).await;
        spent = result.spent;
        match result.answer {
            // Nothing was sent: the original is the main call.
            Answered::Native(cause) => {
                reason = native_code(cause).to_owned();
                optimizer.direct(step.native, &mut spent).await
            }
            Answered::Text {
                text,
                status,
                disposition,
            } => {
                route = FinalRoute::Optimized;
                reason = "combined".into();
                Ok(Reply::Text {
                    text,
                    status,
                    disposition,
                })
            }
            Answered::Record(_) => Err(NoResult::NoSafeOutput),
            Answered::NoResult {
                reason: failed,
                fallback_permitted,
            } => {
                route = FinalRoute::Optimized;
                reason = failure_code(&failed).to_owned();
                let permitted = fallback_permitted
                    && admitted.fallback
                    && optimizer.may_fall_back()
                    && optimizer.machine.advance(Event::FallBack).await;
                if permitted {
                    route = FinalRoute::Fallback;
                    let fallback = &mut spent.fallback;
                    match optimizer.send(Kind::Fallback, step.native, fallback).await {
                        Ok(body) => optimizer.deliver(body).await,
                        Err(error) => Err(error),
                    }
                } else {
                    Err(failed)
                }
            }
        }
    } else if admitted.input {
        route = FinalRoute::Optimized;
        let original = NativeEnvelope::parse(step.native.protocol(), step.native.bytes().to_vec());
        match original {
            Ok(original) => {
                let sent = optimizer.shorten(original, &mut spent).await;
                reason = "input_only".into();
                step.budget
                    .optimized_main(sent.bytes() != step.native.bytes());
                let reply = optimizer.direct(&sent, &mut spent).await;
                step.budget.optimized_main(false);
                match reply {
                    Err(NoResult::Call(error))
                        if refused_by_bypass(&error) && !step.budget.main_started() =>
                    {
                        route = FinalRoute::Direct;
                        reason = "bypass".into();
                        optimizer.direct(step.native, &mut spent).await
                    }
                    reply => reply,
                }
            }
            Err(_) => optimizer.direct(step.native, &mut spent).await,
        }
    } else {
        optimizer.direct(step.native, &mut spent).await
    };

    optimizer.machine.advance(Event::Finish).await;
    drop(finalizer);
    PipelineResult {
        answer,
        route,
        reason,
        input_reason: optimizer.input_reason,
        spent,
        admitted,
        states: optimizer.machine.states,
    }
}

/// Puts the text of every message block into the run's sources, and names each
/// for the model. A block that cannot be held is not offered.
async fn retain(
    optimizer: &mut Optimizer<'_>,
    native: &NativeEnvelope,
) -> (Vec<SourceLabel>, Vec<Retained>) {
    let (mut labels, mut retained) = (Vec::new(), Vec::new());
    let spec = &optimizer.budget.0.spec;
    let Ok(context) = Context::index(native, &spec.run, &spec.trace, optimizer.grant) else {
        return (labels, retained);
    };
    for block in context.blocks() {
        let path = block.native_path;
        let (Field::Messages, Some(item), None, Some(text)) =
            (path.field, path.item, path.nested, &block.text)
        else {
            continue;
        };
        let text = text.content();
        let allowed = SourceMapping {
            source: block.id.as_str().to_owned(),
            revision: 1,
            ranges: vec![ByteRange::new(0, text.len() as u64)],
        };
        let source = NewSource {
            allowed: &allowed,
            text,
            destinations: &block.destinations,
        };
        let Ok(handle) = optimizer.store.put(optimizer.caller, source).await else {
            continue;
        };
        let (Ok(message), Ok(part)) = (
            u32::try_from(item + 1),
            u32::try_from(path.part.unwrap_or(0) + 1),
        ) else {
            continue;
        };
        let alias = format!("src{}", labels.len() + 1);
        optimizer
            .handles
            .insert(block.id.as_str().to_owned(), handle.clone());
        labels.push(SourceLabel {
            alias: alias.clone(),
            revision: 1,
            place: Place {
                message: Some(message),
                block: part,
            },
        });
        retained.push(Retained {
            alias,
            handle,
            revision: 1,
            bytes: text.len() as u64,
        });
    }
    (labels, retained)
}

/// Whether two request bodies have the same `system` value.
pub fn same_system(a: &[u8], b: &[u8]) -> bool {
    let system = |body| serde_json::from_slice::<Value>(body).map(|v| v["system"].clone());
    matches!((system(a), system(b)), (Ok(a), Ok(b)) if a == b)
}

/// The text of a helper's finished message.
fn helper_text(body: &[u8]) -> Option<String> {
    let reply: Value = serde_json::from_slice(body).ok()?;
    if reply["stop_reason"] != "end_turn" {
        return None;
    }
    let parts = reply["content"].as_array()?.iter();
    Some(
        parts
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect(),
    )
}

fn native_code(cause: NativeCause) -> &'static str {
    match cause {
        NativeCause::ImmediateStream => "immediate_delivery",
        NativeCause::Disabled => "disabled",
        NativeCause::Bypass => "bypass",
        NativeCause::NoRecipient => "recipient_not_authorized",
        NativeCause::Contract(NativeReason::Tools) => "tools",
        _ => "no_output_contract",
    }
}

fn failure_code(failure: &NoResult) -> &'static str {
    match failure {
        NoResult::Call(_) => "call_failed",
        NoResult::Status(_) => "provider_error",
        NoResult::Invalid(FailureClass::MissingContext) => "missing_context",
        NoResult::Invalid(FailureClass::Repairable) => "invalid_record",
        NoResult::Invalid(FailureClass::Rejected) => "unsupported_claim",
        NoResult::Invalid(FailureClass::Terminal) => "unfinished_answer",
        NoResult::NoSafeOutput => "no_safe_output",
        NoResult::Stopped => "stopped",
    }
}
