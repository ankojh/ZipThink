//! Restoring a backup into a new data directory. It is built beside the target
//! and renamed into place last, so that a failed or interrupted restore leaves
//! nothing at the target.

use std::{
    ffi::OsString,
    fs::{self, DirBuilder, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use sqlx::{ConnectOptions, Connection, Row, SqliteConnection, sqlite::SqliteConnectOptions};
use zipthink_core::{Clock, StoreError};

use crate::{
    ContentError, ContentStore, MIGRATOR, OpenError, SqliteStore,
    content::{LIST_HEADER, REVOCATION_FILE},
    revocations::{ACCESS_HEADER, ACCESS_REVOCATION_FILE},
    sqlite::{DATABASE_FILE, sync_directory},
    store_error,
};

/// The migration that added workspace members and tokens.
const ACCESS_SCHEMA: i64 = 19;
/// The migration that records which access list is the database's.
const ACCESS_LIST_SCHEMA: i64 = 20;

/// The files a restore reads. The lists are the current ones, never copies
/// taken with the backup.
pub struct RestoreSource<'a> {
    pub backup: &'a Path,
    pub content_revocations: &'a Path,
    pub access_revocations: &'a Path,
}

/// Why nothing was restored. Carries no content or driver message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RestoreError {
    /// The target, or the directory it is built in, exists.
    Exists,
    /// The backup cannot be read.
    Backup,
    /// Newer than this build, or a migration differs or failed.
    Schema,
    /// Integrity or foreign key checks failed.
    Damaged,
    /// A list is missing, damaged or belongs to another database.
    Revocations,
    Open(OpenError),
    Unavailable,
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Exists => "the target or its .partial directory already exists",
            Self::Backup => "the backup cannot be read",
            Self::Schema => "the backup's schema is newer than this build or was changed",
            Self::Damaged => "the backup failed its integrity or foreign key check",
            Self::Revocations => "a revocation list is missing, damaged or from another database",
            Self::Open(error) => return error.fmt(f),
            Self::Unavailable => "the restore could not be written",
        })
    }
}

impl std::error::Error for RestoreError {}

impl From<StoreError> for RestoreError {
    fn from(_: StoreError) -> Self {
        Self::Unavailable
    }
}

impl From<ContentError> for RestoreError {
    fn from(error: ContentError) -> Self {
        match error {
            ContentError::Revocations => Self::Revocations,
            ContentError::Open(error) => Self::Open(error),
            _ => Self::Unavailable,
        }
    }
}

/// A restored store that nothing can use yet. Dropping it removes it.
pub struct Restoring {
    staging: PathBuf,
    target: PathBuf,
    store: Option<Arc<SqliteStore>>,
    /// The backup's last migration, before any upgrade.
    pub backup_schema: i64,
}

impl Restoring {
    /// Copies the backup and the lists, checks schema, integrity and foreign
    /// keys, upgrades an older schema, applies both lists and cancels the
    /// unfinished comparison jobs, which may have run since the backup.
    pub async fn prepare(
        source: RestoreSource<'_>,
        target: &Path,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, RestoreError> {
        let target: PathBuf = target.components().collect();
        let mut name: OsString = target.file_name().ok_or(RestoreError::Unavailable)?.into();
        name.push(".partial");
        let staging = target.with_file_name(name);
        if fs::symlink_metadata(&target).is_ok() {
            return Err(RestoreError::Exists);
        }
        DirBuilder::new()
            .mode(0o700)
            .create(&staging)
            .map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => RestoreError::Exists,
                _ => RestoreError::Unavailable,
            })?;
        // Owns the directory from here: every error removes it.
        let mut restoring = Self {
            staging,
            target,
            store: None,
            backup_schema: 0,
        };
        let database = restoring.staging.join(DATABASE_FILE);
        copy(source.backup, &database).map_err(|_| RestoreError::Backup)?;
        for (from, name, header) in [
            (source.content_revocations, REVOCATION_FILE, LIST_HEADER),
            (
                source.access_revocations,
                ACCESS_REVOCATION_FILE,
                ACCESS_HEADER,
            ),
        ] {
            let to = restoring.staging.join(name);
            copy(from, &to).map_err(|_| RestoreError::Revocations)?;
            // An empty file must not pass as a new list.
            if !fs::read_to_string(&to)
                .is_ok_and(|text| text.starts_with(header) && text.contains('\n'))
            {
                return Err(RestoreError::Revocations);
            }
        }
        restoring.backup_schema = check(&database).await?;

        let store = SqliteStore::open(&restoring.staging, clock.clone())
            .await
            .map_err(RestoreError::Open)?;
        let store = Arc::new(store);
        restoring.store = Some(store.clone());
        ContentStore::open(store.clone(), clock).await?;
        let access = store.access_revocations().await?;
        store
            .write(move |c| {
                Box::pin(async move {
                    access.apply(c).await?;
                    cancel_jobs(c).await
                })
            })
            .await?;
        Ok(restoring)
    }

    /// The store being built, for the caller's own checks.
    pub fn store(&self) -> Result<Arc<SqliteStore>, RestoreError> {
        self.store.clone().ok_or(RestoreError::Unavailable)
    }

    /// Closes the store and renames it to the target. The caller must hold no
    /// other handle to the store.
    pub async fn commit(mut self) -> Result<(), RestoreError> {
        let store = self.store.take().and_then(Arc::into_inner);
        store.ok_or(RestoreError::Unavailable)?.close().await;
        if fs::symlink_metadata(&self.target).is_ok() {
            return Err(RestoreError::Exists);
        }
        sync_directory(&self.staging).map_err(|_| RestoreError::Unavailable)?;
        fs::rename(&self.staging, &self.target).map_err(|_| RestoreError::Unavailable)?;
        let parent = self.target.parent().filter(|p| !p.as_os_str().is_empty());
        sync_directory(parent.unwrap_or(Path::new("."))).map_err(|_| RestoreError::Unavailable)
    }
}

impl Drop for Restoring {
    fn drop(&mut self) {
        // Gone already after `commit`.
        let _ = fs::remove_dir_all(&self.staging);
    }
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(from)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut from = fs::File::open(from)?;
    let mut to = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)?;
    io::copy(&mut from, &mut to)?;
    to.sync_all()
}

/// Checks the copy before anything may change it, and returns its schema.
async fn check(database: &Path) -> Result<i64, RestoreError> {
    let mut c = SqliteConnectOptions::new()
        .filename(database)
        .read_only(true)
        .immutable(true)
        .disable_statement_logging()
        .connect()
        .await
        .map_err(|_| RestoreError::Damaged)?;
    let damaged = |_: sqlx::Error| RestoreError::Damaged;
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&mut c)
        .await
        .map_err(damaged)?;
    let orphans = sqlx::query("PRAGMA foreign_key_check")
        .fetch_optional(&mut c)
        .await
        .map_err(damaged)?;
    if integrity != "ok" || orphans.is_some() {
        return Err(RestoreError::Damaged);
    }
    let applied = sqlx::query("SELECT version, checksum, success FROM _sqlx_migrations")
        .fetch_all(&mut c)
        .await
        .map_err(|_| RestoreError::Schema)?;
    let mut schema = 0;
    for row in applied {
        let version: i64 = row.try_get("version").map_err(damaged)?;
        let checksum: Vec<u8> = row.try_get("checksum").map_err(damaged)?;
        let success: bool = row.try_get("success").map_err(damaged)?;
        let known = MIGRATOR
            .iter()
            .any(|m| m.version == version && m.checksum.as_ref() == checksum);
        if !success || !known {
            return Err(RestoreError::Schema);
        }
        schema = schema.max(version);
    }
    // Members or tokens with no list recorded for them: what was replaced or
    // revoked is unknown, and any list offered would be adopted as theirs.
    if schema >= ACCESS_SCHEMA {
        let unlisted: bool = sqlx::query_scalar(if schema >= ACCESS_LIST_SCHEMA {
            "SELECT EXISTS (SELECT 1 FROM workspace_access) \
                 AND NOT EXISTS (SELECT 1 FROM access_list)"
        } else {
            "SELECT EXISTS (SELECT 1 FROM workspace_access)"
        })
        .fetch_one(&mut c)
        .await
        .map_err(damaged)?;
        if unlisted {
            return Err(RestoreError::Revocations);
        }
    }
    c.close().await.map_err(damaged)?;
    Ok(schema)
}

async fn cancel_jobs(c: &mut SqliteConnection) -> Result<(), StoreError> {
    for sql in [
        "UPDATE job_cells SET state = IIF(state = 'sent', 'unresolved', 'cancelled'), \
         lease_expires_unix_ms = NULL WHERE state IN ('queued', 'leased', 'sent')",
        "UPDATE jobs SET state = 'cancelled' \
         WHERE state IN ('queued', 'running', 'cancelling')",
    ] {
        sqlx::query(sql)
            .execute(&mut *c)
            .await
            .map_err(store_error)?;
    }
    Ok(())
}
