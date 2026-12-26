//! The append-only history of promotion records. What a record means is the
//! caller's: this keeps the rows and writes them with what depends on them.

use sqlx::{Row, SqliteConnection};
use zipthink_core::{ProjectId, StoreError};

use crate::{PolicyEvent, SqliteStore, policies, store_error};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotionRow {
    pub record_id: String,
    pub kind: String,
    /// A JSON object, holding no content of any request.
    pub body: String,
    pub actor: String,
    pub at_unix_ms: i64,
}

/// Whether the rows, as they stand in the writing transaction, still allow it.
pub type PromotionGuard = Box<dyn FnOnce(&[PromotionRow]) -> bool + Send>;

async fn all(
    connection: &mut SqliteConnection,
    project: &str,
) -> Result<Vec<PromotionRow>, StoreError> {
    let rows = sqlx::query(
        "SELECT record_id, kind, body, actor, at_unix_ms FROM promotion_events \
         WHERE project_id = ?1 ORDER BY rowid",
    )
    .bind(project)
    .fetch_all(connection)
    .await
    .map_err(store_error)?;
    rows.iter()
        .map(|row| {
            let text = |column| row.try_get::<String, _>(column).map_err(store_error);
            Ok(PromotionRow {
                record_id: text("record_id")?,
                kind: text("kind")?,
                body: text("body")?,
                actor: text("actor")?,
                at_unix_ms: row.try_get("at_unix_ms").map_err(store_error)?,
            })
        })
        .collect()
}

async fn insert(
    connection: &mut SqliteConnection,
    project: &str,
    row: PromotionRow,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO promotion_events VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
        .bind(project)
        .bind(row.record_id)
        .bind(row.kind)
        .bind(row.body)
        .bind(row.actor)
        .bind(row.at_unix_ms)
        .execute(connection)
        .await
        .map_err(store_error)?;
    Ok(())
}

impl SqliteStore {
    /// Every row of the project, oldest first, behind all queued writes.
    pub async fn promotion_rows(
        &self,
        project: &ProjectId,
    ) -> Result<Vec<PromotionRow>, StoreError> {
        let project = project.clone();
        self.write(move |connection| {
            Box::pin(async move { all(connection, project.as_str()).await })
        })
        .await
    }

    /// Appends one row if `guard` allows it, else [`StoreError::Conflict`].
    pub async fn append_promotion(
        &self,
        project: &ProjectId,
        row: PromotionRow,
        guard: PromotionGuard,
    ) -> Result<(), StoreError> {
        let project = project.clone();
        self.write(move |connection| {
            Box::pin(async move {
                if !guard(&all(connection, project.as_str()).await?) {
                    return Err(StoreError::Conflict);
                }
                insert(connection, project.as_str(), row).await
            })
        })
        .await
    }

    /// [`SqliteStore::activate_policy`] for a revision that needs approval: the
    /// guard judges the stored rows in the same transaction as the pointer, its
    /// event and `row`.
    pub async fn activate_promoted(
        &self,
        project: &ProjectId,
        policy: &str,
        expected: Option<String>,
        event: PolicyEvent,
        row: PromotionRow,
        guard: PromotionGuard,
    ) -> Result<(), StoreError> {
        let (project, policy) = (project.clone(), policy.to_owned());
        self.write(move |connection| {
            Box::pin(async move {
                if !guard(&all(connection, project.as_str()).await?) {
                    return Err(StoreError::Conflict);
                }
                policies::point(connection, project.as_str(), &policy, expected, event).await?;
                insert(connection, project.as_str(), row).await
            })
        })
        .await
    }

    /// Appends the row that withdraws an approval and, in the same transaction,
    /// moves the pointer to the rollback target if it is still where `rollback`
    /// expects.
    pub async fn withdraw_promotion(
        &self,
        project: &ProjectId,
        row: PromotionRow,
        rollback: Option<(String, String, PolicyEvent)>,
    ) -> Result<(), StoreError> {
        let project = project.clone();
        self.write(move |connection| {
            Box::pin(async move {
                insert(connection, project.as_str(), row).await?;
                if let Some((policy, expected, event)) = rollback {
                    let project = project.as_str();
                    let current = policies::active_revision(connection, project, &policy).await?;
                    if current.as_deref() == Some(&expected) {
                        policies::point(connection, project, &policy, current, event).await?;
                    }
                }
                Ok(())
            })
        })
        .await
    }
}
