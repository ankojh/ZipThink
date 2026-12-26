//! Remote access is bound to a project and a single membership revision.
//! Only route templates enter the decision. No user-supplied resource IDs.
use crate::auth::{Identity, digest, random_hex};
use axum::{
    Json,
    extract::{Extension, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqliteConnection;
use std::sync::Arc;
use zipthink_core::{PrincipalId, ProjectId, StoreError};
use zipthink_store::{AccessRevocations, SqliteStore, store_error};

#[derive(Clone)]
pub(crate) struct Access {
    pub store: Arc<SqliteStore>,
    pub project: ProjectId,
    pub revoked: Arc<AccessRevocations>,
}

#[derive(Clone)]
pub(crate) struct Grant {
    pub principal: PrincipalId,
    pub role: String,
    pub content: bool,
    pub expires: i64,
}

impl Grant {
    pub fn allows(&self, method: &str, path: &str) -> bool {
        let admin = self.role == "admin";
        let run = admin || self.role == "operator";
        let review = admin || self.role == "reviewer";
        match (method, path.strip_prefix("/zipthink/v1").unwrap_or(path)) {
            (
                "GET",
                "/session"
                | "/connections"
                | "/capabilities"
                | "/playground"
                | "/sessions"
                | "/tasks"
                | "/traces"
                | "/traces/{id}"
                | "/allowances"
                | "/privacy"
                | "/bypass"
                | "/suites"
                | "/compare/{id}"
                | "/compare/{id}/events",
            )
            | ("DELETE", "/session") => true,
            ("GET", "/traces/{id}/content") => self.content,
            ("GET", "/reviews") | ("POST", "/reviews/{id}") => review && self.content,
            ("POST", "/tasks/{id}/outcomes") => review,
            (
                "POST",
                "/playground/runs"
                | "/playground/preview"
                | "/preview"
                | "/compare"
                | "/compare/{id}/cancel"
                | "/v1/messages"
                | "/v1/chat/completions"
                | "/v1/responses",
            ) => run,
            ("GET", "/reports/{id}" | "/operations" | "/metrics") => run,
            (
                "GET",
                "/access"
                | "/policies"
                | "/policies/{id}"
                | "/policies/{id}/export"
                | "/promotions"
                | "/promotions/{id}",
            )
            | (
                "POST",
                "/access"
                | "/allowances"
                | "/policies/{id}/validate"
                | "/policies/{id}/revisions"
                | "/policies/{id}/activate"
                | "/policies/{id}/rollback"
                | "/promotions"
                | "/promotions/{id}/job"
                | "/promotions/{id}/attestations"
                | "/promotions/{id}/critical"
                | "/promotions/{id}/grow",
            )
            | ("PUT", "/bypass")
            | ("DELETE", "/traces/{id}/content") => admin,
            _ => false,
        }
    }
}

fn principal() -> Result<String, StoreError> {
    Ok(format!(
        "remote_{}",
        random_hex::<16>().ok_or(StoreError::Unavailable)?
    ))
}

impl Access {
    pub async fn initialize(
        &self,
        issuer: String,
        client: String,
        admin: String,
    ) -> Result<(), StoreError> {
        let project = self.project.to_string();
        let revoked = self.revoked.clone();
        self.store
            .write(move |c| {
                Box::pin(async move {
                    let (project_id, admin_subject) = (project.clone(), admin);
                    // Before anything is served: an older copy of the database
                    // gets no revoked principal back.
                    revoked.apply(c).await?;
                    let created = sqlx::query("INSERT OR IGNORE INTO workspace VALUES(?,?,?)")
                        .bind(&project)
                        .bind(&issuer)
                        .bind(&client)
                        .execute(&mut *c)
                        .await
                        .map_err(store_error)?
                        .rows_affected();
                    if created == 1 {
                        sqlx::query(
                            "INSERT INTO workspace_access \
                             VALUES(?,?,0,?,'admin',0,unixepoch()+31536000,1,NULL)",
                        )
                        .bind(&project)
                        .bind(&admin_subject)
                        .bind(principal()?)
                        .execute(&mut *c)
                        .await
                        .map_err(store_error)?;
                    } else {
                        sqlx::query(
                            "SELECT 1 FROM workspace WHERE project=? AND issuer=? AND client=?",
                        )
                        .bind(&project)
                        .bind(issuer)
                        .bind(client)
                        .fetch_one(&mut *c)
                        .await
                        .map_err(store_error)?;
                        recover_admin(c, &revoked, &project_id, &admin_subject).await?;
                    }
                    Ok(())
                })
            })
            .await
    }

    pub async fn member(&self, subject: &str) -> Option<PrincipalId> {
        let id: String = sqlx::query_scalar(
            "SELECT principal FROM workspace_access WHERE project=? AND service=0 AND \
             subject=? AND expires>unixepoch()",
        )
        .bind(self.project.as_str())
        .bind(subject)
        .fetch_optional(self.store.reader())
        .await
        .ok()??;
        PrincipalId::new(id).ok()
    }

    pub async fn token(&self, key: &str) -> Option<PrincipalId> {
        let id: String = sqlx::query_scalar(
            "SELECT principal FROM workspace_access WHERE project=? AND service=1 AND \
             verifier=? AND expires>unixepoch()",
        )
        .bind(self.project.as_str())
        .bind(digest(key).to_vec())
        .fetch_optional(self.store.reader())
        .await
        .ok()??;
        PrincipalId::new(id).ok()
    }

    pub async fn grant(&self, id: &PrincipalId) -> Option<Grant> {
        let (role, content, expires) = sqlx::query_as(
            "SELECT role,content,expires FROM workspace_access WHERE project=? AND \
             principal=? AND expires>unixepoch()",
        )
        .bind(self.project.as_str())
        .bind(id.as_str())
        .fetch_optional(self.store.reader())
        .await
        .ok()??;
        Some(Grant {
            principal: id.clone(),
            role,
            content,
            expires,
        })
    }
}

/// A listed principal that the database still calls an administrator was ended
/// by [`AccessRevocations::apply`]: a crash cut a change short, or this is an
/// older copy. If that leaves no administrator, the configured subject gets a
/// new grant, so that a restore or a crash locks nobody out for good. A change
/// through the API never leaves that state, and expiry does not either.
async fn recover_admin(
    c: &mut SqliteConnection,
    revoked: &AccessRevocations,
    project: &str,
    admin: &str,
) -> Result<(), StoreError> {
    let ended: Vec<(String, String)> = sqlx::query_as(
        "SELECT subject,principal FROM workspace_access WHERE project=? AND service=0 AND \
         role='admin' AND expires=0",
    )
    .bind(project)
    .fetch_all(&mut *c)
    .await
    .map_err(store_error)?;
    let ended: Vec<_> = ended
        .into_iter()
        .filter(|(_, id)| revoked.contains(id))
        .collect();
    if ended.is_empty() {
        return Ok(());
    }
    let active = sqlx::query(
        "SELECT 1 FROM workspace_access WHERE project=? AND service=0 AND role='admin' AND \
         expires>unixepoch()",
    )
    .bind(project)
    .fetch_optional(&mut *c)
    .await
    .map_err(store_error)?;
    // Dealt with: a later expiry of every administrator is not this case.
    for (subject, _) in ended {
        sqlx::query(
            "UPDATE workspace_access SET principal=? WHERE project=? AND service=0 AND subject=?",
        )
        .bind(principal()?)
        .bind(project)
        .bind(subject)
        .execute(&mut *c)
        .await
        .map_err(store_error)?;
    }
    if active.is_some() {
        return Ok(());
    }
    let target = principal()?;
    sqlx::query(
        "INSERT INTO workspace_access VALUES(?,?,0,?,'admin',0,unixepoch()+31536000,1,NULL) \
         ON CONFLICT(project,service,subject) DO UPDATE SET principal=excluded.principal, \
         role='admin', content=0, expires=excluded.expires, revision=revision+1",
    )
    .bind(project)
    .bind(admin)
    .bind(&target)
    .execute(&mut *c)
    .await
    .map_err(store_error)?;
    sqlx::query(
        "INSERT INTO workspace_audit(project,actor,action,target,result) \
         VALUES(?,'system','recover_admin',?,'ok')",
    )
    .bind(project)
    .bind(target)
    .execute(c)
    .await
    .map_err(store_error)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    subject: String,
    service: bool,
    role: String,
    content: bool,
    // Zero revokes. Every other change replaces the previous credential.
    expires: i64,
}

pub(crate) async fn list(State(access): State<Access>) -> Result<Json<Value>, StatusCode> {
    type Entry = (String, bool, String, bool, i64, i64);
    let rows: Vec<Entry> = sqlx::query_as(
        "SELECT subject,service,role,content,expires,revision FROM workspace_access \
         WHERE project=? ORDER BY service,subject",
    )
    .bind(access.project.as_str())
    .fetch_all(access.store.reader())
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let entries: Vec<_> = rows
        .into_iter()
        .map(|(subject, service, role, content, expires, revision)| {
            json!({
                "subject": subject,
                "service": service,
                "role": role,
                "content": content,
                "expires": expires,
                "revision": revision
            })
        })
        .collect();
    Ok(Json(json!({"entries": entries})))
}

// A successful membership edit can end the administrator's own session.
// Its fixed acknowledgement carries neither a credential nor project data.
#[derive(Clone)]
pub(crate) struct Acknowledgement;

pub(crate) async fn change(
    State(access): State<Access>,
    Extension(actor): Extension<Identity>,
    Json(change): Json<Change>,
) -> Result<Response, StatusCode> {
    let Change {
        subject,
        service,
        role,
        content,
        expires,
    } = change;
    if subject.trim().is_empty()
        || subject.len() > 255
        || subject.chars().any(char::is_control)
        || !matches!(role.as_str(), "viewer" | "operator" | "admin" | "reviewer")
        || (service && (role != "operator" || content))
        || !(0..=253402300799).contains(&expires)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let secret = if service && expires != 0 {
        Some(random_hex::<32>().ok_or(StatusCode::SERVICE_UNAVAILABLE)?)
    } else {
        None
    };
    let verifier = secret.as_deref().map(|s| digest(s).to_vec());
    let project = access.project.to_string();
    let revoked = access.revoked.clone();
    let result: Result<(), StoreError> = access
        .store
        .write(move |c| {
            Box::pin(async move {
                // Serialize the admin check, rotation and audit with worker dispatch.
                sqlx::query(
                    "SELECT 1 FROM workspace_access WHERE project=? AND principal=? AND \
                     role='admin' AND service=0 AND expires>unixepoch() AND (?=0 OR ? > \
                     unixepoch())",
                )
                .bind(&project)
                .bind(actor.principal.as_str())
                .bind(expires)
                .bind(expires)
                .fetch_one(&mut *c)
                .await
                .map_err(store_error)?;
                let replaced: Option<String> = sqlx::query_scalar(
                    "SELECT principal FROM workspace_access WHERE project=? AND service=? AND \
                     subject=?",
                )
                .bind(&project)
                .bind(service)
                .bind(&subject)
                .fetch_optional(&mut *c)
                .await
                .map_err(store_error)?;
                let target = principal()?;
                sqlx::query(
                    "INSERT INTO workspace_access VALUES(?,?,?,?,?,?,?,1,?) ON \
                     CONFLICT(project,service,subject) DO UPDATE SET \
                     principal=excluded.principal, role=excluded.role, content=excluded.content, \
                     expires=excluded.expires, revision=revision+1, verifier=excluded.verifier",
                )
                .bind(&project)
                .bind(subject)
                .bind(service)
                .bind(&target)
                .bind(role)
                .bind(content)
                .bind(expires)
                .bind(verifier)
                .execute(&mut *c)
                .await
                .map_err(store_error)?;
                // A replacement must leave at least one active administrator.
                sqlx::query(
                    "SELECT 1 FROM workspace_access WHERE project=? AND service=0 AND \
                     role='admin' AND expires>unixepoch()",
                )
                .bind(&project)
                .fetch_one(&mut *c)
                .await
                .map_err(store_error)?;
                let action = if expires == 0 {
                    "revoke"
                } else if service {
                    "rotate"
                } else {
                    "membership"
                };
                sqlx::query(
                    "INSERT INTO workspace_audit(project,actor,action,target,result) \
                     VALUES(?,?,?,?,'ok')",
                )
                .bind(project)
                .bind(actor.principal.as_str())
                .bind(action)
                .bind(target)
                .execute(c)
                .await
                .map_err(store_error)?;
                // Last, after every check, and on disk before the commit that
                // the answer acknowledges.
                if let Some(replaced) = replaced {
                    let id = PrincipalId::new(replaced).map_err(|_| StoreError::Unavailable)?;
                    revoked.add(&id)?;
                }
                Ok(())
            })
        })
        .await;
    result.map_err(|_| StatusCode::FORBIDDEN)?;
    match secret {
        Some(value) => Ok(Json(json!({"secret":value})).into_response()),
        None => Ok((Extension(Acknowledgement), Json(json!({"secret":null}))).into_response()),
    }
}
