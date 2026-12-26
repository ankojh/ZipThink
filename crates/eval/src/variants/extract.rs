//! The original request with only the passages that bear on it.

use zipthink_context::{SelectionOptions, select};
use zipthink_core::RunError;

use crate::{
    jobs::{JobMode, Variant},
    variants::{Controls, index, verified},
};

/// One main call of the job's model. The selection runs here, so there is no
/// helper call.
pub(super) struct Extract;

impl Variant for Extract {
    fn id(&self) -> &str {
        "extract"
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
        Ok(extracted(original).unwrap_or((original.to_vec(), Some("unsupported_request"))))
    }
}

fn extracted(original: &[u8]) -> Option<(Vec<u8>, Option<&'static str>)> {
    let context = index(original)?;
    let selection = select(&context, &SelectionOptions::default());
    if !selection.changed() {
        return Some((original.to_vec(), selection.suppressed()));
    }
    let (envelope, note) = verified(&context, &selection.proposals(&context));
    Some((envelope.body().to_vec(), note))
}
