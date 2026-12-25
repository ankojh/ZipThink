//! The emergency switch's own append-only audit table.

use sqlx::Row;
use zipthink_core::{PrincipalId, ProjectId, ReasonCode, StoreError};

use crate::{SqliteStore, store_error};

/// One change of the switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BypassChange {
    pub enabled: bool,
    pub reason_code: ReasonCode,
    pub principal: PrincipalId,
    pub at_unix_ms: u64,
}

/// The newest row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BypassRecord {
    pub revision: u64,
    /// `None` if the row does not read: the caller must take the switch as on.
    pub change: Option<BypassChange>,
}

impl SqliteStore {
    /// `None` if the switch was never changed.
    pub async fn bypass(&self, project: &ProjectId) -> Result<Option<BypassRecord>, StoreError> {
        let row = sqlx::query(
            "SELECT revision, enabled, reason_code, principal_id, changed_at_unix_ms \
             FROM bypass_changes WHERE project_id = ?1 ORDER BY revision DESC LIMIT 1",
        )
        .bind(project.as_str())
        .fetch_optional(self.reader())
        .await
        .map_err(store_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let revision: i64 = row.try_get("revision").map_err(store_error)?;
        let revision = u64::try_from(revision).map_err(|_| StoreError::Unavailable)?;
        let change = || {
            let enabled = match row.try_get::<i64, _>("enabled").ok()? {
                0 => false,
                1 => true,
                _ => return None,
            };
            let reason: String = row.try_get("reason_code").ok()?;
            let principal: String = row.try_get("principal_id").ok()?;
            let at: i64 = row.try_get("changed_at_unix_ms").ok()?;
            Some(BypassChange {
                enabled,
                reason_code: ReasonCode::new(reason).ok()?,
                principal: PrincipalId::new(principal).ok()?,
                at_unix_ms: u64::try_from(at).ok()?,
            })
        };
        Ok(Some(BypassRecord {
            revision,
            change: change(),
        }))
    }

    /// Appends the change after revision `expected` and returns its revision.
    /// `Conflict` if the switch has moved on; nothing is written then.
    pub async fn set_bypass(
        &self,
        project: &ProjectId,
        expected: u64,
        change: &BypassChange,
    ) -> Result<u64, StoreError> {
        let (project, change) = (project.clone(), change.clone());
        self.write(move |connection| {
            Box::pin(async move {
                let current: i64 = sqlx::query_scalar(
                    "SELECT COALESCE(MAX(revision), 0) FROM bypass_changes WHERE project_id = ?1",
                )
                .bind(project.as_str())
                .fetch_one(&mut *connection)
                .await
                .map_err(store_error)?;
                if u64::try_from(current).ok() != Some(expected) {
                    return Err(StoreError::Conflict);
                }
                let next = current.checked_add(1).ok_or(StoreError::Conflict)?;
                sqlx::query("INSERT INTO bypass_changes VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
                    .bind(project.as_str())
                    .bind(next)
                    .bind(i64::from(change.enabled))
                    .bind(change.reason_code.as_str())
                    .bind(change.principal.as_str())
                    .bind(crate::millis(change.at_unix_ms)?)
                    .execute(&mut *connection)
                    .await
                    .map_err(store_error)?;
                Ok(expected + 1)
            })
        })
        .await
    }
}
