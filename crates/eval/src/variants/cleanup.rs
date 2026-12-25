//! The original request with exact repeats replaced by numbered references.

use zipthink_context::{Options, clean};
use zipthink_core::RunError;

use crate::{
    jobs::{JobMode, Variant},
    variants::{Controls, index, verified},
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
    let context = index(original)?;
    let cleaned = clean(&context, &Options::default());
    if !cleaned.changed() {
        return Some((original.to_vec(), cleaned.suppressed()));
    }
    let (envelope, note) = verified(&context, &cleaned.proposals(&context));
    Some((envelope.body().to_vec(), note))
}
