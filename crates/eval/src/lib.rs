//! Frozen evaluation suites, their isolated replay and the jobs that compare
//! them. Only [`jobs`] touches SQL, and every paid call it makes goes through
//! the runtime coordinator and the ledger.

pub mod cases;
pub mod checks;
pub mod gates;
pub mod jobs;
pub mod metrics;
pub mod replay;
pub mod schedule;
pub mod score;
pub mod variants;

pub use cases::{Case, CaseV1, ManifestV1, ProviderInput, Split, Suite, SuiteError, freeze};
pub use replay::{ReplayContext, ReplayMode};
