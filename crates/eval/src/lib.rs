//! Frozen evaluation suites. This crate has no HTTP, SQL or provider code.

pub mod cases;

pub use cases::{Case, CaseV1, ManifestV1, ProviderInput, Split, Suite, SuiteError, freeze};
