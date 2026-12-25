//! Source recovery: the types and the [`SourceStore`] trait that the request
//! memory, session storage and a caller's own store share. No I/O.
//!
//! A [`SourceHandle`] names a source. It grants nothing by itself: every read
//! is checked against the [`SourceCaller`] again. Every reason to refuse a
//! read is the same [`Unavailable`].

use std::{collections::BTreeSet, fmt, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    id::{PrincipalId, ProjectId, RunId, SessionId},
    policy::{Alias, PolicyV1, Retention, Storage},
    ports::BoxFuture,
    run::{Operation, RunRequest, Scope},
};

/// An opaque reference to one stored source. It is random, never derived from
/// content, and `Debug` hides it. Any string can be wrapped; one that a store
/// did not issue is simply unavailable.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SourceHandle(String);

impl SourceHandle {
    const MAX_LEN: usize = 128;

    /// Wraps untrusted text, such as a model's. It is never read as a path or URL.
    pub fn new(text: &str) -> Self {
        if text.len() <= Self::MAX_LEN {
            Self(text.into())
        } else {
            Self(String::new())
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether it has the form [`OsHandles`] writes. Says nothing of whether
    /// any store knows it.
    pub fn is_issued_form(&self) -> bool {
        self.0.strip_prefix("src_").is_some_and(|hex| {
            hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    }
}

impl fmt::Debug for SourceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SourceHandle(<redacted>)")
    }
}

/// Where handles come from, so that tests can fix them.
pub trait HandleSource: Send + Sync {
    /// `None` if no randomness is available.
    fn handle(&self) -> Option<SourceHandle>;
}

/// 256 bits from the operating system.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsHandles;

impl HandleSource for OsHandles {
    fn handle(&self) -> Option<SourceHandle> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).ok()?;
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        Some(SourceHandle(format!("src_{hex}")))
    }
}

/// A half-open byte range of a source's UTF-8 text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

impl ByteRange {
    pub fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }
}

/// Ordered ranges of one revision of one source, such as a block. A
/// transformation records what it replaced in this form, and a stored source
/// records what may be read. Its JSON is `contracts/v1/source.schema.json`; it
/// names bytes and grants no access to them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceMapping {
    /// A block ID or another server-side name. Never a path to open.
    pub source: String,
    pub revision: u32,
    /// Not empty, in order and without overlap.
    pub ranges: Vec<ByteRange>,
}

/// Bounds of a store. Each is checked without overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceLimits {
    pub item_bytes: u64,
    /// All sources one run stored.
    pub run_bytes: u64,
    /// The union of the ranges of one read.
    pub resolve_bytes: u64,
    /// Ranges in one mapping or read.
    pub ranges: usize,
    /// Sources one run stored.
    pub items: usize,
}

impl Default for SourceLimits {
    fn default() -> Self {
        Self {
            item_bytes: 8 << 20,
            run_bytes: 32 << 20,
            resolve_bytes: 1 << 20,
            ranges: 256,
            items: 4096,
        }
    }
}

/// The total length of `ranges`, if they are non-empty, in order, disjoint,
/// within `limit` in number and lie on character boundaries of `text`.
pub fn total_length(text: &str, ranges: &[ByteRange], limit: usize) -> Option<u64> {
    if ranges.is_empty() || ranges.len() > limit {
        return None;
    }
    let boundary = |at: u64| usize::try_from(at).is_ok_and(|at| text.is_char_boundary(at));
    let (mut end, mut total) = (0, 0u64);
    for range in ranges {
        if range.start < end || !boundary(range.start) || !boundary(range.end) {
            return None;
        }
        total = total.checked_add(range.end.checked_sub(range.start).filter(|&n| n > 0)?)?;
        end = range.end;
    }
    Some(total)
}

/// The bytes of `wanted`, joined in order, if each lies inside one allowed
/// range and all of them fit the limits. Nothing is copied otherwise.
pub fn authorized_bytes(
    text: &str,
    allowed: &[ByteRange],
    wanted: &[ByteRange],
    limits: &SourceLimits,
) -> Option<Recovered> {
    let total = total_length(text, wanted, limits.ranges)?;
    let inside = |w: &ByteRange| allowed.iter().any(|a| a.start <= w.start && w.end <= a.end);
    if total > limits.resolve_bytes || !wanted.iter().all(inside) {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(total).ok()?);
    for range in wanted {
        let range = usize::try_from(range.start).ok()?..usize::try_from(range.end).ok()?;
        bytes.extend_from_slice(text.as_bytes().get(range)?);
    }
    Some(Recovered(bytes))
}

/// The server's permission to keep a source past its run and to read it from a
/// later turn of the same session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionGrant {
    /// Where a kept source may still be sent.
    pub destinations: BTreeSet<Alias>,
}

/// Who stores or reads, from server-side facts only.
#[derive(Debug, Clone)]
pub struct SourceCaller {
    pub scope: Scope,
    pub session: Option<SessionId>,
    pub run: RunId,
    /// When the run ends, on the monotonic clock of
    /// [`Moment`](crate::Moment). No store waits or keeps request memory longer.
    pub deadline: Duration,
    grant: Option<SessionGrant>,
}

impl SourceCaller {
    /// A caller that may use only this run's memory.
    pub fn new(scope: Scope, session: Option<SessionId>, run: RunId, deadline: Duration) -> Self {
        Self {
            scope,
            session,
            run,
            deadline,
            grant: None,
        }
    }

    pub fn of(request: &RunRequest, deadline: Duration) -> Self {
        Self::new(
            request.scope().clone(),
            request.session_id().cloned(),
            request.run_id().clone(),
            deadline,
        )
    }

    /// Adds the cross-turn grant if the policy in force now allows session
    /// retention and there is a session. Otherwise removes it.
    pub fn with_retention(mut self, policy: &PolicyV1) -> Self {
        let retains = policy.source_retention == Retention::Session
            && policy.storage != Storage::None
            && self.session.is_some();
        self.grant = retains.then(|| SessionGrant {
            destinations: policy.allowed_connections.clone(),
        });
        self
    }

    pub fn grant(&self) -> Option<&SessionGrant> {
        self.grant.as_ref()
    }

    /// Whether the caller may use sources at all.
    pub fn may_run(&self) -> bool {
        self.scope.allows(Operation::Run)
    }

    pub fn project(&self) -> &ProjectId {
        &self.scope.project
    }

    pub fn principal(&self) -> &PrincipalId {
        &self.scope.principal
    }
}

/// One source to keep. `Debug` shows no content.
#[derive(Clone, Copy)]
pub struct NewSource<'a> {
    /// The name, revision and ranges that may be read.
    pub allowed: &'a SourceMapping,
    pub text: &'a str,
    /// Where its bytes may be sent.
    pub destinations: &'a BTreeSet<Alias>,
}

impl fmt::Debug for NewSource<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NewSource(<{} bytes redacted>)", self.text.len())
    }
}

#[derive(Debug, Clone)]
pub struct Resolve {
    pub handle: SourceHandle,
    pub revision: u32,
    pub ranges: Vec<ByteRange>,
    pub destination: Alias,
}

/// Authorized bytes, exactly as stored. `Debug` shows no content.
#[derive(Clone, PartialEq, Eq)]
pub struct Recovered(Vec<u8>);

impl Recovered {
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Recovered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Recovered(<{} bytes redacted>)", self.0.len())
    }
}

/// The only answer to a refused read or revocation: absent, foreign, stale,
/// expired, revoked, forbidden or malformed look the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unavailable;

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("source unavailable")
    }
}

impl std::error::Error for Unavailable {}

/// Why a source was not kept. The caller can still use it in this request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PutError {
    /// The caller, the policy or the run does not allow it.
    NotPermitted,
    /// Ranges that are empty, unordered or split a character.
    Invalid,
    /// Over a byte or count limit.
    TooLarge,
    /// Redaction would change it, so it may not be written to disk.
    Sensitive,
    Unavailable,
}

impl fmt::Display for PutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotPermitted => "source storage is not permitted",
            Self::Invalid => "the source ranges are invalid",
            Self::TooLarge => "the source is too large",
            Self::Sensitive => "the source holds text that may not be stored",
            Self::Unavailable => "source storage is unavailable",
        })
    }
}

impl std::error::Error for PutError {}

/// Checks a source before a store keeps it.
pub fn check_new(source: &NewSource<'_>, limits: &SourceLimits) -> Result<u64, PutError> {
    let length = u64::try_from(source.text.len()).map_err(|_| PutError::TooLarge)?;
    let name = &source.allowed.source;
    if length > limits.item_bytes || source.allowed.ranges.len() > limits.ranges {
        return Err(PutError::TooLarge);
    }
    if !(1..=256).contains(&name.len())
        || total_length(source.text, &source.allowed.ranges, limits.ranges).is_none()
    {
        return Err(PutError::Invalid);
    }
    Ok(length)
}

/// Keeps sources and gives authorized ranges of them back.
pub trait SourceStore: Send + Sync {
    fn put<'a>(
        &'a self,
        caller: &'a SourceCaller,
        source: NewSource<'a>,
    ) -> BoxFuture<'a, Result<SourceHandle, PutError>>;

    /// Ownership, revision, destination, ranges and expiry are checked on
    /// every call, and revocation and expiry again after the bytes are read.
    fn resolve<'a>(
        &'a self,
        caller: &'a SourceCaller,
        request: &'a Resolve,
    ) -> BoxFuture<'a, Result<Recovered, Unavailable>>;

    /// Ends one of the caller's handles. No later read returns its bytes.
    fn revoke<'a>(
        &'a self,
        caller: &'a SourceCaller,
        handle: &'a SourceHandle,
    ) -> BoxFuture<'a, Result<(), Unavailable>>;

    /// Removes what has expired and returns how many. Reads are denied at
    /// expiry whether or not this runs.
    fn expire(&self) -> BoxFuture<'_, Result<u32, Unavailable>>;
}

/// What a caller's own store holds and returns for one handle. Nothing in it is
/// trusted: it is checked before any byte is given out.
#[derive(Clone)]
pub struct CallerRecord {
    pub handle: SourceHandle,
    pub project: ProjectId,
    pub principal: PrincipalId,
    pub session: SessionId,
    pub allowed: SourceMapping,
    pub destinations: BTreeSet<Alias>,
    pub length: u64,
    pub expires_at_unix_ms: u64,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for CallerRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CallerRecord(<{} bytes redacted>)", self.bytes.len())
    }
}

/// A store the embedding application owns. Wrap it in
/// `zipthink_context::CallerStore`, which validates its answers and bounds it.
pub trait CallerSources: Send + Sync {
    /// `false` if it was not kept.
    fn save(&self, record: CallerRecord) -> BoxFuture<'_, bool>;

    fn fetch<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, Option<CallerRecord>>;

    /// `false` if it may still be held.
    fn remove<'a>(&'a self, handle: &'a SourceHandle) -> BoxFuture<'a, bool>;

    fn expire(&self) -> BoxFuture<'_, u32> {
        Box::pin(async { 0 })
    }
}
