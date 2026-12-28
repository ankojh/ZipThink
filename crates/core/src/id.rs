//! Opaque typed identifiers. IDs carry no meaning and are never derived from content.

use std::fmt;

use serde::{Deserialize, Serialize};

const MAX_LEN: usize = 128;

/// An identifier was empty, too long or used a disallowed character, or the
/// operating system could not supply randomness. The rejected value is not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdError {
    /// Name of the identifier type.
    pub kind: &'static str,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}", self.kind)
    }
}

impl std::error::Error for IdError {}

macro_rules! ids {
    ($($(#[$doc:meta])* $name:ident => $prefix:literal,)*) => {$(
        $(#[$doc])*
        ///
        /// 1 to 128 ASCII letters, digits, `.`, `_`, `:` or `-`.
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Validates an existing identifier.
            pub fn new(value: impl Into<String>) -> Result<Self, IdError> {
                let value = value.into();
                let valid = (1..=MAX_LEN).contains(&value.len())
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b));
                if valid {
                    Ok(Self(value))
                } else {
                    Err(IdError { kind: stringify!($name) })
                }
            }

            /// Creates a random 128-bit identifier.
            pub fn generate() -> Result<Self, IdError> {
                let mut bytes = [0u8; 16];
                getrandom::fill(&mut bytes).map_err(|_| IdError { kind: stringify!($name) })?;
                Ok(Self(format!("{}_{:032x}", $prefix, u128::from_be_bytes(bytes))))
            }

            /// The identifier text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;
            fn try_from(value: String) -> Result<Self, IdError> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    )*};
}

ids! {
    /// An authenticated caller.
    PrincipalId => "prn",
    /// The isolation boundary for every stored object.
    ProjectId => "prj",
    /// A group of related turns.
    SessionId => "ses",
    /// A unit of work that can span several runs.
    TaskId => "task",
    /// One admitted client request.
    RunId => "run",
    /// A group of runs that share one budget, such as a comparison.
    JobId => "job",
    /// One dispatched provider call.
    AttemptId => "att",
    /// Server-assigned correlation ID for one run.
    TraceId => "trc",
    /// Opaque reference to protected source content.
    SourceRef => "src",
    /// The provider's request ID, safe to show to the caller.
    UpstreamRequestId => "req",
    /// A provider's ID for one tool call, as written in a native body.
    NativeActionId => "act",
    /// Handle to the block that proves how an action ended.
    EvidenceRef => "evd",
    /// A local route label such as `v1.responses`.
    EndpointId => "end",
    /// A bounded event label such as `over_budget`.
    ReasonCode => "reason",
    /// One entry of an audit history.
    AuditId => "aud",
}
