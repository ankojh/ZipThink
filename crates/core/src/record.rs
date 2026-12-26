//! Content-free records that a [`RunStore`](crate::ports::RunStore) takes and
//! returns. Client text that only has to be compared is hashed on the way in,
//! so a store never holds it.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::{
    id::{AttemptId, EndpointId, PrincipalId, ProjectId, RunId, SessionId, TaskId, TraceId},
    run::RunRequest,
};

/// Each part is length-prefixed, so parts cannot run into each other.
fn digest(domain: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in [domain.as_bytes()].iter().chain(parts) {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

/// An unkeyed SHA-256 of what a request asked for, to tell a retry from a
/// changed request. Anyone who can read it and guess the input can confirm the
/// guess, so it stays private.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn of(parts: &[&[u8]]) -> Self {
        Self(digest("zipthink.fingerprint.1", parts))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// The hash of a client's idempotency key. The key itself is not kept.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct IdempotencyKey([u8; 32]);

impl IdempotencyKey {
    /// `None` unless the key is 1 to 255 bytes.
    pub fn new(key: &str) -> Option<Self> {
        (1..=255)
            .contains(&key.len())
            .then(|| Self(digest("zipthink.idempotency.1", &[key.as_bytes()])))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

macro_rules! redacted {
    ($($name:ident),*) => {$(
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }
    )*};
}

redacted!(Fingerprint, IdempotencyKey);

/// One request to admit. A key is unique per project, principal and endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    pub project_id: ProjectId,
    pub principal_id: PrincipalId,
    pub session_id: Option<SessionId>,
    pub task_id: TaskId,
    /// The client named `task_id`, so it must already exist in the project.
    pub resumes_task: bool,
    pub run_id: RunId,
    pub trace_id: TraceId,
    pub endpoint: EndpointId,
    pub key: Option<IdempotencyKey>,
    pub fingerprint: Fingerprint,
}

impl Admission {
    pub fn new(
        request: &RunRequest,
        endpoint: EndpointId,
        key: Option<IdempotencyKey>,
        fingerprint: Fingerprint,
    ) -> Self {
        Self {
            project_id: request.project_id().clone(),
            principal_id: request.scope().principal.clone(),
            session_id: request.session_id().cloned(),
            task_id: request.task_id().clone(),
            resumes_task: request.resumes_task(),
            run_id: request.run_id().clone(),
            trace_id: request.trace_id().clone(),
            endpoint,
            key,
            fingerprint,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admitted {
    New(RunId),
    /// The key was seen before with this fingerprint: the earlier run.
    Existing(RunId),
}

/// Where one dispatch stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AttemptState {
    /// Nothing has been sent.
    Reserved,
    /// Recorded durably before the send. The provider may have the request.
    DispatchIntent,
    /// Settled. Without `dispatched_at_unix_ms` it ended without a send.
    Completed,
    /// Sent, or possibly sent, with no known result.
    Unresolved,
}

impl AttemptState {
    pub fn can_become(self, next: Self) -> bool {
        use AttemptState::{Completed, DispatchIntent, Reserved, Unresolved};
        matches!(
            (self, next),
            (Reserved, DispatchIntent | Completed)
                | (DispatchIntent, Completed | Unresolved)
                | (Unresolved, Completed)
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::DispatchIntent => "dispatch_intent",
            Self::Completed => "completed",
            Self::Unresolved => "unresolved",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [
            Self::Reserved,
            Self::DispatchIntent,
            Self::Completed,
            Self::Unresolved,
        ]
        .into_iter()
        .find(|state| state.as_str() == text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: SessionId,
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRecord {
    pub id: TaskId,
    /// The session the task began in.
    pub session_id: Option<SessionId>,
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRecord {
    pub id: RunId,
    pub task_id: TaskId,
    pub session_id: Option<SessionId>,
    pub principal_id: PrincipalId,
    pub trace_id: TraceId,
    pub endpoint: EndpointId,
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptRecord {
    pub id: AttemptId,
    pub run_id: RunId,
    pub state: AttemptState,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub dispatched_at_unix_ms: Option<u64>,
}

/// The last item of the previous page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub created_at_unix_ms: u64,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRequest {
    /// `None` starts with the newest.
    pub after: Option<Cursor>,
    pub limit: u32,
}

impl PageRequest {
    pub const MAX_LIMIT: u32 = 500;

    pub fn first(limit: u32) -> Self {
        Self { after: None, limit }
    }
}
