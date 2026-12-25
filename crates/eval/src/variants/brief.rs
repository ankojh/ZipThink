//! The original request with its eligible spans rewritten by a helper. Each
//! rewrite is verified against what it replaces before it may be sent.

use zipthink_context::{ByteCount, Grant, Profile, Route, brief, plan};
use zipthink_core::policy::Alias;

use crate::{
    jobs::{HelperPlan, HelperRoute, JobMode, Variant},
    variants::{index_under, verified},
};

/// The longest reply asked for. The checks take far less than it can hold.
pub(super) const MAX_HELPER_TOKENS: u64 = 2048;

pub(super) fn to_route(connection: &Alias) -> Route<'_> {
    Route {
        connection,
        external: true,
        // No policy setting says so yet; `allowed_connections` does that.
        local_only: false,
    }
}

/// `assisted` writes labelled lines, `keywords` drops filler words. Each is an
/// arm of its own, so their results are never pooled.
pub(super) struct Brief(pub(super) Profile);

impl Variant for Brief {
    fn id(&self) -> &str {
        match self.0 {
            Profile::Labeled => "assisted",
            Profile::Keywords => "keywords",
        }
    }

    fn modes(&self) -> &[JobMode] {
        &[JobMode::Offline, JobMode::Paid]
    }

    fn encoder(&self) -> Option<&str> {
        Some(brief::VERSION)
    }

    fn helper(&self, original: &[u8], route: &HelperRoute<'_>) -> Result<HelperPlan, &'static str> {
        let grant = Grant {
            destinations: route.destinations.clone(),
            ..Grant::default()
        };
        let context = index_under(original, &grant).ok_or("unsupported_request")?;
        let offered = plan(&context, &to_route(route.connection))?;
        let (user, scripted) = (offered.payload(), offered.scripted_reply());
        let (original, connection, profile) = (original.to_vec(), route.connection.clone(), self.0);
        Ok(HelperPlan {
            system: brief::INSTRUCTION,
            user,
            max_tokens: MAX_HELPER_TOKENS,
            scripted,
            accept: Box::new(move |reply| {
                // The same index and plan as above, from the same bytes.
                let context = index_under(&original, &grant).ok_or("unsupported_request")?;
                let offered = plan(&context, &to_route(&connection))?;
                let candidate = offered.accept(reply, profile, &ByteCount)?;
                let (envelope, note) = verified(&context, &candidate.proposals());
                match (envelope.changed(), note) {
                    (false, Some(reason)) => Err(reason),
                    _ => Ok((envelope, note, None)),
                }
            }),
        })
    }
}
