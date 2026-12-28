//! The one coordinator that every dispatch goes through.
//!
//! Make one [`RunBudget`] per admitted run and send every main, helper,
//! recovery, repair and fallback call through [`Coordinator::dispatch`]. It
//! holds cost in the ledger before the send, settles once after it, charges all
//! extra calls to one set of counters, retries only what is demonstrably safe
//! and stops at the run's deadline or cancellation.

mod attempt;
mod cancel;
mod evidence;
mod input;
mod meter;
mod output;
mod pipeline;
mod queue;
mod recovery;
mod repair;
mod switch;

pub use attempt::{Admit, Attempt, Call, Coordinator, Kind, Permit};
pub use cancel::{RunBudget, RunSpec};
pub use evidence::{Retained, source_texts};
pub use input::{
    HelperAsk, Input, InputChange, InputDraft, InputOptions, InputRecord, Second, draft, plan_input,
};
pub use meter::{
    BUCKETS_MS, Cache, Counts, Histogram, Labels, Latency, Meter, Metric, Outcome as Counted,
    Provider, RunMeter, Series,
};
pub use output::{
    Accounting, Answered, HelperAttempt, NoResult, OutputResult, OutputStep, Recipient, Renderer,
    Switches, deliver_output, half_time, helper_request, helper_text, renderer_body,
};
pub use pipeline::{
    Admitted, Compressor, Event, FinalRoute, PipelineResult, PipelineStep, Reply, RunState, Watch,
    run_pipeline, same_instructions, transition,
};
pub use queue::{Buffered, Class, Limits, PermitSet, Refused, Scheduler, Snapshot};
pub use recovery::{Outcome, Queue, Recovery, RecoveryError, RecoveryLimits, SecondCall, Step};
pub use repair::{Blocked, RepairError, RepairOutcome, RepairStep, Settle, repair};
pub use switch::Switch;
