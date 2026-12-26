//! Which strategy runs, and why every other one does not.
//!
//! [`select`] is a pure function of a [`Snapshot`] and the estimated routes. It
//! sends nothing and stores nothing, and the order of the routes does not
//! matter. Adaptive is this selection, never a route of its own.
//!
//! Each route is checked in three steps, and every failed rule is recorded:
//!
//! 1. Hard limits ([`RouteReasonKind::Permission`] and
//!    [`RouteReasonKind::Limit`]). Nothing skips them: not direct, bypass, a
//!    fixed choice, a retry or a fallback.
//! 2. Workload approval, for every optimized route on live traffic.
//! 3. Benefit over direct, only when the policy says `adaptive`.
//!
//! The result is a preview of permission. The runtime still reserves money,
//! counts calls and keeps the deadline for every call it makes.

use std::collections::BTreeSet;

use serde::Serialize;
use zipthink_core::{
    Limit,
    capability::{Registry, Resolution, SupportMode, Transform},
    config::Connection,
    policy::{
        Alias, Audience, EffectivePolicy, Format, Fraction, Mode, PolicyV1, Storage, Strategy,
        Streaming, Usd,
    },
};

use crate::{
    CacheState, Confidence, Estimate, ExpectedCost, Range, Reason, StageEstimate, StageRole,
    estimate::strategy_name,
};

/// When the client takes the answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Delivery {
    #[default]
    Immediate,
    /// Only after the final check. The client asked for this.
    Buffered,
}

/// What was negotiated for the answer, from `negotiate` or `negotiate_handoff`.
/// The default keeps the native answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutputContract {
    #[default]
    Native,
    /// Checked text for a person.
    Text,
    /// A handoff record for an agent.
    Record,
}

/// What this request is, as established by the caller.
#[derive(Debug, Clone, Copy)]
pub struct RequestFacts<'a> {
    /// The model the client asked for.
    pub model: &'a str,
    /// The data class of the content.
    pub data_class: &'a str,
    /// The native request asks for a stream.
    pub stream: bool,
    pub delivery: Delivery,
    pub output: OutputContract,
    /// The server knows the agent that receives a record and allows it.
    pub recipient_authorized: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Purpose {
    /// A client's request. Optimized routes need `mode: active` and approval.
    #[default]
    Live,
    /// A job over frozen cases, which is how approval is earned. It needs
    /// `mode: compare` or `active` and no approval. Never for client traffic.
    Comparison,
}

/// Everything a decision depends on besides the routes.
#[derive(Debug, Clone, Copy)]
pub struct Snapshot<'a> {
    pub policy: &'a EffectivePolicy,
    /// Only used to match a model alias with its pinned snapshot.
    pub registry: &'a Registry,
    pub registry_revision: Option<&'a str>,
    pub connections: &'a [Connection],
    pub request: RequestFacts<'a>,
    pub purpose: Purpose,
    /// The emergency switch: direct only, under the same hard limits.
    pub bypass: bool,
    /// Turns off adaptive selection without touching the direct checks.
    pub adaptive_disabled: bool,
}

/// A passed promotion gate for exactly this route's workload and models.
#[derive(Debug, Clone, Copy)]
pub struct Approval<'a> {
    pub revision: &'a str,
    /// The policy revision it was measured under.
    pub policy_revision: &'a str,
}

/// One concrete route. Its ID and strategy are those of the estimate.
#[derive(Debug, Clone, Copy)]
pub struct Route<'a> {
    pub estimate: &'a Estimate,
    /// What the registry says about each stage's request, in stage order. A
    /// missing one is unsupported.
    pub resolutions: &'a [Resolution],
    /// `None` is not approved.
    pub approval: Option<Approval<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteReasonKind {
    Permission,
    Limit,
    /// Approval, benefit or ranking.
    Preference,
}

macro_rules! worded {
    ($(#[$doc:meta])* $name:ident { $($variant:ident = $text:literal,)* }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant,)*
        }

        impl $name {
            /// Fixed wording with no request content.
            pub fn text(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }
        }
    };
}

worded! {
    /// One rule a route failed.
    RouteReason {
        // Permission.
        InvalidStages = "The route's calls do not fit its strategy.",
        StrategyNotPermitted = "The policy does not permit this strategy.",
        NotFixedChoice = "The policy fixes another strategy.",
        Bypass = "The emergency bypass is on.",
        AdaptiveDisabled = "Adaptive selection is switched off.",
        ModeNotActive = "The policy mode does not allow changing this request.",
        DestinationNotAllowed = "A connection is not allowed to receive the data.",
        DataClassNotAllowed = "A connection does not accept this class of data.",
        ModelNotAllowed = "A model is not allowed in its role.",
        SubstitutionNotAllowed = "The requested model may not be replaced.",
        UnsupportedRequest = "An endpoint does not support this request.",
        TransformNotSupported = "The endpoint does not support this change.",
        NoEligibleContent = "There is no content that may be changed.",
        CachedPrefixChanged = "It would change a cached prefix that must be kept.",
        NoOutputContract = "The client did not agree to a changed answer.",
        RecipientNotAuthorized = "The recipient is not authorized.",
        ImmediateDelivery = "The client takes the answer immediately.",
        StreamingPreserved = "The policy keeps the answer streaming.",
        ExactFormat = "The policy requires the provider's own answer format.",
        RendererFieldsDenied = "The renderer's connection may not receive the answer's fields.",
        // Limit.
        TooManyExtraCalls = "It needs more extra calls than allowed.",
        TooManyRecoveryRounds = "It needs more recovery rounds than allowed.",
        TooManyRepairs = "It needs more repairs than allowed.",
        PriceMissing = "A price is missing.",
        UnknownExposure = "Its highest possible cost is unknown.",
        OverSpendLimit = "Its highest possible cost is over the spending limit.",
        NoDurableLedger = "A spending limit cannot be kept without storage.",
        LatencyUnknown = "It is not shown to meet the deadline.",
        OverDeadline = "It may miss the deadline.",
        // Preference.
        NotApproved = "This workload has not been approved.",
        ApprovalStale = "The approval belongs to an older policy.",
        BaselineMissing = "The direct cost is unknown.",
        BaselineFree = "The direct request costs nothing.",
        BaselineUnreliable = "The direct cost estimate is not reliable.",
        EstimateUnreliable = "The cost estimate is not reliable.",
        SavingsBelowMinimum = "The expected saving is below the minimum.",
        RankedLower = "Another route ranks ahead of it.",
    }
}

impl RouteReason {
    pub fn kind(self) -> RouteReasonKind {
        use RouteReason::*;
        match self {
            TooManyExtraCalls
            | TooManyRecoveryRounds
            | TooManyRepairs
            | PriceMissing
            | UnknownExposure
            | OverSpendLimit
            | NoDurableLedger
            | LatencyUnknown
            | OverDeadline => RouteReasonKind::Limit,
            NotApproved | ApprovalStale | BaselineMissing | BaselineFree | BaselineUnreliable
            | EstimateUnreliable | SavingsBelowMinimum | RankedLower => RouteReasonKind::Preference,
            _ => RouteReasonKind::Permission,
        }
    }
}

worded! {
    /// The one thing to tell the operator about a plan.
    PrimaryReason {
        LowerCost = "This route is expected to cost enough less than direct.",
        FixedChoice = "The policy chooses this strategy.",
        FixedChoiceUnavailable = "The chosen strategy cannot run, so the request goes direct.",
        DirectByPolicy = "The policy chooses the direct request.",
        Bypass = "The emergency bypass is on.",
        ModeNotActive = "The policy mode sends requests unchanged.",
        AdaptiveDisabled = "Adaptive selection is switched off.",
        NoAlternative = "No other route was offered.",
        NoEligibleOptimization = "No other route is allowed within the limits.",
        NotApproved = "No other route is approved for this workload.",
        CachedPromptCheaper = "The cached prompt makes the direct request the better choice.",
        BaselineFree = "The direct request costs nothing.",
        BaselineUnknown = "The direct cost is not known well enough to compare.",
        EstimatesUnreliable = "The other estimates are not reliable enough.",
        InsufficientSavings = "No other route saves enough.",
    }
}

/// One call of a route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteCall {
    pub role: StageRole,
    pub connection: String,
    pub model: String,
}

/// A route that passed every hard limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelectedRoute {
    pub id: String,
    #[serde(serialize_with = "strategy_name")]
    pub strategy: Strategy,
    pub calls: Vec<RouteCall>,
    pub expected: Option<ExpectedCost>,
    pub exposure: Option<Usd>,
    pub latency_ms: Option<Range>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rejected {
    pub id: String,
    #[serde(serialize_with = "strategy_name")]
    pub strategy: Strategy,
    /// Never empty.
    pub reasons: BTreeSet<RouteReason>,
}

/// The saving against direct, its low end against the route's high end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Benefit {
    pub saved: Usd,
    /// Rounded down.
    #[serde(serialize_with = "fraction_text")]
    pub fraction: Fraction,
}

fn fraction_text<S: serde::Serializer>(value: &Fraction, to: S) -> Result<S::Ok, S::Error> {
    to.collect_str(value)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoutePlan {
    pub selected: SelectedRoute,
    /// Every other route, by ID.
    pub rejected: Vec<Rejected>,
    pub primary_reason: PrimaryReason,
    /// The selected route's latency is unknown; only the runtime's deadline
    /// holds it. Possible for direct alone.
    pub latency_unverified: bool,
    pub expected_benefit: Option<Benefit>,
    /// Direct routes that pass the hard limits on their own, best first. Empty
    /// when direct is selected or prohibited.
    pub allowed_fallbacks: Vec<SelectedRoute>,
    pub predicted_cache: CacheState,
    pub policy_revision: String,
    pub rate_version: String,
    pub registry_revision: Option<String>,
    /// Of the selected route, if approval let it run.
    pub approval_revision: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoRouteKind {
    /// Only spending, call or time limits stop at least one route.
    Limit,
    /// Nothing is permitted.
    Permission,
    /// Two routes share an ID, one is `adaptive`, or there is none.
    InvalidRoutes,
}

impl NoRouteKind {
    pub fn text(self) -> &'static str {
        match self {
            Self::Limit => "No route fits the spending, call or time limits.",
            Self::Permission => "No route is permitted.",
            Self::InvalidRoutes => "The offered routes are not valid.",
        }
    }
}

/// Nothing may be sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoRoute {
    pub kind: NoRouteKind,
    pub rejected: Vec<Rejected>,
    pub policy_revision: String,
}

impl std::fmt::Display for NoRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.kind.text())
    }
}

impl std::error::Error for NoRoute {}

struct Checked<'a> {
    route: Route<'a>,
    reasons: BTreeSet<RouteReason>,
}

impl Checked<'_> {
    fn id(&self) -> &str {
        &self.route.estimate.id
    }

    fn direct(&self) -> bool {
        self.route.estimate.strategy == Strategy::Direct
    }

    /// Passed every hard limit.
    fn allowed(&self) -> bool {
        self.reasons
            .iter()
            .all(|r| r.kind() == RouteReasonKind::Preference)
    }

    /// Dearest expected cost, extra calls, direct first, ID.
    fn rank(&self) -> (bool, Option<Usd>, usize, bool, &str) {
        let high = self.route.estimate.expected.map(|cost| cost.high);
        let extra = extra_calls(&self.route.estimate.stages);
        (high.is_none(), high, extra, !self.direct(), self.id())
    }

    fn selected(&self) -> SelectedRoute {
        let estimate = self.route.estimate;
        SelectedRoute {
            id: estimate.id.clone(),
            strategy: estimate.strategy,
            calls: estimate
                .stages
                .iter()
                .map(|stage| RouteCall {
                    role: stage.role,
                    connection: stage.connection.clone(),
                    model: stage.model.clone(),
                })
                .collect(),
            expected: estimate.expected,
            exposure: estimate.exposure.amount(),
            latency_ms: estimate.latency_ms,
        }
    }
}

fn extra_calls(stages: &[StageEstimate]) -> usize {
    let main = usize::from(stages.iter().any(|s| s.role == StageRole::Main));
    stages.len() - main
}

/// One main call, and only the helpers the strategy names.
fn stages_fit(strategy: Strategy, stages: &[StageEstimate]) -> bool {
    use StageRole::{Compressor, Main, Recovery, Renderer, Repair};
    let fits = |role| match role {
        Compressor => matches!(strategy, Strategy::Input | Strategy::Both),
        Renderer => matches!(strategy, Strategy::Output | Strategy::Both),
        Recovery | Repair => strategy != Strategy::Direct,
        _ => true,
    };
    stages.iter().filter(|s| s.role == Main).count() == 1 && stages.iter().all(|s| fits(s.role))
}

/// Destination, data class, model role and endpoint of one call.
fn call_limits(
    snapshot: &Snapshot,
    strategy: Strategy,
    stage: &StageEstimate,
    resolution: Option<&Resolution>,
    reasons: &mut BTreeSet<RouteReason>,
) {
    use RouteReason::*;
    let policy = snapshot.policy.policy();
    let connection = snapshot
        .connections
        .iter()
        .find(|c| c.alias.as_str() == stage.connection);
    let provider = connection.map_or("", |c| c.provider.as_str());
    // A name is the stage's model, or an alias pinned to it.
    let is = |name: &str| {
        name == stage.model || snapshot.registry.pin(provider, name) == Some(stage.model.as_str())
    };
    let listed = |set: &BTreeSet<Alias>, name: &str| set.iter().any(|a| a.as_str() == name);
    match connection {
        Some(c) if policy.allowed_connections.contains(&c.alias) => {
            if !listed(&c.data_classes, snapshot.request.data_class) {
                reasons.insert(DataClassNotAllowed);
            }
            if !c.models.iter().any(|model| is(model.as_str())) {
                reasons.insert(ModelNotAllowed);
            }
            if stage.role == StageRole::Renderer
                && c.renderer_fields.as_ref().is_some_and(BTreeSet::is_empty)
            {
                reasons.insert(RendererFieldsDenied);
            }
        }
        _ => {
            reasons.insert(DestinationNotAllowed);
        }
    }
    let helper = |model: &Alias| {
        model.is_model() && is(model.as_str()) && policy.allowed_models.contains(model)
    };
    match stage.role {
        StageRole::Compressor if !helper(&policy.compressor_model) => {
            reasons.insert(ModelNotAllowed);
        }
        StageRole::Renderer if !helper(&policy.renderer_model) => {
            reasons.insert(ModelNotAllowed);
        }
        StageRole::Compressor | StageRole::Renderer => {}
        _ if is(snapshot.request.model) => {}
        role => {
            // Direct and a direct fallback keep the client's bytes, so never
            // another model.
            let substitute = strategy != Strategy::Direct
                && role != StageRole::Fallback
                && policy.allow_main_model_substitution
                && helper(&policy.main_model);
            if !substitute {
                reasons.insert(SubstitutionNotAllowed);
            }
        }
    }
    let changed = match stage.role {
        StageRole::Main => transforms(strategy),
        _ => &[],
    };
    match resolution {
        Some(found) if found.mode != SupportMode::Unsupported => {
            if !changed.iter().all(|op| found.allowed_ops.contains(op)) {
                reasons.insert(TransformNotSupported);
            }
        }
        _ => {
            reasons.insert(UnsupportedRequest);
        }
    }
}

fn transforms(strategy: Strategy) -> &'static [Transform] {
    use Transform::{InputEdit, OutputRender};
    match strategy {
        Strategy::Direct | Strategy::Adaptive => &[],
        Strategy::Input => &[InputEdit],
        Strategy::Output | Strategy::Handoff => &[OutputRender],
        Strategy::Both => &[InputEdit, OutputRender],
    }
}

fn delivery_limits(
    snapshot: &Snapshot,
    policy: &PolicyV1,
    strategy: Strategy,
    reasons: &mut BTreeSet<RouteReason>,
) {
    use RouteReason::*;
    if !transforms(strategy).contains(&Transform::OutputRender) {
        return;
    }
    let request = snapshot.request;
    let wanted = if strategy == Strategy::Handoff {
        if policy.audience != Audience::Agent || !request.recipient_authorized {
            reasons.insert(RecipientNotAuthorized);
        }
        OutputContract::Record
    } else {
        OutputContract::Text
    };
    if request.output != wanted {
        reasons.insert(NoOutputContract);
    }
    if request.delivery != Delivery::Buffered {
        reasons.insert(ImmediateDelivery);
    }
    if request.stream && policy.streaming != Streaming::Buffered {
        reasons.insert(StreamingPreserved);
    }
    if policy.format == Format::Exact {
        reasons.insert(ExactFormat);
    }
}

fn hard_limits(snapshot: &Snapshot, route: &Route, reasons: &mut BTreeSet<RouteReason>) {
    use RouteReason::*;
    let policy = snapshot.policy.policy();
    let estimate = route.estimate;
    let strategy = estimate.strategy;
    let optimized = strategy != Strategy::Direct;
    let stages = &estimate.stages;
    if !stages_fit(strategy, stages) {
        reasons.insert(InvalidStages);
    }
    if !policy.strategy.covers(strategy) {
        reasons.insert(StrategyNotPermitted);
    } else if optimized && policy.strategy != Strategy::Adaptive && policy.strategy != strategy {
        reasons.insert(NotFixedChoice);
    }
    if optimized {
        if snapshot.bypass {
            reasons.insert(Bypass);
        }
        if snapshot.adaptive_disabled && policy.strategy == Strategy::Adaptive {
            reasons.insert(AdaptiveDisabled);
        }
        if !mode_allows(snapshot) {
            reasons.insert(ModeNotActive);
        }
    }

    for (index, stage) in stages.iter().enumerate() {
        let resolution = route.resolutions.get(index);
        call_limits(snapshot, strategy, stage, resolution, reasons);
    }
    if matches!(strategy, Strategy::Input | Strategy::Both) {
        if estimate.eligible_bytes == 0 {
            reasons.insert(NoEligibleContent);
        }
        if policy.preserve_cached_prefix && estimate.reasons.contains(&Reason::PrefixChanged) {
            reasons.insert(CachedPrefixChanged);
        }
    }
    delivery_limits(snapshot, policy, strategy, reasons);

    // As the run budget: observing allows no extra call.
    let extras = if policy.mode == Mode::Observe {
        0
    } else {
        policy.max_extra_calls
    };
    let of = |role| stages.iter().filter(|s| s.role == role).count();
    if extra_calls(stages) > extras as usize {
        reasons.insert(TooManyExtraCalls);
    }
    if of(StageRole::Recovery) > policy.max_recovery_rounds as usize {
        reasons.insert(TooManyRecoveryRounds);
    }
    if of(StageRole::Repair) > policy.max_repairs as usize {
        reasons.insert(TooManyRepairs);
    }

    // As the ledger: unknown never fits, and a cap of zero admits free work only.
    if estimate.reasons.contains(&Reason::PriceMissing) {
        reasons.insert(PriceMissing);
    }
    match estimate.exposure.amount() {
        None => {
            reasons.insert(UnknownExposure);
        }
        Some(amount) => {
            if !estimate.exposure.approves(policy.max_spend) {
                reasons.insert(OverSpendLimit);
            } else if policy.storage == Storage::None
                && Limit::Cap(policy.max_spend).without_ledger(amount).is_err()
            {
                reasons.insert(NoDurableLedger);
            }
        }
    }
    match estimate.latency_ms {
        Some(latency) if latency.high > policy.deadline_ms => {
            reasons.insert(OverDeadline);
        }
        None if optimized => {
            reasons.insert(LatencyUnknown);
        }
        _ => {}
    }
}

fn mode_allows(snapshot: &Snapshot) -> bool {
    let needed = match snapshot.purpose {
        Purpose::Live => Mode::Active,
        Purpose::Comparison => Mode::Compare,
    };
    snapshot.policy.policy().mode >= needed
}

fn approval(snapshot: &Snapshot, route: &Route, reasons: &mut BTreeSet<RouteReason>) {
    if route.estimate.strategy == Strategy::Direct || snapshot.purpose == Purpose::Comparison {
        return;
    }
    match route.approval {
        None => {
            reasons.insert(RouteReason::NotApproved);
        }
        Some(found) if found.policy_revision != snapshot.policy.revision() => {
            reasons.insert(RouteReason::ApprovalStale);
        }
        Some(_) => {}
    }
}

/// Direct's low end less the route's high end. `None` if either is unknown,
/// direct is free or the route may cost more.
fn saving(direct: Option<&Estimate>, route: &Estimate) -> Option<Benefit> {
    let low = direct?.expected?.low;
    let saved = low.nanos().checked_sub(route.expected?.high.nanos())?;
    let billionths = (u128::from(saved) * 1_000_000_000).checked_div(low.nanos().into())?;
    Some(Benefit {
        saved: Usd::from_nanos(saved)?,
        fraction: Fraction::from_billionths(u32::try_from(billionths).ok()?)?,
    })
}

fn benefit(
    policy: &PolicyV1,
    direct: Option<&Estimate>,
    route: &Estimate,
    reasons: &mut BTreeSet<RouteReason>,
) {
    use RouteReason::*;
    let usable = |e: &Estimate| e.confidence == Confidence::Calibrated;
    if !usable(route) || route.expected.is_none() {
        reasons.insert(EstimateUnreliable);
    }
    let Some((direct, cost)) = direct.and_then(|d| Some((d, d.expected?))) else {
        reasons.insert(BaselineMissing);
        return;
    };
    if cost.low == Usd::default() {
        reasons.insert(BaselineFree);
        return;
    }
    if !usable(direct) || direct.rate_version != route.rate_version {
        reasons.insert(BaselineUnreliable);
    }
    let Some(high) = route.expected.map(|cost| cost.high) else {
        return;
    };
    // (low - high) / low >= minimum, without dividing.
    let enough = cost.low.nanos().checked_sub(high.nanos()).is_some_and(|s| {
        u128::from(s) * 1_000_000_000
            >= u128::from(policy.min_savings.billionths()) * u128::from(cost.low.nanos())
    });
    if !enough {
        reasons.insert(SavingsBelowMinimum);
    }
}

/// Why direct was selected.
fn why_direct(snapshot: &Snapshot, routes: &[Checked], direct: &Estimate) -> PrimaryReason {
    use PrimaryReason as P;
    use RouteReason as R;
    let strategy = snapshot.policy.policy().strategy;
    if snapshot.bypass {
        return P::Bypass;
    }
    if !mode_allows(snapshot) {
        return P::ModeNotActive;
    }
    match strategy {
        Strategy::Direct => return P::DirectByPolicy,
        Strategy::Adaptive if snapshot.adaptive_disabled => return P::AdaptiveDisabled,
        Strategy::Adaptive => {}
        _ => return P::FixedChoiceUnavailable,
    }
    let others: Vec<&Checked> = routes.iter().filter(|c| !c.direct()).collect();
    if others.is_empty() {
        return P::NoAlternative;
    }
    let any = |reason| others.iter().any(|c| c.reasons.contains(&reason));
    // Among routes that only a preference held back.
    let held = |reason| {
        others
            .iter()
            .any(|c| c.allowed() && c.reasons.contains(&reason))
    };
    if direct.predicted_cache == CacheState::Warm
        && (any(R::CachedPrefixChanged) || held(R::SavingsBelowMinimum))
    {
        P::CachedPromptCheaper
    } else if !others.iter().any(|c| c.allowed()) {
        P::NoEligibleOptimization
    } else if others
        .iter()
        .filter(|c| c.allowed())
        .all(|c| c.reasons.contains(&R::NotApproved) || c.reasons.contains(&R::ApprovalStale))
    {
        P::NotApproved
    } else if held(R::BaselineFree) {
        P::BaselineFree
    } else if held(R::BaselineMissing) || held(R::BaselineUnreliable) {
        P::BaselineUnknown
    } else if held(R::EstimateUnreliable) {
        P::EstimatesUnreliable
    } else {
        P::InsufficientSavings
    }
}

/// The route to run, or why nothing may be sent.
///
/// With `strategy: adaptive`, direct and every optimized route that saves
/// enough are ranked by their dearest expected cost, extra calls, direct first
/// and ID. A fixed strategy takes its own best allowed route, without a benefit
/// test, and goes direct when it has none.
pub fn select(snapshot: &Snapshot, routes: &[Route]) -> Result<RoutePlan, NoRoute> {
    let policy = snapshot.policy.policy();
    let revision = || snapshot.policy.revision().to_owned();
    let mut routes = routes.to_vec();
    routes.sort_by(|a, b| a.estimate.id.cmp(&b.estimate.id));
    if routes.is_empty()
        || routes
            .windows(2)
            .any(|w| w[0].estimate.id == w[1].estimate.id)
        || routes
            .iter()
            .any(|r| r.estimate.strategy == Strategy::Adaptive)
    {
        return Err(NoRoute {
            kind: NoRouteKind::InvalidRoutes,
            rejected: Vec::new(),
            policy_revision: revision(),
        });
    }

    let mut checked: Vec<Checked> = routes
        .into_iter()
        .map(|route| {
            let mut reasons = BTreeSet::new();
            hard_limits(snapshot, &route, &mut reasons);
            approval(snapshot, &route, &mut reasons);
            Checked { route, reasons }
        })
        .collect();

    let adaptive = policy.strategy == Strategy::Adaptive;
    if adaptive {
        // The direct route that would run, or any if none may: a cost is still
        // a comparison when its route is prohibited.
        let direct = checked
            .iter()
            .filter(|c| c.direct())
            .min_by_key(|c| (!c.allowed(), c.rank()))
            .map(|c| c.route.estimate);
        for candidate in checked.iter_mut().filter(|c| !c.direct()) {
            benefit(
                policy,
                direct,
                candidate.route.estimate,
                &mut candidate.reasons,
            );
        }
    }

    // A fixed strategy comes before direct whatever it costs.
    let fixed = |c: &Checked| !adaptive && c.route.estimate.strategy == policy.strategy;
    let chosen = checked
        .iter()
        .enumerate()
        .filter(|(_, c)| c.reasons.is_empty())
        .min_by_key(|(_, c)| (!fixed(c), c.rank()))
        .map(|(index, _)| index);
    let Some(chosen) = chosen else {
        let has = |c: &Checked, kind| c.reasons.iter().any(|r| r.kind() == kind);
        let limited = checked
            .iter()
            .any(|c| has(c, RouteReasonKind::Limit) && !has(c, RouteReasonKind::Permission));
        return Err(NoRoute {
            kind: if limited {
                NoRouteKind::Limit
            } else {
                NoRouteKind::Permission
            },
            rejected: checked.iter().map(rejected).collect(),
            policy_revision: revision(),
        });
    };

    let direct = checked
        .iter()
        .filter(|c| c.direct())
        .min_by_key(|c| (!c.allowed(), c.rank()))
        .map(|c| c.route.estimate);
    for (index, candidate) in checked.iter_mut().enumerate() {
        if index != chosen && candidate.reasons.is_empty() {
            candidate.reasons.insert(RouteReason::RankedLower);
        }
    }
    let selected = &checked[chosen];
    let estimate = selected.route.estimate;
    let optimized = !selected.direct();
    let primary_reason = match (optimized, adaptive) {
        (true, true) => PrimaryReason::LowerCost,
        (true, false) => PrimaryReason::FixedChoice,
        (false, _) => why_direct(snapshot, &checked, estimate),
    };
    let mut fallbacks: Vec<&Checked> = checked
        .iter()
        .filter(|c| optimized && c.direct() && c.allowed())
        .collect();
    fallbacks.sort_by(|a, b| a.rank().cmp(&b.rank()));

    Ok(RoutePlan {
        selected: selected.selected(),
        rejected: checked
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != chosen)
            .map(|(_, c)| rejected(c))
            .collect(),
        primary_reason,
        latency_unverified: estimate.latency_ms.is_none(),
        expected_benefit: optimized.then(|| saving(direct, estimate)).flatten(),
        allowed_fallbacks: fallbacks.into_iter().map(Checked::selected).collect(),
        predicted_cache: estimate.predicted_cache,
        policy_revision: revision(),
        rate_version: estimate.rate_version.clone(),
        registry_revision: snapshot.registry_revision.map(str::to_owned),
        approval_revision: selected
            .route
            .approval
            .filter(|_| optimized && snapshot.purpose == Purpose::Live)
            .map(|a| a.revision.to_owned()),
    })
}

fn rejected(candidate: &Checked) -> Rejected {
    Rejected {
        id: candidate.id().to_owned(),
        strategy: candidate.route.estimate.strategy,
        reasons: candidate.reasons.clone(),
    }
}
