//! Frozen evaluation suites and their isolated replay. This crate has no SQL or
//! provider transport code.

pub mod cases;
pub mod replay;

pub use cases::{Case, CaseV1, ManifestV1, ProviderInput, Split, Suite, SuiteError, freeze};
pub use replay::{ReplayContext, ReplayMode};
