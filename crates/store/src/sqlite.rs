//! The SQLite backend: one process, one writer connection behind a bounded
//! queue, and a few query-only connections for reads.
//!
//! The database runs in WAL mode with `synchronous=FULL`, so every commit is
//! synced: a recorded dispatch intent survives a power loss. `NORMAL` would be
//! faster and could lose it, and recovery would then treat a sent request as
//! unsent. Keep the directory on a local disk.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde::{Serialize, de::DeserializeOwned};
use sqlx::{
    ConnectOptions, Connection, Row, SqliteConnection, SqlitePool,
    migrate::Migrator,
    sqlite::{
        SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow, SqliteSynchronous,
    },
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use zipthink_core::{
    Admission, Admitted, AttemptId, AttemptRecord, AttemptState, BoxFuture, ChangeRecord, Clock,
    Cursor, EndpointId, Event, IdError, PageRequest, PrincipalId, ProjectId, ReasonCode, RunId,
    RunRecord, RunStore, SessionId, SessionRecord, Store, StoreError, TaskId, TaskRecord, TraceId,
    config::owned_by_current_user, events::Route,
};

use crate::{check_event, millis, now, page_limit};

/// The database file inside the data directory.
pub const DATABASE_FILE: &str = "zipthink.db";
const LOCK_FILE: &str = "zipthink.lock";

/// The embedded files of `migrations/`.
pub static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

/// The first SQLite release with the WAL reset fix (sqlite.org/wal.html).
const MIN_SQLITE: (u32, u32, u32) = (3, 51, 3);

/// Writes waiting behind the current one. One more is refused.
const QUEUE: usize = 64;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a caller waits for its write before reporting `Unavailable`.
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
/// Writes between two checks of how far the checkpoint is behind.
const CHECKPOINT_EVERY: u64 = 64;
/// WAL not yet moved into the database, above which no new cost is held. It is
/// also what the WAL file is truncated to once it restarts.
const WAL_LIMIT: u64 = 64 * 1024 * 1024;

/// How the writer and its write-ahead log are doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriterStats {
    /// Writes waiting behind the current one, and how many may.
    pub queued: usize,
    pub queue_limit: usize,
    pub peak_queued: usize,
    /// WAL not in the database yet, as of the last check.
    pub wal_pending_bytes: u64,
    /// Since a check last found the checkpoint complete.
    pub checkpoint_age: Duration,
}

/// What the writer's checks of the WAL found.
#[derive(Default)]
struct Wal {
    pending: AtomicU64,
    /// Monotonic milliseconds.
    complete_at: AtomicU64,
}

/// Why the database could not be opened. Carries no driver message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpenError {
    /// Another process, or another handle in this one, has the database open.
    Locked,
    /// A symlink, another user's file, or a directory others can read.
    Insecure,
    /// The linked SQLite lacks the WAL reset fix.
    UnsupportedSqlite,
    /// A migration failed, was changed, or is newer than this build.
    Migration,
    Unavailable,
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Locked => "the database is in use by another process",
            Self::Insecure => "the database path is not private to this user",
            Self::UnsupportedSqlite => "the linked SQLite is older than 3.51.3",
            Self::Migration => "the database schema could not be upgraded",
            Self::Unavailable => "the database could not be opened",
        })
    }
}

impl std::error::Error for OpenError {}

/// The store error for a driver error, for code that runs its own queries.
pub fn store_error(error: sqlx::Error) -> StoreError {
    match error {
        sqlx::Error::Database(e) if e.is_unique_violation() => StoreError::Conflict,
        _ => StoreError::Unavailable,
    }
}

/// Runs on the writer connection and returns whether it is still usable.
type Job = Box<dyn for<'c> FnOnce(&'c mut SqliteConnection) -> BoxFuture<'c, bool> + Send>;

/// [`RunStore`] in a private SQLite database.
pub struct SqliteStore {
    pub(crate) clock: Arc<dyn Clock>,
    queue: mpsc::Sender<Job>,
    writer: JoinHandle<()>,
    readers: SqlitePool,
    options: SqliteConnectOptions,
    directory: PathBuf,
    recovered: u64,
    peak_queued: AtomicUsize,
    wal: Arc<Wal>,
    /// Shared with the writer, so it is held until the last write is done.
    _lock: Arc<File>,
}

impl SqliteStore {
    /// Opens the database in `directory`, creating both as needed, upgrades the
    /// schema and marks every attempt left in `dispatch_intent` unresolved.
    /// Call it inside a Tokio runtime.
    pub async fn open(directory: &Path, clock: Arc<dyn Clock>) -> Result<Self, OpenError> {
        // Drops a trailing slash, which would follow a symlink.
        let directory: PathBuf = directory.components().collect();
        private_directory(&directory)?;
        // The lock comes first: nothing else is touched without it.
        let lock = private_file(&directory.join(LOCK_FILE), true)?.ok_or(OpenError::Unavailable)?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => OpenError::Locked,
            fs::TryLockError::Error(_) => OpenError::Unavailable,
        })?;
        let lock = Arc::new(lock);
        let database = directory.join(DATABASE_FILE);
        // SQLite gives the WAL and SHM files the mode of the database file.
        private_file(&database, true)?;
        for suffix in ["-wal", "-shm", "-journal"] {
            private_file(&directory.join(format!("{DATABASE_FILE}{suffix}")), false)?;
        }
        sync_directory(&directory)?;

        let options = SqliteConnectOptions::new()
            .filename(&database)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            // Makes FULL reach the disk on macOS; no effect elsewhere.
            .pragma("fullfsync", "ON")
            .pragma("checkpoint_fullfsync", "ON")
            .busy_timeout(BUSY_TIMEOUT)
            .pragma("journal_size_limit", WAL_LIMIT.to_string())
            // Deleted rows are overwritten with zeros, not only unlinked.
            .pragma("secure_delete", "ON")
            .disable_statement_logging();
        let unavailable = |_: sqlx::Error| OpenError::Unavailable;
        let mut connection = options.connect().await.map_err(unavailable)?;
        check_sqlite(&mut connection).await?;
        MIGRATOR
            .run_direct(None, &mut connection, false)
            .await
            .map_err(|_| OpenError::Migration)?;

        let at = now(&*clock).map_err(|_| OpenError::Unavailable)?;
        let recovered = sqlx::query(
            "UPDATE attempts SET state = 'unresolved', updated_at = ?1 \
             WHERE state = 'dispatch_intent'",
        )
        .bind(at)
        .execute(&mut connection)
        .await
        .map_err(unavailable)?
        .rows_affected();

        let readers = SqlitePoolOptions::new()
            .max_connections(4)
            .acquire_timeout(BUSY_TIMEOUT)
            .connect_lazy_with(options.clone().pragma("query_only", "ON"));
        let (queue, jobs) = mpsc::channel(QUEUE);
        let wal = Arc::new(Wal::default());
        wal.complete_at
            .store(monotonic_ms(&*clock), Ordering::Relaxed);
        let writer = tokio::spawn(write_jobs(
            jobs,
            connection,
            options.clone(),
            (wal.clone(), clock.clone()),
            lock.clone(),
        ));
        Ok(Self {
            clock,
            queue,
            writer,
            readers,
            options,
            directory,
            recovered,
            peak_queued: AtomicUsize::new(0),
            wal,
            _lock: lock,
        })
    }

    /// Attempts that this opening marked unresolved.
    pub fn recovered(&self) -> u64 {
        self.recovered
    }

    pub fn stats(&self) -> WriterStats {
        let age =
            monotonic_ms(&*self.clock).saturating_sub(self.wal.complete_at.load(Ordering::Relaxed));
        WriterStats {
            queued: QUEUE - self.queue.capacity(),
            queue_limit: QUEUE,
            peak_queued: self.peak_queued.load(Ordering::Relaxed),
            wal_pending_bytes: self.wal.pending.load(Ordering::Relaxed),
            checkpoint_age: Duration::from_millis(age),
        }
    }

    /// Whether new paid work can still be recorded to its end: half of the
    /// queue is kept for the writes of calls already made, and the WAL is
    /// within its bound.
    pub fn can_record(&self) -> bool {
        let stats = self.stats();
        stats.queued < stats.queue_limit / 2 && stats.wal_pending_bytes <= WAL_LIMIT
    }

    /// Query-only connections, for another crate's reads. Keep them short.
    pub fn reader(&self) -> &SqlitePool {
        &self.readers
    }

    /// Runs `work` in one `BEGIN IMMEDIATE` transaction on the only writer,
    /// after the writes queued before it. `Ok` commits and `Err` rolls back.
    /// Keep it short and never call a provider inside it.
    ///
    /// A full queue or a stopped writer is `Unavailable` at once. An accepted
    /// job runs even if this future is dropped, and `Unavailable` after a long
    /// wait does not say whether it committed. A panic in `work` stops the
    /// writer for good.
    pub async fn write<T, E, F>(&self, work: F) -> Result<T, E>
    where
        F: for<'c> FnOnce(&'c mut SqliteConnection) -> BoxFuture<'c, Result<T, E>> + Send + 'static,
        T: Send + 'static,
        E: From<StoreError> + Send + 'static,
    {
        let (reply, result) = oneshot::channel();
        let job: Job = Box::new(move |connection| {
            Box::pin(async move {
                let (outcome, usable) = transaction(connection, work).await;
                // The caller may have gone; the write stands either way.
                let _ = reply.send(outcome);
                usable
            })
        });
        let unavailable = || E::from(StoreError::Unavailable);
        self.queue.try_send(job).map_err(|_| unavailable())?;
        let queued = QUEUE - self.queue.capacity();
        self.peak_queued.fetch_max(queued, Ordering::Relaxed);
        let started = self.clock.now().map_err(|_| unavailable())?;
        let timeout = self.clock.sleep_until(started.monotonic + WRITE_TIMEOUT);
        tokio::select! {
            biased;
            outcome = result => outcome.unwrap_or_else(|_| Err(unavailable())),
            _ = timeout => Err(unavailable()),
        }
    }

    /// Writes a consistent copy of the database to a new private file. To
    /// restore it, stop the store and copy it as [`DATABASE_FILE`] into an
    /// empty private directory.
    pub async fn backup(&self, to: &Path) -> Result<(), StoreError> {
        let unavailable = |_| StoreError::Unavailable;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(to)
            .map_err(|e| match e.kind() {
                ErrorKind::AlreadyExists => StoreError::Conflict,
                _ => StoreError::Unavailable,
            })?;
        let to = to.to_str().ok_or(StoreError::Unavailable)?;
        let mut connection = self.options.connect().await.map_err(store_error)?;
        // It accepts an existing empty file, which keeps the mode set above.
        sqlx::query("VACUUM INTO ?1")
            .bind(to)
            .execute(&mut connection)
            .await
            .map_err(store_error)?;
        connection.close().await.map_err(store_error)?;
        file.sync_all().map_err(unavailable)
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    /// Moves the WAL into the database and empties it, so that it keeps no
    /// old page images. A running reader can prevent this.
    pub(crate) async fn truncate_wal(&self) -> Result<(), StoreError> {
        let mut connection = self.options.connect().await.map_err(store_error)?;
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&mut connection)
            .await
            .map_err(store_error)?;
        connection.close().await.map_err(store_error)
    }

    /// Finishes the queued writes and releases the database.
    pub async fn close(self) {
        let Self {
            queue,
            writer,
            readers,
            ..
        } = self;
        drop(queue);
        let _ = writer.await;
        readers.close().await;
    }
}

async fn transaction<T, E, F>(connection: &mut SqliteConnection, work: F) -> (Result<T, E>, bool)
where
    F: for<'c> FnOnce(&'c mut SqliteConnection) -> BoxFuture<'c, Result<T, E>>,
    E: From<StoreError>,
{
    let failed = |e| E::from(store_error(e));
    let mut transaction = match connection.begin_with("BEGIN IMMEDIATE").await {
        Ok(transaction) => transaction,
        Err(e) => return (Err(failed(e)), false),
    };
    match work(&mut transaction).await {
        Ok(value) => match transaction.commit().await {
            Ok(()) => (Ok(value), true),
            Err(e) => (Err(failed(e)), false),
        },
        Err(error) => {
            let usable = transaction.rollback().await.is_ok();
            (Err(error), usable)
        }
    }
}

async fn write_jobs(
    mut jobs: mpsc::Receiver<Job>,
    mut connection: SqliteConnection,
    options: SqliteConnectOptions,
    (wal, clock): (Arc<Wal>, Arc<dyn Clock>),
    _lock: Arc<File>,
) {
    let mut writes = 0u64;
    while let Some(job) = jobs.recv().await {
        if !job(&mut connection).await {
            // A failed commit can leave the connection mid-transaction.
            let _ = connection.close_hard().await;
            match options.connect().await {
                Ok(fresh) => connection = fresh,
                // Every later write then reports `Unavailable`.
                Err(_) => return,
            }
        }
        writes += 1;
        // While over the bound, look after every write, to see it recover.
        if writes.is_multiple_of(CHECKPOINT_EVERY)
            || wal.pending.load(Ordering::Relaxed) > WAL_LIMIT
        {
            check_wal(&mut connection, &wal, &*clock).await;
        }
    }
    let _ = connection.close().await;
}

fn monotonic_ms(clock: &dyn Clock) -> u64 {
    clock.now().map_or(0, |now| {
        u64::try_from(now.monotonic.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Moves what it can of the WAL into the database, without waiting for readers,
/// and records what is left. A failed check changes nothing.
async fn check_wal(connection: &mut SqliteConnection, wal: &Wal, clock: &dyn Clock) {
    let checked = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
        .fetch_one(&mut *connection)
        .await;
    let size = sqlx::query("PRAGMA page_size")
        .fetch_one(&mut *connection)
        .await;
    let (Ok(checked), Ok(size)) = (checked, size) else {
        return;
    };
    let (Ok(log), Ok(moved), Ok(size)) = (
        checked.try_get::<i64, _>(1),
        checked.try_get::<i64, _>(2),
        size.try_get::<i64, _>(0),
    ) else {
        return;
    };
    let pending = u64::try_from((log - moved).max(0).saturating_mul(size)).unwrap_or(0);
    wal.pending.store(pending, Ordering::Relaxed);
    if pending == 0 {
        wal.complete_at
            .store(monotonic_ms(clock), Ordering::Relaxed);
    }
}

/// Creates a missing directory as 0700; refuses one that is not private.
fn private_directory(path: &Path) -> Result<(), OpenError> {
    let unavailable = |_| OpenError::Unavailable;
    if let Err(e) = fs::symlink_metadata(path) {
        if e.kind() != ErrorKind::NotFound {
            return Err(OpenError::Unavailable);
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(unavailable)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            sync_directory(parent)?;
        }
    }
    let metadata = fs::symlink_metadata(path).map_err(unavailable)?;
    if metadata.is_dir() && owned_by_current_user(&metadata) && metadata.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(OpenError::Insecure)
    }
}

/// Checks a regular file of this user and sets it to 0600. A symlink or a
/// second hard link is refused. `None` if it is absent and not to be created.
pub(crate) fn private_file(path: &Path, create: bool) -> Result<Option<File>, OpenError> {
    use rustix::fs::OFlags;
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .mode(0o600)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if !create && e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) if path.is_symlink() => return Err(OpenError::Insecure),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => return Err(OpenError::Insecure),
        Err(_) => return Err(OpenError::Unavailable),
    };
    let metadata = file.metadata().map_err(|_| OpenError::Unavailable)?;
    if !metadata.is_file() || !owned_by_current_user(&metadata) || metadata.nlink() > 1 {
        return Err(OpenError::Insecure);
    }
    file.set_permissions(Permissions::from_mode(0o600))
        .map_err(|_| OpenError::Unavailable)?;
    Ok(Some(file))
}

pub(crate) fn sync_directory(path: &Path) -> Result<(), OpenError> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| OpenError::Unavailable)
}

pub(crate) async fn check_sqlite(connection: &mut SqliteConnection) -> Result<(), OpenError> {
    let version: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(connection)
        .await
        .map_err(|_| OpenError::Unavailable)?;
    let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
    let mut next = || parts.next().flatten().unwrap_or(0);
    if (next(), next(), next()) >= MIN_SQLITE {
        Ok(())
    } else {
        Err(OpenError::UnsupportedSqlite)
    }
}

async fn admit(
    connection: &mut SqliteConnection,
    a: Admission,
    at: i64,
) -> Result<Admitted, StoreError> {
    let project = a.project_id.as_str();
    let session = a.session_id.as_ref().map(SessionId::as_str);
    let key = a.key.as_ref().map(|key| key.as_bytes().as_slice());
    let fingerprint = a.fingerprint.as_bytes().as_slice();
    if let Some(key) = key {
        let earlier = sqlx::query(
            "SELECT id, fingerprint FROM runs WHERE project_id = ?1 AND principal_id = ?2 \
             AND endpoint = ?3 AND idempotency_key = ?4",
        )
        .bind(project)
        .bind(a.principal_id.as_str())
        .bind(a.endpoint.as_str())
        .bind(key)
        .fetch_optional(&mut *connection)
        .await
        .map_err(store_error)?;
        if let Some(row) = earlier {
            let stored: Vec<u8> = row.try_get("fingerprint").map_err(store_error)?;
            return if stored == fingerprint {
                Ok(Admitted::Existing(id(&row, "id", RunId::new)?))
            } else {
                Err(StoreError::Conflict)
            };
        }
    }
    let exists = |row: Option<SqliteRow>| row.is_some();
    let used = sqlx::query("SELECT 1 FROM runs WHERE project_id = ?1 AND id = ?2")
        .bind(project)
        .bind(a.run_id.as_str())
        .fetch_optional(&mut *connection)
        .await
        .map_err(store_error)?;
    if exists(used) {
        return Err(StoreError::Conflict);
    }
    let task = sqlx::query("SELECT 1 FROM tasks WHERE project_id = ?1 AND id = ?2")
        .bind(project)
        .bind(a.task_id.as_str())
        .fetch_optional(&mut *connection)
        .await
        .map_err(store_error)?;
    match (a.resumes_task, exists(task)) {
        (true, false) => return Err(StoreError::NotFound),
        (false, true) => return Err(StoreError::Conflict),
        _ => {}
    }

    sqlx::query("INSERT OR IGNORE INTO projects (id, created_at) VALUES (?1, ?2)")
        .bind(project)
        .bind(at)
        .execute(&mut *connection)
        .await
        .map_err(store_error)?;
    if let Some(session) = session {
        sqlx::query(
            "INSERT OR IGNORE INTO sessions (project_id, id, created_at) VALUES (?1, ?2, ?3)",
        )
        .bind(project)
        .bind(session)
        .bind(at)
        .execute(&mut *connection)
        .await
        .map_err(store_error)?;
    }
    if !a.resumes_task {
        sqlx::query(
            "INSERT INTO tasks (project_id, id, session_id, created_at) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(project)
        .bind(a.task_id.as_str())
        .bind(session)
        .bind(at)
        .execute(&mut *connection)
        .await
        .map_err(store_error)?;
    }
    sqlx::query(
        "INSERT INTO runs (project_id, id, task_id, session_id, principal_id, trace_id, \
         endpoint, idempotency_key, fingerprint, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )
    .bind(project)
    .bind(a.run_id.as_str())
    .bind(a.task_id.as_str())
    .bind(session)
    .bind(a.principal_id.as_str())
    .bind(a.trace_id.as_str())
    .bind(a.endpoint.as_str())
    .bind(key)
    .bind(fingerprint)
    .bind(at)
    .execute(&mut *connection)
    .await
    .map_err(store_error)?;
    Ok(Admitted::New(a.run_id))
}

async fn append(connection: &mut SqliteConnection, event: Event) -> Result<u64, StoreError> {
    check_event(&event)?;
    let project = event.project_id.as_str();
    let run = event.run_id.as_str();
    let row = sqlx::query("SELECT task_id, trace_id FROM runs WHERE project_id = ?1 AND id = ?2")
        .bind(project)
        .bind(run)
        .fetch_optional(&mut *connection)
        .await
        .map_err(store_error)?
        .ok_or(StoreError::NotFound)?;
    if id(&row, "task_id", TaskId::new)? != event.task_id
        || id(&row, "trace_id", TraceId::new)? != event.trace_id
    {
        return Err(StoreError::Conflict);
    }
    let attempt = event.attempt_id.as_ref().map(AttemptId::as_str);
    if let Some(attempt) = attempt {
        sqlx::query("SELECT 1 FROM attempts WHERE project_id = ?1 AND run_id = ?2 AND id = ?3")
            .bind(project)
            .bind(run)
            .bind(attempt)
            .fetch_optional(&mut *connection)
            .await
            .map_err(store_error)?
            .ok_or(StoreError::NotFound)?;
    }
    // The write transaction is held, so no other append can take this number.
    let seq: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE project_id = ?1 AND run_id = ?2",
    )
    .bind(project)
    .bind(run)
    .fetch_one(&mut *connection)
    .await
    .map_err(store_error)?;
    let usage = event
        .usage
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| StoreError::Unavailable)?;
    sqlx::query(
        "INSERT INTO events (project_id, run_id, seq, version, attempt_id, at_unix_ms, stage, \
         kind, reason_code, delivery, usage) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )
    .bind(project)
    .bind(run)
    .bind(seq)
    .bind(event.version.as_str())
    .bind(attempt)
    .bind(millis(event.at_unix_ms)?)
    .bind(label(&event.stage)?)
    .bind(label(&event.kind)?)
    .bind(event.reason_code.as_ref().map(ReasonCode::as_str))
    .bind(event.delivery.as_ref().map(label).transpose()?)
    .bind(usage)
    .execute(&mut *connection)
    .await
    .map_err(store_error)?;
    u64::try_from(seq).map_err(|_| StoreError::Unavailable)
}

impl SqliteStore {
    /// [`RunStore::create_attempt`] inside a [`SqliteStore::write`], to commit
    /// with the caller's own rows. `at` is UTC milliseconds.
    pub async fn create_attempt_in(
        connection: &mut SqliteConnection,
        project: &ProjectId,
        run: &RunId,
        attempt: &AttemptId,
        at: u64,
    ) -> Result<(), StoreError> {
        let at = millis(at)?;
        sqlx::query("SELECT 1 FROM runs WHERE project_id = ?1 AND id = ?2")
            .bind(project.as_str())
            .bind(run.as_str())
            .fetch_optional(&mut *connection)
            .await
            .map_err(store_error)?
            .ok_or(StoreError::NotFound)?;
        sqlx::query(
            "INSERT INTO attempts (project_id, id, run_id, state, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 'reserved', ?4, ?4)",
        )
        .bind(project.as_str())
        .bind(attempt.as_str())
        .bind(run.as_str())
        .bind(at)
        .execute(connection)
        .await
        .map_err(store_error)?;
        Ok(())
    }

    /// [`RunStore::transition_attempt`] inside a [`SqliteStore::write`].
    pub async fn transition_attempt_in(
        connection: &mut SqliteConnection,
        project: &ProjectId,
        attempt: &AttemptId,
        to: AttemptState,
        at: u64,
    ) -> Result<(), StoreError> {
        let at = millis(at)?;
        let state: String =
            sqlx::query_scalar("SELECT state FROM attempts WHERE project_id = ?1 AND id = ?2")
                .bind(project.as_str())
                .bind(attempt.as_str())
                .fetch_optional(&mut *connection)
                .await
                .map_err(store_error)?
                .ok_or(StoreError::NotFound)?;
        let state = AttemptState::parse(&state).ok_or(StoreError::Unavailable)?;
        if !state.can_become(to) {
            return Err(StoreError::Conflict);
        }
        let dispatched = (to == AttemptState::DispatchIntent).then_some(at);
        sqlx::query(
            "UPDATE attempts SET state = ?3, updated_at = ?4, \
             dispatched_at = COALESCE(?5, dispatched_at) WHERE project_id = ?1 AND id = ?2",
        )
        .bind(project.as_str())
        .bind(attempt.as_str())
        .bind(to.as_str())
        .bind(at)
        .bind(dispatched)
        .execute(connection)
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn run_exists(&self, project: &ProjectId, run: &RunId) -> Result<(), StoreError> {
        sqlx::query("SELECT 1 FROM runs WHERE project_id = ?1 AND id = ?2")
            .bind(project.as_str())
            .bind(run.as_str())
            .fetch_optional(&self.readers)
            .await
            .map_err(store_error)?
            .map(drop)
            .ok_or(StoreError::NotFound)
    }

    /// Runs a paging query: `?1` project, `?2` and `?3` the cursor, `?4` limit.
    async fn page<T>(
        &self,
        sql: &'static str,
        project: ProjectId,
        request: PageRequest,
        record: fn(&SqliteRow) -> Result<T, StoreError>,
    ) -> Result<Vec<T>, StoreError> {
        // Without a cursor, a bound above every stored row.
        let (at, last) = match request.after {
            Some(Cursor {
                created_at_unix_ms,
                id,
            }) => (millis(created_at_unix_ms)?, id),
            None => (i64::MAX, "\u{10ffff}".into()),
        };
        sqlx::query(sql)
            .bind(project.as_str())
            .bind(at)
            .bind(last)
            .bind(page_limit(request.limit) as i64)
            .fetch_all(&self.readers)
            .await
            .map_err(store_error)?
            .iter()
            .map(record)
            .collect()
    }
}

/// A stored unit variant, such as `dispatch_intent`.
pub(crate) fn label<T: Serialize>(value: &T) -> Result<String, StoreError> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => Ok(text),
        _ => Err(StoreError::Unavailable),
    }
}

pub(crate) fn unlabel<T: DeserializeOwned>(text: String) -> Result<T, StoreError> {
    serde_json::from_value(serde_json::Value::String(text)).map_err(|_| StoreError::Unavailable)
}

pub(crate) fn text(row: &SqliteRow, column: &str) -> Result<String, StoreError> {
    row.try_get(column).map_err(store_error)
}

pub(crate) fn maybe(row: &SqliteRow, column: &str) -> Result<Option<String>, StoreError> {
    row.try_get(column).map_err(store_error)
}

pub(crate) fn id<T>(
    row: &SqliteRow,
    column: &str,
    new: fn(String) -> Result<T, IdError>,
) -> Result<T, StoreError> {
    new(text(row, column)?).map_err(|_| StoreError::Unavailable)
}

pub(crate) fn maybe_id<T>(
    row: &SqliteRow,
    column: &str,
    new: fn(String) -> Result<T, IdError>,
) -> Result<Option<T>, StoreError> {
    maybe(row, column)?
        .map(new)
        .transpose()
        .map_err(|_| StoreError::Unavailable)
}

pub(crate) fn time(row: &SqliteRow, column: &str) -> Result<u64, StoreError> {
    let value: i64 = row.try_get(column).map_err(store_error)?;
    u64::try_from(value).map_err(|_| StoreError::Unavailable)
}

fn session_record(row: &SqliteRow) -> Result<SessionRecord, StoreError> {
    Ok(SessionRecord {
        id: id(row, "id", SessionId::new)?,
        created_at_unix_ms: time(row, "created_at")?,
    })
}

fn task_record(row: &SqliteRow) -> Result<TaskRecord, StoreError> {
    Ok(TaskRecord {
        id: id(row, "id", TaskId::new)?,
        session_id: maybe_id(row, "session_id", SessionId::new)?,
        created_at_unix_ms: time(row, "created_at")?,
    })
}

fn run_record(row: &SqliteRow) -> Result<RunRecord, StoreError> {
    Ok(RunRecord {
        id: id(row, "id", RunId::new)?,
        task_id: id(row, "task_id", TaskId::new)?,
        session_id: maybe_id(row, "session_id", SessionId::new)?,
        principal_id: id(row, "principal_id", PrincipalId::new)?,
        trace_id: id(row, "trace_id", TraceId::new)?,
        endpoint: id(row, "endpoint", EndpointId::new)?,
        created_at_unix_ms: time(row, "created_at")?,
    })
}

fn attempt_record(row: &SqliteRow) -> Result<AttemptRecord, StoreError> {
    let dispatched: Option<i64> = row.try_get("dispatched_at").map_err(store_error)?;
    Ok(AttemptRecord {
        id: id(row, "id", AttemptId::new)?,
        run_id: id(row, "run_id", RunId::new)?,
        state: AttemptState::parse(&text(row, "state")?).ok_or(StoreError::Unavailable)?,
        created_at_unix_ms: time(row, "created_at")?,
        updated_at_unix_ms: time(row, "updated_at")?,
        dispatched_at_unix_ms: dispatched
            .map(u64::try_from)
            .transpose()
            .map_err(|_| StoreError::Unavailable)?,
    })
}

impl Store for SqliteStore {
    fn append(&self, event: Event) -> BoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(self.write(move |c| Box::pin(append(c, event))))
    }
}

impl RunStore for SqliteStore {
    fn admit(&self, admission: Admission) -> BoxFuture<'_, Result<Admitted, StoreError>> {
        Box::pin(async move {
            let at = now(&*self.clock)?;
            self.write(move |c| Box::pin(admit(c, admission, at))).await
        })
    }

    fn record_route(
        &self,
        project: ProjectId,
        run: RunId,
        route: Route,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(self.write(move |c| {
            Box::pin(async move {
                sqlx::query(
                    "INSERT INTO run_routes (project_id, run_id, model, policy_revision, \
                     policy_mode) VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .bind(project.as_str())
                .bind(run.as_str())
                .bind(route.model)
                .bind(route.policy_revision)
                .bind(route.policy_mode)
                .execute(c)
                .await
                .map(drop)
                .map_err(store_error)
            })
        }))
    }

    fn record_changes(
        &self,
        project: ProjectId,
        run: RunId,
        record: ChangeRecord,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            let record = serde_json::to_string(&record).map_err(|_| StoreError::Conflict)?;
            self.write(move |c| {
                Box::pin(async move {
                    sqlx::query(
                        "INSERT INTO run_changes (project_id, run_id, record) VALUES (?1, ?2, ?3)",
                    )
                    .bind(project.as_str())
                    .bind(run.as_str())
                    .bind(record)
                    .execute(c)
                    .await
                    .map(drop)
                    .map_err(store_error)
                })
            })
            .await
        })
    }

    fn create_attempt(
        &self,
        project: ProjectId,
        run: RunId,
        attempt: AttemptId,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            let at = now(&*self.clock)? as u64;
            self.write(move |c| {
                Box::pin(
                    async move { Self::create_attempt_in(c, &project, &run, &attempt, at).await },
                )
            })
            .await
        })
    }

    fn transition_attempt(
        &self,
        project: ProjectId,
        attempt: AttemptId,
        to: AttemptState,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            let at = now(&*self.clock)? as u64;
            self.write(move |c| {
                Box::pin(
                    async move { Self::transition_attempt_in(c, &project, &attempt, to, at).await },
                )
            })
            .await
        })
    }

    fn run(&self, project: ProjectId, run: RunId) -> BoxFuture<'_, Result<RunRecord, StoreError>> {
        Box::pin(async move {
            let row = sqlx::query("SELECT * FROM runs WHERE project_id = ?1 AND id = ?2")
                .bind(project.as_str())
                .bind(run.as_str())
                .fetch_optional(&self.readers)
                .await
                .map_err(store_error)?
                .ok_or(StoreError::NotFound)?;
            run_record(&row)
        })
    }

    fn attempt(
        &self,
        project: ProjectId,
        attempt: AttemptId,
    ) -> BoxFuture<'_, Result<AttemptRecord, StoreError>> {
        Box::pin(async move {
            let row = sqlx::query("SELECT * FROM attempts WHERE project_id = ?1 AND id = ?2")
                .bind(project.as_str())
                .bind(attempt.as_str())
                .fetch_optional(&self.readers)
                .await
                .map_err(store_error)?
                .ok_or(StoreError::NotFound)?;
            attempt_record(&row)
        })
    }

    fn attempts(
        &self,
        project: ProjectId,
        run: RunId,
    ) -> BoxFuture<'_, Result<Vec<AttemptRecord>, StoreError>> {
        Box::pin(async move {
            self.run_exists(&project, &run).await?;
            sqlx::query(
                "SELECT * FROM attempts WHERE project_id = ?1 AND run_id = ?2 \
                 ORDER BY created_at, id",
            )
            .bind(project.as_str())
            .bind(run.as_str())
            .fetch_all(&self.readers)
            .await
            .map_err(store_error)?
            .iter()
            .map(attempt_record)
            .collect()
        })
    }

    fn events(
        &self,
        project: ProjectId,
        run: RunId,
        after: u64,
        limit: u32,
    ) -> BoxFuture<'_, Result<Vec<(u64, Event)>, StoreError>> {
        Box::pin(async move {
            self.run_exists(&project, &run).await?;
            let rows = sqlx::query(
                "SELECT e.*, r.task_id, r.trace_id FROM events e \
                 JOIN runs r ON r.project_id = e.project_id AND r.id = e.run_id \
                 WHERE e.project_id = ?1 AND e.run_id = ?2 AND e.seq > ?3 \
                 ORDER BY e.seq LIMIT ?4",
            )
            .bind(project.as_str())
            .bind(run.as_str())
            .bind(i64::try_from(after).unwrap_or(i64::MAX))
            .bind(page_limit(limit) as i64)
            .fetch_all(&self.readers)
            .await
            .map_err(store_error)?;
            rows.iter()
                .map(|row| {
                    let usage = maybe(row, "usage")?
                        .map(|json| serde_json::from_str(&json))
                        .transpose()
                        .map_err(|_| StoreError::Unavailable)?;
                    let event = Event {
                        version: text(row, "version")?,
                        project_id: project.clone(),
                        task_id: id(row, "task_id", TaskId::new)?,
                        run_id: run.clone(),
                        trace_id: id(row, "trace_id", TraceId::new)?,
                        attempt_id: maybe_id(row, "attempt_id", AttemptId::new)?,
                        at_unix_ms: time(row, "at_unix_ms")?,
                        stage: unlabel(text(row, "stage")?)?,
                        kind: unlabel(text(row, "kind")?)?,
                        reason_code: maybe_id(row, "reason_code", ReasonCode::new)?,
                        delivery: maybe(row, "delivery")?.map(unlabel).transpose()?,
                        usage,
                    };
                    Ok((time(row, "seq")?, event))
                })
                .collect()
        })
    }

    fn sessions(
        &self,
        project: ProjectId,
        page: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>> {
        Box::pin(self.page(
            "SELECT * FROM sessions WHERE project_id = ?1 AND (created_at, id) < (?2, ?3) \
             ORDER BY created_at DESC, id DESC LIMIT ?4",
            project,
            page,
            session_record,
        ))
    }

    fn tasks(
        &self,
        project: ProjectId,
        page: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<TaskRecord>, StoreError>> {
        Box::pin(self.page(
            "SELECT * FROM tasks WHERE project_id = ?1 AND (created_at, id) < (?2, ?3) \
             ORDER BY created_at DESC, id DESC LIMIT ?4",
            project,
            page,
            task_record,
        ))
    }

    fn runs(
        &self,
        project: ProjectId,
        page: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<RunRecord>, StoreError>> {
        Box::pin(self.page(
            "SELECT * FROM runs WHERE project_id = ?1 AND (created_at, id) < (?2, ?3) \
             ORDER BY created_at DESC, id DESC LIMIT ?4",
            project,
            page,
            run_record,
        ))
    }

    fn unresolved_attempts(
        &self,
        project: ProjectId,
        page: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<AttemptRecord>, StoreError>> {
        Box::pin(self.page(
            "SELECT * FROM attempts WHERE project_id = ?1 AND state = 'unresolved' \
             AND (created_at, id) < (?2, ?3) ORDER BY created_at DESC, id DESC LIMIT ?4",
            project,
            page,
            attempt_record,
        ))
    }
}
