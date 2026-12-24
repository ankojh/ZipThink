//! The original request with exact repeats replaced by numbered references.

use zipthink_context::{Context, Grant, Options, clean};
use zipthink_core::{NativeEnvelope, Protocol, RunError, RunId, TraceId};

use crate::{
    jobs::{JobMode, Variant},
    variants::Controls,
};

/// One main call of the job's model. The cleanup runs here, so there is no
/// helper call.
pub(super) struct Cleanup;

impl Variant for Cleanup {
    fn id(&self) -> &str {
        "cleanup"
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
    }

    fn prepare(&self, original: &[u8], controls: &Controls) -> Result<Vec<u8>, RunError> {
        Ok(self.arm(original, controls)?.0)
    }

    fn arm(
        &self,
        original: &[u8],
        _: &Controls,
    ) -> Result<(Vec<u8>, Option<&'static str>), RunError> {
        // A request that cannot be indexed is sent as it is, and says so.
        Ok(cleaned(original).unwrap_or((original.to_vec(), Some("unsupported_request"))))
    }
}

fn cleaned(original: &[u8]) -> Option<(Vec<u8>, Option<&'static str>)> {
    // Nothing is stored or traced here, so the IDs only fill the index.
    let run = RunId::new("run_00000000000000000000000000000000").ok()?;
    let trace = TraceId::new("trc_00000000000000000000000000000000").ok()?;
    let native = NativeEnvelope::parse(Protocol::AnthropicMessages, original).ok()?;
    let context = Context::index(&native, &run, &trace, &Grant::default()).ok()?;
    let cleaned = clean(&context, &Options::default());
    Some((cleaned.body().to_vec(), cleaned.suppressed()))
}
