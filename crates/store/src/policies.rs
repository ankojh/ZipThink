//! Workload policy revisions, their activation history and the active pointer.
//! Every query names the project.

use serde::Serialize;
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use zipthink_core::{ProjectId, StoreError};

use crate::{SqliteStore, store_error};

/// Most rows of one listing.
pub const POLICY_LIST_LIMIT: u32 = 100;

/// One immutable document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicyRevision {
    /// The digest of the document.
    pub revision: String,
    /// What was active when it was stored.
    pub parent: Option<String>,
    pub actor: String,
    pub reason_code: String,
    pub created_at_unix_ms: i64,
}

/// One activation or rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicyEvent {
    pub audit_id: String,
    pub action: String,
    pub revision: String,
    pub previous: Option<String>,
    /// What runs under this activation record as their policy revision.
    pub effective_revision: String,
    pub evidence_id: Option<String>,
    pub actor: String,
    pub reason_code: String,
    pub at_unix_ms: i64,
}

/// What is active for one policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivePointer {
    pub policy_id: String,
    pub revision: String,
    pub audit_id: String,
    pub document: String,
}

macro_rules! pointers {
    () => {
        "SELECT a.policy_id, a.revision, a.audit_id, r.document FROM policy_active a \
         JOIN policy_revisions r USING (project_id, policy_id, revision) \
         WHERE a.project_id = ?1"
    };
}

fn text(row: &SqliteRow, column: &str) -> Result<String, StoreError> {
    row.try_get(column).map_err(store_error)
}

fn optional(row: &SqliteRow, column: &str) -> Result<Option<String>, StoreError> {
    row.try_get(column).map_err(store_error)
}

fn number(row: &SqliteRow, column: &str) -> Result<i64, StoreError> {
    row.try_get(column).map_err(store_error)
}

fn pointer(row: &SqliteRow) -> Result<ActivePointer, StoreError> {
    Ok(ActivePointer {
        policy_id: text(row, "policy_id")?,
        revision: text(row, "revision")?,
        audit_id: text(row, "audit_id")?,
        document: text(row, "document")?,
    })
}

async fn active_revision(
    connection: &mut SqliteConnection,
    project: &str,
    policy: &str,
) -> Result<Option<String>, StoreError> {
    sqlx::query_scalar(
        "SELECT revision FROM policy_active WHERE project_id = ?1 AND policy_id = ?2",
    )
    .bind(project)
    .bind(policy)
    .fetch_optional(connection)
    .await
    .map_err(store_error)
}

impl SqliteStore {
    /// Stores a revision under its digest. `false` if it was there already;
    /// the first one stays as it was.
    pub async fn add_policy_revision(
        &self,
        project: &ProjectId,
        policy: &str,
        document: String,
        revision: PolicyRevision,
    ) -> Result<bool, StoreError> {
        let (project, policy) = (project.clone(), policy.to_owned());
        self.write(move |connection| {
            Box::pin(async move {
                let parent = active_revision(connection, project.as_str(), &policy).await?;
                let done = sqlx::query(
                    "INSERT OR IGNORE INTO policy_revisions VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )
                .bind(project.as_str())
                .bind(&policy)
                .bind(revision.revision)
                .bind(document)
                .bind(parent)
                .bind(revision.actor)
                .bind(revision.reason_code)
                .bind(revision.created_at_unix_ms)
                .execute(connection)
                .await
                .map_err(store_error)?;
                Ok(done.rows_affected() == 1)
            })
        })
        .await
    }

    /// The document of one revision.
    pub async fn policy_document(
        &self,
        project: &ProjectId,
        policy: &str,
        revision: &str,
    ) -> Result<Option<String>, StoreError> {
        sqlx::query_scalar(
            "SELECT document FROM policy_revisions \
             WHERE project_id = ?1 AND policy_id = ?2 AND revision = ?3",
        )
        .bind(project.as_str())
        .bind(policy)
        .bind(revision)
        .fetch_optional(self.reader())
        .await
        .map_err(store_error)
    }

    /// The project's policy IDs and what is active for each.
    pub async fn policy_ids(
        &self,
        project: &ProjectId,
    ) -> Result<Vec<(String, Option<String>)>, StoreError> {
        let rows = sqlx::query(
            "SELECT DISTINCT r.policy_id, a.revision AS active FROM policy_revisions r \
             LEFT JOIN policy_active a USING (project_id, policy_id) \
             WHERE r.project_id = ?1 ORDER BY r.policy_id LIMIT ?2",
        )
        .bind(project.as_str())
        .bind(POLICY_LIST_LIMIT)
        .fetch_all(self.reader())
        .await
        .map_err(store_error)?;
        rows.iter()
            .map(|row| Ok((text(row, "policy_id")?, optional(row, "active")?)))
            .collect()
    }

    /// The newest revisions first.
    pub async fn policy_revisions(
        &self,
        project: &ProjectId,
        policy: &str,
    ) -> Result<Vec<PolicyRevision>, StoreError> {
        let rows = sqlx::query(
            "SELECT revision, parent, principal_id, reason_code, created_at_unix_ms \
             FROM policy_revisions WHERE project_id = ?1 AND policy_id = ?2 \
             ORDER BY created_at_unix_ms DESC, rowid DESC LIMIT ?3",
        )
        .bind(project.as_str())
        .bind(policy)
        .bind(POLICY_LIST_LIMIT)
        .fetch_all(self.reader())
        .await
        .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                Ok(PolicyRevision {
                    revision: text(row, "revision")?,
                    parent: optional(row, "parent")?,
                    actor: text(row, "principal_id")?,
                    reason_code: text(row, "reason_code")?,
                    created_at_unix_ms: number(row, "created_at_unix_ms")?,
                })
            })
            .collect()
    }

    /// The newest events first.
    pub async fn policy_history(
        &self,
        project: &ProjectId,
        policy: &str,
    ) -> Result<Vec<PolicyEvent>, StoreError> {
        let rows = sqlx::query(
            "SELECT * FROM policy_events WHERE project_id = ?1 AND policy_id = ?2 \
             ORDER BY sequence DESC LIMIT ?3",
        )
        .bind(project.as_str())
        .bind(policy)
        .bind(POLICY_LIST_LIMIT)
        .fetch_all(self.reader())
        .await
        .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                Ok(PolicyEvent {
                    audit_id: text(row, "audit_id")?,
                    action: text(row, "action")?,
                    revision: text(row, "revision")?,
                    previous: optional(row, "previous")?,
                    effective_revision: text(row, "effective_revision")?,
                    evidence_id: optional(row, "evidence_id")?,
                    actor: text(row, "principal_id")?,
                    reason_code: text(row, "reason_code")?,
                    at_unix_ms: number(row, "at_unix_ms")?,
                })
            })
            .collect()
    }

    /// Whether this revision was ever active.
    pub async fn policy_was_active(
        &self,
        project: &ProjectId,
        policy: &str,
        revision: &str,
    ) -> Result<bool, StoreError> {
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM policy_events \
             WHERE project_id = ?1 AND policy_id = ?2 AND revision = ?3 LIMIT 1",
        )
        .bind(project.as_str())
        .bind(policy)
        .bind(revision)
        .fetch_optional(self.reader())
        .await
        .map_err(store_error)?;
        Ok(found.is_some())
    }

    /// Every active pointer of the project.
    pub async fn active_policies(
        &self,
        project: &ProjectId,
    ) -> Result<Vec<ActivePointer>, StoreError> {
        let rows = sqlx::query(pointers!())
            .bind(project.as_str())
            .fetch_all(self.reader())
            .await
            .map_err(store_error)?;
        rows.iter().map(pointer).collect()
    }

    /// One pointer as it is after every write queued before this call, so that
    /// it settles a write whose result is unknown.
    pub async fn settled_policy(
        &self,
        project: &ProjectId,
        policy: &str,
    ) -> Result<Option<ActivePointer>, StoreError> {
        let (project, policy) = (project.clone(), policy.to_owned());
        self.write(move |connection| {
            Box::pin(async move {
                let one = concat!(pointers!(), " AND a.policy_id = ?2");
                let row = sqlx::query(one)
                    .bind(project.as_str())
                    .bind(policy)
                    .fetch_optional(connection)
                    .await
                    .map_err(store_error)?;
                row.as_ref().map(pointer).transpose()
            })
        })
        .await
    }

    /// Moves the pointer from `expected` and appends the event, both or
    /// neither. `event.previous` is set from `expected`. `Conflict` if the
    /// pointer is elsewhere.
    pub async fn activate_policy(
        &self,
        project: &ProjectId,
        policy: &str,
        expected: Option<String>,
        event: PolicyEvent,
    ) -> Result<(), StoreError> {
        let (project, policy) = (project.clone(), policy.to_owned());
        self.write(move |connection| {
            Box::pin(async move {
                let project = project.as_str();
                if active_revision(connection, project, &policy).await? != expected {
                    return Err(StoreError::Conflict);
                }
                sqlx::query(
                    "INSERT INTO policy_active VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT (project_id, policy_id) \
                     DO UPDATE SET revision = ?3, audit_id = ?4",
                )
                .bind(project)
                .bind(&policy)
                .bind(&event.revision)
                .bind(&event.audit_id)
                .execute(&mut *connection)
                .await
                .map_err(store_error)?;
                sqlx::query(
                    "INSERT INTO policy_events SELECT ?1, ?2, COALESCE(MAX(sequence), 0) + 1, \
                     ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11 FROM policy_events \
                     WHERE project_id = ?1 AND policy_id = ?2",
                )
                .bind(project)
                .bind(&policy)
                .bind(event.audit_id)
                .bind(event.action)
                .bind(event.revision)
                .bind(expected)
                .bind(event.effective_revision)
                .bind(event.evidence_id)
                .bind(event.actor)
                .bind(event.reason_code)
                .bind(event.at_unix_ms)
                .execute(connection)
                .await
                .map_err(store_error)?;
                Ok(())
            })
        })
        .await
    }
}
