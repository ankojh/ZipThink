//! Who may continue a response that the provider keeps. A row names it and its
//! owner; it holds no content.

use zipthink_core::{Fingerprint, PrincipalId, ProjectId, StoreError};

use crate::{SqliteStore, millis, now, store_error};

/// The provider's documented retention of a stored response.
/// <https://developers.openai.com/api/docs/guides/conversation-state>
const KEPT_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// Expired rows removed with each new one.
const PRUNED: i64 = 100;

/// The only caller and connection that may continue a response.
#[derive(Debug, Clone)]
pub struct ResponseOwner {
    pub project: ProjectId,
    pub principal: PrincipalId,
    /// Which model connection made it.
    pub connection: Fingerprint,
}

impl SqliteStore {
    /// Remembers a stored response. A row that exists is never changed.
    pub async fn keep_response(
        &self,
        owner: ResponseOwner,
        response: String,
        model: String,
        history_tokens: Option<u64>,
    ) -> Result<(), StoreError> {
        let at = now(&*self.clock)?;
        let expires = at.saturating_add(millis(KEPT_MS)?);
        let tokens = history_tokens.map(millis).transpose()?;
        self.write(move |conn| {
            Box::pin(async move {
                sqlx::query(
                    "DELETE FROM response_links WHERE rowid IN \
                     (SELECT rowid FROM response_links WHERE expires_at <= ?1 LIMIT ?2)",
                )
                .bind(at)
                .bind(PRUNED)
                .execute(&mut *conn)
                .await
                .map_err(store_error)?;
                sqlx::query(
                    "INSERT INTO response_links (project_id, response_id, principal_id, \
                     connection, expires_at, history_tokens, model) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                     ON CONFLICT DO NOTHING",
                )
                .bind(owner.project.as_str())
                .bind(response)
                .bind(owner.principal.as_str())
                .bind(owner.connection.as_bytes().as_slice())
                .bind(expires)
                .bind(tokens)
                .bind(model)
                .execute(&mut *conn)
                .await
                .map_err(store_error)?;
                Ok::<_, StoreError>(())
            })
        })
        .await
    }

    /// The history of a response that `owner` may continue now, as `model`
    /// counts it: `None` if unreported or if another model counted it. An
    /// unknown, expired or foreign response is `NotFound` alike.
    pub async fn response_history(
        &self,
        owner: &ResponseOwner,
        response: &str,
        model: &str,
    ) -> Result<Option<u64>, StoreError> {
        let at = now(&*self.clock)?;
        let tokens: Option<(Option<i64>,)> = sqlx::query_as(
            "SELECT CASE WHEN model = ?6 THEN history_tokens END \
             FROM response_links WHERE project_id = ?1 \
             AND response_id = ?2 AND principal_id = ?3 AND connection = ?4 AND expires_at > ?5",
        )
        .bind(owner.project.as_str())
        .bind(response)
        .bind(owner.principal.as_str())
        .bind(owner.connection.as_bytes().as_slice())
        .bind(at)
        .bind(model)
        .fetch_optional(self.reader())
        .await
        .map_err(store_error)?;
        let (tokens,) = tokens.ok_or(StoreError::NotFound)?;
        Ok(tokens.and_then(|tokens| u64::try_from(tokens).ok()))
    }
}
