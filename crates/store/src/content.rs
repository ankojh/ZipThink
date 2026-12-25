//! Opt-in captured content: what is kept, who may read it, and how it goes away.
//!
//! [`resolve`] picks the storage mode before any run is created. Content is
//! redacted, then sealed with XChaCha20-Poly1305 under a key that lives outside
//! the database. The stored project, run, stage, revision, owner, rule, key
//! reference and expiry are bound to each item, so moving or editing a row makes
//! it unreadable.
//!
//! Deleting a run's content is recorded first in a revocation list beside the
//! database, which [`SqliteStore::backup`] does not copy, and then in one
//! transaction that denies every read. Removing the bytes is separate work that
//! [`ContentStore::cleanup`] does in batches and resumes after a restart.
//! Sources retained for a session ([`crate::sources`]) are removed in that same
//! transaction, and expire in the same cleanup.

use std::{
    collections::HashSet,
    ffi::OsString,
    fmt,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, RwLock},
    time::Duration,
};

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use zeroize::Zeroizing;
use zipthink_core::{
    BoxFuture, ChangeRecord, Clock, NativeEnvelope, PrincipalId, ProjectId, RunId, Scope,
    StoreError, TraceId,
    changes::SentContext,
    policy::{PolicyV1, Retention, Storage},
    run::Operation,
};

use crate::{
    MemoryStore, OpenError, SqliteStore, millis, now,
    redact::{RULE, redact},
    sqlite::{private_file, sync_directory},
    store_error,
};

/// The revocation list inside the data directory.
pub const REVOCATION_FILE: &str = "content.revoked";
const LIST_HEADER: &str = "zipthink-revocations 1 ";
/// Largest item that is captured.
pub const MAX_ITEM_BYTES: usize = 8 * 1024 * 1024;
/// Most items one cleanup call handles.
const MAX_BATCH: u32 = 100;

/// Resolves a key reference to 64 hex digits, from outside the database.
pub type KeyLookup = Arc<dyn Fn(&str) -> Option<OsString> + Send + Sync>;

/// How to capture. Holds no key.
#[derive(Clone)]
pub struct CaptureSettings {
    /// The name given to `keys`, such as an environment variable.
    pub key_ref: String,
    pub keys: KeyLookup,
    /// How long an item can be read. This is not the source recovery lifetime.
    pub ttl: Duration,
    /// Exact values to remove from any content, such as the server's own keys.
    pub secrets: Vec<String>,
}

impl CaptureSettings {
    pub const DEFAULT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
    pub const MAX_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
}

impl fmt::Debug for CaptureSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureSettings")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

/// Why a key cannot be used. Never carries the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    Missing,
    /// Not 64 hex digits, or a reference that is not 1 to 128 bytes.
    Malformed,
    /// Not the key that sealed this reference's earlier items.
    Wrong,
}

/// Why nothing was done. Carries no content, key or driver message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContentError {
    /// The policy or the scope does not allow it, or capture is off.
    NotPermitted,
    Key(KeyError),
    /// Not a JSON object, so no allowlist applies.
    NotRedactable,
    TooLarge,
    /// Absent, another project's or principal's, deleted or expired.
    NotFound,
    /// The revision exists.
    Conflict,
    /// The revocation list is missing, unsafe or belongs to another database.
    Revocations,
    Open(OpenError),
    Unavailable,
}

impl fmt::Display for ContentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotPermitted => "content capture is not permitted",
            Self::Key(KeyError::Missing) => "the content key is missing",
            Self::Key(KeyError::Malformed) => "the content key is not 64 hex digits",
            Self::Key(KeyError::Wrong) => "the content key does not match stored content",
            Self::NotRedactable => "the content cannot be redacted",
            Self::TooLarge => "the content is too large",
            Self::NotFound => "not found",
            Self::Conflict => "the content revision exists",
            Self::Revocations => "the revocation list is missing or does not match",
            Self::Open(error) => return error.fmt(f),
            Self::Unavailable => "content storage is unavailable",
        })
    }
}

impl std::error::Error for ContentError {}

impl From<StoreError> for ContentError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::NotFound => Self::NotFound,
            StoreError::Conflict => Self::Conflict,
            _ => Self::Unavailable,
        }
    }
}

pub(crate) fn database(error: sqlx::Error) -> ContentError {
    store_error(error).into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentStage {
    Request,
    /// The body sent upstream, kept only when it differs from the request.
    Sent,
    /// The validated decision.
    Decision,
    /// The delivered answer.
    Response,
}

impl ContentStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Sent => "sent",
            Self::Decision => "decision",
            Self::Response => "response",
        }
    }
}

/// The answer to a read. Every reason to refuse looks the same.
#[derive(Clone, PartialEq, Eq)]
pub enum ContentRead {
    Allowed(Vec<u8>),
    Unavailable,
}

impl fmt::Debug for ContentRead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Allowed(_) => "Allowed(<redacted>)",
            Self::Unavailable => "Unavailable",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeKind {
    Ciphertext,
    Diff,
    SearchRecord,
    Export,
    CachedView,
}

impl PurgeKind {
    const ALL: [Self; 5] = [
        Self::Ciphertext,
        Self::Diff,
        Self::SearchRecord,
        Self::Export,
        Self::CachedView,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ciphertext => "ciphertext",
            Self::Diff => "diff",
            Self::SearchRecord => "search_record",
            Self::Export => "export",
            Self::CachedView => "cached_view",
        }
    }
}

/// One derived object to remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeItem {
    pub project: ProjectId,
    pub run: RunId,
    pub kind: PurgeKind,
    pub reference: String,
    pub version: u64,
}

/// Removes one kind of derived object. It must succeed for an object already
/// gone, and must keep one rebuilt with a version above the item's.
pub trait DerivedPurger: Send + Sync {
    fn kind(&self) -> PurgeKind;
    fn purge<'a>(&'a self, item: &'a PurgeItem) -> BoxFuture<'a, Result<(), StoreError>>;
}

/// The storage mode in force, with the stores it allows.
pub enum Persistence {
    /// `privacy.storage: none`. No file is created.
    NoStorage(Arc<MemoryStore>),
    /// Runs and events only. The content store can delete and expire what an
    /// earlier capture left, and cannot write or read.
    Metadata(Arc<SqliteStore>, Arc<ContentStore>),
    Capture(Arc<SqliteStore>, Arc<ContentStore>),
}

/// Resolves the mode of an installation's policy and opens its stores. Capture
/// without a usable key is refused; it never becomes plaintext or another mode.
pub async fn resolve(
    policy: &PolicyV1,
    directory: &Path,
    capture: Option<CaptureSettings>,
    clock: Arc<dyn Clock>,
) -> Result<Persistence, ContentError> {
    if policy.storage == Storage::None {
        return Ok(Persistence::NoStorage(Arc::new(MemoryStore::new(clock))));
    }
    let capture = if policy.capture_content {
        let capture = capture.ok_or(ContentError::Key(KeyError::Missing))?;
        // Before anything is created.
        cipher(&capture.keys, &capture.key_ref)?;
        Some(capture)
    } else {
        None
    };
    let store = SqliteStore::open(directory, clock.clone())
        .await
        .map_err(ContentError::Open)?;
    let store = Arc::new(store);
    let opened = async {
        let content = ContentStore::open(store.clone(), clock).await?;
        // Turning retention off ends what was retained, for good.
        if policy.source_retention != Retention::Session {
            content.drop_retained().await?;
        }
        match capture {
            None => Ok((content, false)),
            Some(capture) => Ok((content.with_capture(capture).await?, true)),
        }
    }
    .await;
    match opened {
        Ok((content, false)) => Ok(Persistence::Metadata(store, Arc::new(content))),
        Ok((content, true)) => Ok(Persistence::Capture(store, Arc::new(content))),
        Err(error) => {
            // Releases the directory lock before the caller can try again.
            if let Some(store) = Arc::into_inner(store) {
                store.close().await;
            }
            Err(error)
        }
    }
}

pub(crate) fn cipher(keys: &KeyLookup, key_ref: &str) -> Result<XChaCha20Poly1305, ContentError> {
    let malformed = ContentError::Key(KeyError::Malformed);
    if !(1..=128).contains(&key_ref.len()) {
        return Err(malformed);
    }
    let value = keys(key_ref).ok_or(ContentError::Key(KeyError::Missing))?;
    let value = Zeroizing::new(value.into_encoded_bytes());
    if value.len() != 64 || !value.iter().all(u8::is_ascii_hexdigit) {
        return Err(malformed);
    }
    let mut key = Zeroizing::new([0u8; 32]);
    let digit = |b: u8| (b as char).to_digit(16).unwrap_or(0) as u8;
    for (byte, pair) in key.iter_mut().zip(value.chunks(2)) {
        *byte = digit(pair[0]) << 4 | digit(pair[1]);
    }
    XChaCha20Poly1305::new_from_slice(key.as_slice()).map_err(|_| malformed)
}

/// Length-prefixed, so that parts cannot run into each other.
pub(crate) fn bound(parts: &[&str]) -> Vec<u8> {
    let mut data = Vec::new();
    for part in parts {
        data.extend((part.len() as u64).to_be_bytes());
        data.extend(part.as_bytes());
    }
    data
}

pub(crate) fn seal(
    cipher: &XChaCha20Poly1305,
    text: &[u8],
    aad: &[u8],
) -> Result<([u8; 24], Vec<u8>), ContentError> {
    let mut nonce = [0u8; 24];
    getrandom::fill(&mut nonce).map_err(|_| ContentError::Unavailable)?;
    let payload = Payload { msg: text, aad };
    let sealed = cipher
        .encrypt(&XNonce::from(nonce), payload)
        .map_err(|_| ContentError::Unavailable)?;
    Ok((nonce, sealed))
}

pub(crate) fn unseal(
    cipher: &XChaCha20Poly1305,
    nonce: Vec<u8>,
    sealed: &[u8],
    aad: &[u8],
) -> Option<Vec<u8>> {
    let nonce: [u8; 24] = nonce.try_into().ok()?;
    let payload = Payload { msg: sealed, aad };
    cipher.decrypt(&XNonce::from(nonce), payload).ok()
}

/// What an item's ciphertext is bound to.
struct Binding<'a> {
    project: &'a str,
    run: &'a str,
    stage: &'a str,
    revision: i64,
    owner: &'a str,
    rule: &'a str,
    key_ref: &'a str,
    expires: i64,
}

impl Binding<'_> {
    fn bytes(&self) -> Vec<u8> {
        bound(&[
            "zipthink.content.1",
            self.project,
            self.run,
            self.stage,
            &self.revision.to_string(),
            self.owner,
            self.rule,
            self.key_ref,
            &self.expires.to_string(),
        ])
    }
}

fn key_check(key_ref: &str) -> Vec<u8> {
    bound(&["zipthink.keycheck.1", key_ref])
}

/// Refuses a key that differs from the one the reference was first used with.
pub(crate) async fn check_key(
    connection: &mut SqliteConnection,
    cipher: &XChaCha20Poly1305,
    key_ref: &str,
) -> Result<(), ContentError> {
    let row = sqlx::query("SELECT nonce, sealed FROM content_keys WHERE key_ref = ?1")
        .bind(key_ref)
        .fetch_optional(&mut *connection)
        .await
        .map_err(database)?;
    if let Some(row) = row {
        let nonce = row.try_get("nonce").map_err(database)?;
        let sealed: Vec<u8> = row.try_get("sealed").map_err(database)?;
        return unseal(cipher, nonce, &sealed, &key_check(key_ref))
            .map(drop)
            .ok_or(ContentError::Key(KeyError::Wrong));
    }
    let (nonce, sealed) = seal(cipher, b"", &key_check(key_ref))?;
    sqlx::query("INSERT INTO content_keys (key_ref, nonce, sealed) VALUES (?1, ?2, ?3)")
        .bind(key_ref)
        .bind(nonce.as_slice())
        .bind(sealed)
        .execute(connection)
        .await
        .map_err(database)?;
    Ok(())
}

/// The revocation list: a header naming it, then per line `project run`, or
/// the digest of one source handle.
pub(crate) struct RevocationList {
    file: File,
    /// Where the last complete entry ends.
    end: u64,
    pub(crate) revoked: HashSet<(ProjectId, RunId)>,
    /// Digests of single source handles.
    pub(crate) revoked_sources: HashSet<String>,
}

impl RevocationList {
    /// Opens the list this database belongs to. `expected` is its ID, or
    /// `None` for a database that never had one, which may create it.
    fn open(directory: &Path, expected: Option<&str>) -> Result<(Self, String), ContentError> {
        let refused = ContentError::Revocations;
        let path = directory.join(REVOCATION_FILE);
        let mut file = private_file(&path, expected.is_none())
            .map_err(|_| refused)?
            .ok_or(refused)?;
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(|_| refused)?;
        // A line cut short by a crash was never acted on.
        let complete = text.rfind('\n').map_or(0, |end| end + 1);
        text.truncate(complete);
        file.set_len(complete as u64).map_err(|_| refused)?;
        file.seek(SeekFrom::End(0)).map_err(|_| refused)?;
        if text.is_empty() {
            if expected.is_some() {
                return Err(refused);
            }
            let mut id = [0u8; 16];
            getrandom::fill(&mut id).map_err(|_| refused)?;
            text = format!("{LIST_HEADER}{:032x}\n", u128::from_be_bytes(id));
            file.write_all(text.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|_| refused)?;
            sync_directory(directory).map_err(|_| refused)?;
        }
        let mut lines = text.lines();
        let id = lines.next().and_then(|l| l.strip_prefix(LIST_HEADER));
        let id = id.ok_or(refused)?.to_owned();
        if expected.is_some_and(|expected| expected != id) {
            return Err(refused);
        }
        let mut revoked = HashSet::new();
        let mut revoked_sources = HashSet::new();
        for line in lines {
            match line.split_once(' ') {
                Some((project, run)) => {
                    let project = ProjectId::new(project).map_err(|_| refused)?;
                    revoked.insert((project, RunId::new(run).map_err(|_| refused)?));
                }
                None if line.len() == 64 && line.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    revoked_sources.insert(line.to_owned());
                }
                None => return Err(refused),
            }
        }
        let end = text.len() as u64;
        let list = Self {
            file,
            end,
            revoked,
            revoked_sources,
        };
        Ok((list, id))
    }

    /// Returns once the entry is on disk and reads are denied.
    fn add(&mut self, project: &ProjectId, run: &RunId) -> Result<(), ContentError> {
        let key = (project.clone(), run.clone());
        if self.revoked.contains(&key) {
            return Ok(());
        }
        self.append(&format!("{project} {run}\n"))?;
        self.revoked.insert(key);
        Ok(())
    }

    /// As [`Self::add`], for one source handle's digest.
    pub(crate) fn add_source(&mut self, digest: &str) -> Result<(), ContentError> {
        if !self.revoked_sources.contains(digest) {
            self.append(&format!("{digest}\n"))?;
            self.revoked_sources.insert(digest.to_owned());
        }
        Ok(())
    }

    fn append(&mut self, line: &str) -> Result<(), ContentError> {
        // Drops what an earlier failed write, on a full disk, left behind.
        self.file
            .set_len(self.end)
            .and_then(|()| self.file.seek(SeekFrom::Start(self.end)))
            .and_then(|_| self.file.write_all(line.as_bytes()))
            .and_then(|()| self.file.sync_data())
            .map_err(|_| ContentError::Unavailable)?;
        self.end += line.len() as u64;
        Ok(())
    }
}

/// Marks a run's content unreadable and queues every object for removal.
async fn revoke(
    connection: &mut SqliteConnection,
    project: &str,
    run: &str,
    at: i64,
) -> Result<(), ContentError> {
    for sql in [
        "INSERT OR IGNORE INTO content_revocations (project_id, run_id, revoked_at) \
         VALUES (?1, ?2, ?3)",
        "INSERT OR IGNORE INTO content_purges (project_id, run_id, kind, ref, version) \
         SELECT project_id, run_id, 'ciphertext', stage, revision FROM content \
         WHERE project_id = ?1 AND run_id = ?2",
        "INSERT OR IGNORE INTO content_purges (project_id, run_id, kind, ref, version) \
         SELECT project_id, run_id, kind, ref, version FROM content_derived \
         WHERE project_id = ?1 AND run_id = ?2",
        // At once: `secure_delete` overwrites the bytes.
        "DELETE FROM retained_sources WHERE project_id = ?1 AND run_id = ?2",
    ] {
        sqlx::query(sql)
            .bind(project)
            .bind(run)
            .bind(at)
            .execute(&mut *connection)
            .await
            .map_err(database)?;
    }
    Ok(())
}

/// One stage of a trace, read for its caller.
pub struct TraceContent {
    pub run: RunId,
    pub revision: i64,
    /// When this caller loses the read.
    pub expires_unix_ms: u64,
    /// The captured, redacted body. Never log it.
    pub text: Zeroizing<Vec<u8>>,
    pub changes: Option<ChangeRecord>,
}

/// Captured content beside a [`SqliteStore`].
pub struct ContentStore {
    pub(crate) store: Arc<SqliteStore>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) list: Arc<Mutex<RevocationList>>,
    capture: Option<CaptureSettings>,
    purgers: RwLock<Vec<Arc<dyn DerivedPurger>>>,
}

pub(crate) fn lock(list: &Mutex<RevocationList>) -> MutexGuard<'_, RevocationList> {
    // A set and an append-only file stay usable after a panic.
    list.lock().unwrap_or_else(|e| e.into_inner())
}

impl ContentStore {
    /// Opens without a key: deletion and expiry work, capture and reads do not.
    /// Every entry of the revocation list is applied to the database first,
    /// which covers a restored older copy.
    pub async fn open(
        store: Arc<SqliteStore>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ContentError> {
        let expected: Option<String> = sqlx::query_scalar("SELECT list_id FROM content_list")
            .fetch_optional(store.reader())
            .await
            .map_err(database)?;
        let (list, id) = RevocationList::open(store.directory(), expected.as_deref())?;
        let revoked: Vec<_> = list.revoked.iter().cloned().collect();
        let sources: Vec<_> = list.revoked_sources.iter().cloned().collect();
        let at = now(&*clock)?;
        store
            .write(move |c| {
                Box::pin(async move {
                    sqlx::query("INSERT OR IGNORE INTO content_list (one, list_id) VALUES (1, ?1)")
                        .bind(id)
                        .execute(&mut *c)
                        .await
                        .map_err(database)?;
                    for (project, run) in revoked {
                        revoke(c, project.as_str(), run.as_str(), at).await?;
                    }
                    for digest in sources {
                        sqlx::query("DELETE FROM retained_sources WHERE handle_digest = ?1")
                            .bind(digest)
                            .execute(&mut *c)
                            .await
                            .map_err(database)?;
                    }
                    Ok::<_, ContentError>(())
                })
            })
            .await?;
        Ok(Self {
            store,
            clock,
            list: Arc::new(Mutex::new(list)),
            capture: None,
            purgers: RwLock::default(),
        })
    }

    /// Turns capture on, if the key is usable and is the one used before.
    pub async fn with_capture(mut self, settings: CaptureSettings) -> Result<Self, ContentError> {
        let cipher = cipher(&settings.keys, &settings.key_ref)?;
        let key_ref = settings.key_ref.clone();
        self.store
            .write(move |c| Box::pin(async move { check_key(c, &cipher, &key_ref).await }))
            .await?;
        self.capture = Some(settings);
        Ok(self)
    }

    /// Lets cleanup remove objects of the purger's kind.
    pub fn add_purger(&self, purger: Arc<dyn DerivedPurger>) {
        self.purgers().push(purger);
    }

    fn purgers(&self) -> std::sync::RwLockWriteGuard<'_, Vec<Arc<dyn DerivedPurger>>> {
        // A list of pointers stays usable after a panic.
        self.purgers.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Redacts and seals one body for the run's owner, and grants that owner
    /// reads until it expires. Only the body is taken: headers never are.
    /// Returns the expiry in UTC milliseconds.
    pub async fn put(
        &self,
        scope: &Scope,
        policy: &PolicyV1,
        run: &RunId,
        stage: ContentStage,
        revision: u32,
        body: &NativeEnvelope,
    ) -> Result<u64, ContentError> {
        let allowed = policy.capture_content && policy.storage != Storage::None;
        let Some(settings) = self.capture.as_ref().filter(|_| allowed) else {
            return Err(ContentError::NotPermitted);
        };
        // Looked up each time, so that a withdrawn key stops capture at once.
        let cipher = cipher(&settings.keys, &settings.key_ref)?;
        if body.bytes().len() > MAX_ITEM_BYTES {
            return Err(ContentError::TooLarge);
        }
        let text = redact(body.bytes(), &settings.secrets).ok_or(ContentError::NotRedactable)?;
        let text = Zeroizing::new(text);
        let at = now(&*self.clock)?;
        let ttl = settings.ttl.min(CaptureSettings::MAX_TTL);
        let expires = at.saturating_add(millis(ttl.as_millis() as u64)?);
        let key_ref = settings.key_ref.clone();
        let (project, owner) = (scope.project.clone(), scope.principal.clone());
        let run = run.clone();
        self.store
            .write(move |c| {
                Box::pin(async move {
                    let (project, run, owner) = (project.as_str(), run.as_str(), owner.as_str());
                    let live = sqlx::query(
                        "SELECT 1 FROM runs WHERE project_id = ?1 AND id = ?2 \
                         AND principal_id = ?3 AND NOT EXISTS (SELECT 1 FROM content_revocations \
                         WHERE project_id = ?1 AND run_id = ?2)",
                    )
                    .bind(project)
                    .bind(run)
                    .bind(owner)
                    .fetch_optional(&mut *c)
                    .await
                    .map_err(database)?;
                    live.ok_or(ContentError::NotFound)?;
                    check_key(c, &cipher, &key_ref).await?;
                    let binding = Binding {
                        project,
                        run,
                        stage: stage.as_str(),
                        revision: revision.into(),
                        owner,
                        rule: RULE,
                        key_ref: &key_ref,
                        expires,
                    };
                    let (nonce, sealed) = seal(&cipher, &text, &binding.bytes())?;
                    sqlx::query(
                        "INSERT INTO content (project_id, run_id, stage, revision, \
                         owner_principal_id, redaction_rule, key_ref, created_at, expires_at, \
                         nonce, sealed) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    )
                    .bind(project)
                    .bind(run)
                    .bind(stage.as_str())
                    .bind(i64::from(revision))
                    .bind(owner)
                    .bind(RULE)
                    .bind(key_ref.as_str())
                    .bind(at)
                    .bind(expires)
                    .bind(nonce.as_slice())
                    .bind(sealed)
                    .execute(&mut *c)
                    .await
                    .map_err(database)?;
                    sqlx::query(
                        "INSERT INTO content_grants (project_id, run_id, stage, revision, \
                         principal_id, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    )
                    .bind(project)
                    .bind(run)
                    .bind(stage.as_str())
                    .bind(i64::from(revision))
                    .bind(owner)
                    .bind(expires)
                    .execute(c)
                    .await
                    .map_err(database)?;
                    Ok::<_, ContentError>(expires as u64)
                })
            })
            .await
    }

    /// Lets another principal of the project read one existing revision, never
    /// past its expiry. The caller decides who may; this checks no rights.
    pub async fn grant(
        &self,
        project: &ProjectId,
        run: &RunId,
        stage: ContentStage,
        revision: u32,
        principal: &PrincipalId,
        until_unix_ms: u64,
    ) -> Result<(), ContentError> {
        let until = millis(until_unix_ms)?;
        let (project, run, principal) = (project.clone(), run.clone(), principal.clone());
        self.store
            .write(move |c| {
                Box::pin(async move {
                    let done = sqlx::query(
                        "INSERT OR REPLACE INTO content_grants (project_id, run_id, stage, \
                         revision, principal_id, expires_at) \
                         SELECT project_id, run_id, stage, revision, ?5, MIN(expires_at, ?6) \
                         FROM content WHERE project_id = ?1 AND run_id = ?2 AND stage = ?3 \
                         AND revision = ?4",
                    )
                    .bind(project.as_str())
                    .bind(run.as_str())
                    .bind(stage.as_str())
                    .bind(i64::from(revision))
                    .bind(principal.as_str())
                    .bind(until)
                    .execute(c)
                    .await
                    .map_err(database)?;
                    match done.rows_affected() {
                        0 => Err(ContentError::NotFound),
                        _ => Ok(()),
                    }
                })
            })
            .await
    }

    /// The newest revision of a stage, if the scope holds a live grant for it.
    /// Revocation and the clock are checked on every call.
    pub async fn read_content(
        &self,
        scope: &Scope,
        run: &RunId,
        stage: ContentStage,
    ) -> ContentRead {
        match self.read(scope, run, stage).await {
            Some((text, ..)) => ContentRead::Allowed(text),
            None => ContentRead::Unavailable,
        }
    }

    /// As [`Self::read_content`], by trace. A context sent as it came is the
    /// request. `None` for every reason to refuse.
    pub async fn read_trace(
        &self,
        scope: &Scope,
        trace: &TraceId,
        stage: ContentStage,
    ) -> Option<TraceContent> {
        let (run, record): (String, Option<String>) = sqlx::query_as(
            "SELECT r.id, c.record FROM runs r LEFT JOIN run_changes c \
             ON c.project_id = r.project_id AND c.run_id = r.id \
             WHERE r.project_id = ?1 AND r.trace_id = ?2 ORDER BY r.created_at, r.id LIMIT 1",
        )
        .bind(scope.project.as_str())
        .bind(trace.as_str())
        .fetch_optional(self.store.reader())
        .await
        .ok()??;
        let run = RunId::new(run).ok()?;
        let changes: Option<ChangeRecord> = match record {
            Some(record) => Some(serde_json::from_str(&record).ok()?),
            None => None,
        };
        // What was sent is known only from the record: never guessed.
        let held = match (stage, changes.as_ref().map(|c| c.sent)) {
            (ContentStage::Sent, None) => return None,
            (ContentStage::Sent, Some(SentContext::Original)) => ContentStage::Request,
            (stage, _) => stage,
        };
        let (text, revision, expires_unix_ms) = self.read(scope, &run, held).await?;
        Some(TraceContent {
            run,
            revision,
            expires_unix_ms,
            text: Zeroizing::new(text),
            changes,
        })
    }

    /// The body, its revision and when the read ends.
    async fn read(
        &self,
        scope: &Scope,
        run: &RunId,
        stage: ContentStage,
    ) -> Option<(Vec<u8>, i64, u64)> {
        let capture = self.capture.as_ref()?;
        if !scope.allows(Operation::ReadContent) {
            return None;
        }
        let row: SqliteRow = sqlx::query(
            "SELECT c.revision, c.owner_principal_id, c.redaction_rule, c.key_ref, \
             c.expires_at, c.nonce, c.sealed, CASE WHEN ?4 GLOB 'remote_*' THEN \
             (SELECT a.expires * 1000 FROM workspace_access a WHERE a.project=c.project_id \
             AND a.principal=?4 AND a.content=1 AND a.service=0) ELSE g.expires_at END AS granted_until \
             FROM content c LEFT JOIN content_grants g ON g.project_id = c.project_id \
             AND g.run_id = c.run_id AND g.stage = c.stage AND g.revision = c.revision \
             AND g.principal_id = ?4 \
             WHERE c.project_id = ?1 AND c.run_id = ?2 AND c.stage = ?3 \
             AND NOT EXISTS (SELECT 1 FROM content_revocations r \
             WHERE r.project_id = ?1 AND r.run_id = ?2) \
             ORDER BY c.revision DESC LIMIT 1",
        )
        .bind(scope.project.as_str())
        .bind(run.as_str())
        .bind(stage.as_str())
        .bind(scope.principal.as_str())
        .fetch_optional(self.store.reader())
        .await
        .ok()??;
        let expires: i64 = row.try_get("expires_at").ok()?;
        let granted: i64 = row.try_get::<Option<i64>, _>("granted_until").ok()??;
        let until = expires.min(granted);
        if now(&*self.clock).ok()? >= until {
            return None;
        }
        let owner: String = row.try_get("owner_principal_id").ok()?;
        let rule: String = row.try_get("redaction_rule").ok()?;
        let key_ref: String = row.try_get("key_ref").ok()?;
        let revision = row.try_get("revision").ok()?;
        let binding = Binding {
            project: scope.project.as_str(),
            run: run.as_str(),
            stage: stage.as_str(),
            revision,
            owner: &owner,
            rule: &rule,
            key_ref: &key_ref,
            expires,
        };
        let cipher = cipher(&capture.keys, &key_ref).ok()?;
        let sealed: Vec<u8> = row.try_get("sealed").ok()?;
        let text = unseal(
            &cipher,
            row.try_get("nonce").ok()?,
            &sealed,
            &binding.bytes(),
        )?;
        // It may have expired or been deleted while being read.
        let revoked = lock(&self.list)
            .revoked
            .contains(&(scope.project.clone(), run.clone()));
        (!revoked && now(&*self.clock).ok()? < until).then_some((text, revision, until as u64))
    }

    async fn drop_retained(&self) -> Result<(), ContentError> {
        self.store
            .write(|c| {
                Box::pin(async move {
                    sqlx::query("DELETE FROM retained_sources")
                        .execute(c)
                        .await
                        .map_err(database)?;
                    Ok::<_, ContentError>(())
                })
            })
            .await
    }

    /// Makes all content of a trace's runs unreadable, in one transaction, and
    /// queues it for removal. Repeating it is safe. Returns the items the trace
    /// still has to remove.
    pub async fn delete_trace(&self, scope: &Scope, trace: &TraceId) -> Result<u64, ContentError> {
        if !scope.allows(Operation::DeleteContent) {
            return Err(ContentError::NotFound);
        }
        let at = now(&*self.clock)?;
        let (project, trace) = (scope.project.clone(), trace.clone());
        let list = self.list.clone();
        let pending = self
            .store
            .write(move |c| {
                Box::pin(async move {
                    let runs: Vec<String> = sqlx::query_scalar(
                        "SELECT id FROM runs WHERE project_id = ?1 AND trace_id = ?2",
                    )
                    .bind(project.as_str())
                    .bind(trace.as_str())
                    .fetch_all(&mut *c)
                    .await
                    .map_err(database)?;
                    if runs.is_empty() {
                        return Err(ContentError::NotFound);
                    }
                    let mut pending = 0;
                    for run in runs {
                        let run = RunId::new(run).map_err(|_| ContentError::Unavailable)?;
                        // The list first: if the commit fails, reads stay denied.
                        lock(&list).add(&project, &run)?;
                        revoke(c, project.as_str(), run.as_str(), at).await?;
                        let count: i64 = sqlx::query_scalar(
                            "SELECT COUNT(*) FROM content_purges \
                             WHERE project_id = ?1 AND run_id = ?2",
                        )
                        .bind(project.as_str())
                        .bind(run.as_str())
                        .fetch_one(&mut *c)
                        .await
                        .map_err(database)?;
                        pending += count as u64;
                    }
                    Ok::<_, ContentError>(pending)
                })
            })
            .await?;
        // Best effort, for retained sources the transaction removed.
        let _ = self.store.truncate_wal().await;
        Ok(pending)
    }

    /// Records an object derived from a run's live content, so that deletion
    /// and expiry remove it, and returns its new version. Call it before
    /// writing the object; if a second call after writing is refused, remove
    /// the object. An object in this database should instead be written in the
    /// same transaction, with [`Self::register_derived_in`].
    pub async fn register_derived(
        &self,
        project: &ProjectId,
        run: &RunId,
        kind: PurgeKind,
        reference: &str,
    ) -> Result<u64, ContentError> {
        let at = now(&*self.clock)? as u64;
        let (project, run, reference) = (project.clone(), run.clone(), reference.to_owned());
        self.store
            .write(move |c| {
                Box::pin(async move {
                    Self::register_derived_in(c, &project, &run, kind, &reference, at).await
                })
            })
            .await
    }

    /// [`Self::register_derived`] inside a [`SqliteStore::write`].
    pub async fn register_derived_in(
        connection: &mut SqliteConnection,
        project: &ProjectId,
        run: &RunId,
        kind: PurgeKind,
        reference: &str,
        at: u64,
    ) -> Result<u64, ContentError> {
        if kind == PurgeKind::Ciphertext {
            return Err(ContentError::NotPermitted);
        }
        // It expires with the first of the content it may have been built from.
        let version: Option<i64> = sqlx::query_scalar(
            "INSERT INTO content_derived (project_id, run_id, kind, ref, version, expires_at) \
             SELECT ?1, ?2, ?3, ?4, 1, MIN(expires_at) FROM content \
             WHERE project_id = ?1 AND run_id = ?2 AND expires_at > ?5 \
             AND NOT EXISTS (SELECT 1 FROM content_revocations \
             WHERE project_id = ?1 AND run_id = ?2) HAVING COUNT(*) > 0 \
             ON CONFLICT (project_id, run_id, kind, ref) \
             DO UPDATE SET version = version + 1, expires_at = excluded.expires_at \
             RETURNING version",
        )
        .bind(project.as_str())
        .bind(run.as_str())
        .bind(kind.as_str())
        .bind(reference)
        .bind(millis(at)?)
        .fetch_optional(connection)
        .await
        .map_err(database)?;
        version.map(|v| v as u64).ok_or(ContentError::NotFound)
    }

    /// How long newly captured content is kept. `None` if nothing is captured.
    pub fn content_ttl(&self) -> Option<Duration> {
        let settings = self.capture.as_ref()?;
        Some(settings.ttl.min(CaptureSettings::MAX_TTL))
    }

    /// Items of the project still to remove. Reads of them are already denied.
    pub async fn cleanup_pending(&self, project: &ProjectId) -> Result<u64, ContentError> {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM content_purges WHERE project_id = ?1")
                .bind(project.as_str())
                .fetch_one(self.store.reader())
                .await
                .map_err(database)?;
        Ok(count as u64)
    }

    /// Queues up to `limit` expired objects, then removes up to `limit` queued
    /// ones, at most 100 of each. Each removal is committed on its own. A
    /// failed one, or a kind with no purger, stays queued behind the others.
    /// Also removes up to `limit` expired retained sources. Returns how many
    /// objects were removed.
    pub async fn cleanup(&self, limit: u32) -> Result<u32, ContentError> {
        let limit = limit.min(MAX_BATCH);
        let at = now(&*self.clock)?;
        let expired = self
            .store
            .write(move |c| {
                Box::pin(async move {
                    for sql in [
                        "INSERT OR IGNORE INTO content_purges \
                         (project_id, run_id, kind, ref, version) \
                         SELECT project_id, run_id, 'ciphertext', stage, revision FROM content c \
                         WHERE expires_at <= ?1 AND NOT EXISTS (SELECT 1 FROM content_purges p \
                         WHERE p.project_id = c.project_id AND p.run_id = c.run_id \
                         AND p.kind = 'ciphertext' AND p.ref = c.stage \
                         AND p.version = c.revision) LIMIT ?2",
                        "INSERT OR IGNORE INTO content_purges \
                         (project_id, run_id, kind, ref, version) \
                         SELECT project_id, run_id, kind, ref, version FROM content_derived d \
                         WHERE expires_at <= ?1 AND NOT EXISTS (SELECT 1 FROM content_purges p \
                         WHERE p.project_id = d.project_id AND p.run_id = d.run_id \
                         AND p.kind = d.kind AND p.ref = d.ref AND p.version = d.version) \
                         LIMIT ?2",
                    ] {
                        sqlx::query(sql)
                            .bind(at)
                            .bind(limit)
                            .execute(&mut *c)
                            .await
                            .map_err(database)?;
                    }
                    let expired = sqlx::query(
                        "DELETE FROM retained_sources WHERE handle_digest IN (SELECT \
                         handle_digest FROM retained_sources WHERE expires_at <= ?1 LIMIT ?2)",
                    )
                    .bind(at)
                    .bind(limit)
                    .execute(c)
                    .await
                    .map_err(database)?;
                    Ok::<_, ContentError>(expired.rows_affected() as u32)
                })
            })
            .await?;
        // Kinds that nothing here can remove must not fill the batch.
        let mut kinds = vec![PurgeKind::Ciphertext.as_str()];
        kinds.extend(self.purgers().iter().map(|p| p.kind().as_str()));
        let kinds = serde_json::to_string(&kinds).map_err(|_| ContentError::Unavailable)?;
        let rows = sqlx::query(
            "SELECT id, project_id, run_id, kind, ref, version FROM content_purges \
             WHERE kind IN (SELECT value FROM json_each(?1)) ORDER BY failures, id LIMIT ?2",
        )
        .bind(kinds)
        .bind(limit)
        .fetch_all(self.store.reader())
        .await
        .map_err(database)?;
        let mut removed = 0;
        for row in rows {
            let id: i64 = row.try_get("id").map_err(database)?;
            let item = purge_item(&row).ok_or(ContentError::Unavailable)?;
            if self.purge(id, item).await? {
                removed += 1;
            }
        }
        if removed > 0 || expired > 0 {
            // Best effort: the next cleanup tries again.
            let _ = self.store.truncate_wal().await;
        }
        Ok(removed + expired)
    }

    async fn purge(&self, id: i64, item: PurgeItem) -> Result<bool, ContentError> {
        if item.kind != PurgeKind::Ciphertext {
            // A rebuilt object has a newer version and its own entry.
            let current: Option<i64> = sqlx::query_scalar(
                "SELECT version FROM content_derived \
                 WHERE project_id = ?1 AND run_id = ?2 AND kind = ?3 AND ref = ?4",
            )
            .bind(item.project.as_str())
            .bind(item.run.as_str())
            .bind(item.kind.as_str())
            .bind(item.reference.as_str())
            .fetch_optional(self.store.reader())
            .await
            .map_err(database)?;
            if current == Some(item.version as i64) {
                let purger = self
                    .purgers()
                    .iter()
                    .find(|p| p.kind() == item.kind)
                    .cloned();
                let Some(purger) = purger else {
                    return Ok(false);
                };
                if purger.purge(&item).await.is_err() {
                    self.store
                        .write(move |c| {
                            Box::pin(async move {
                                sqlx::query(
                                    "UPDATE content_purges SET failures = failures + 1 \
                                     WHERE id = ?1",
                                )
                                .bind(id)
                                .execute(c)
                                .await
                                .map_err(database)?;
                                Ok::<_, ContentError>(())
                            })
                        })
                        .await?;
                    return Ok(false);
                }
            }
        }
        self.store
            .write(move |c| {
                Box::pin(async move {
                    let statements: &[&'static str] = match item.kind {
                        PurgeKind::Ciphertext => &[
                            "DELETE FROM content WHERE project_id = ?1 AND run_id = ?2 \
                             AND stage = ?3 AND revision = ?4",
                            "DELETE FROM content_grants WHERE project_id = ?1 AND run_id = ?2 \
                             AND stage = ?3 AND revision = ?4",
                        ],
                        _ => &["DELETE FROM content_derived WHERE project_id = ?1 \
                                AND run_id = ?2 AND ref = ?3 AND version = ?4 AND kind = ?5"],
                    };
                    for &sql in statements {
                        let mut query = sqlx::query(sql)
                            .bind(item.project.as_str())
                            .bind(item.run.as_str())
                            .bind(item.reference.as_str())
                            .bind(item.version as i64);
                        if item.kind != PurgeKind::Ciphertext {
                            query = query.bind(item.kind.as_str());
                        }
                        query.execute(&mut *c).await.map_err(database)?;
                    }
                    sqlx::query("DELETE FROM content_purges WHERE id = ?1")
                        .bind(id)
                        .execute(c)
                        .await
                        .map_err(database)?;
                    Ok::<_, ContentError>(true)
                })
            })
            .await
    }

    /// The expiry worker: one bounded [`Self::cleanup`] per interval. Spawn it
    /// and abort it to stop. Reads are denied at expiry whether it runs or not.
    pub async fn run_cleanup(&self, every: Duration) {
        loop {
            // A failure leaves the work queued for the next round.
            let _ = self.cleanup(MAX_BATCH).await;
            let Ok(at) = self.clock.now() else { return };
            if self.clock.sleep_until(at.monotonic + every).await.is_err() {
                return;
            }
        }
    }
}

fn purge_item(row: &SqliteRow) -> Option<PurgeItem> {
    let text = |column| row.try_get::<String, _>(column).ok();
    let kind = text("kind")?;
    Some(PurgeItem {
        project: ProjectId::new(text("project_id")?).ok()?,
        run: RunId::new(text("run_id")?).ok()?,
        kind: PurgeKind::ALL.into_iter().find(|k| k.as_str() == kind)?,
        reference: text("ref")?,
        version: row.try_get::<i64, _>("version").ok()? as u64,
    })
}
