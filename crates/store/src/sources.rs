//! Sources kept for later turns of one session, only while session retention
//! is on. They are sealed, keyed, revoked, expired and cleaned up as captured
//! content is ([`crate::content`]). Capture is a separate permission: neither
//! turns the other on.
//!
//! What is kept is exact. A source that redaction would change is refused and
//! stays in request memory.

use std::{collections::BTreeSet, sync::Arc};

use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row;
use zeroize::Zeroizing;
use zipthink_core::{
    BoxFuture, ByteRange, HandleSource, NewSource, OsHandles, PutError, Recovered, Resolve,
    SourceCaller, SourceHandle, SourceLimits, SourceStore, Unavailable,
    policy::{Alias, PolicyV1, Retention, Storage},
    sources::{authorized_bytes, check_new},
};

use crate::{
    content::{
        CaptureSettings, ContentError, ContentStore, KeyError, KeyLookup, bound, check_key, cipher,
        database, lock, seal, unseal,
    },
    millis, now,
    redact::would_redact,
};

/// Whether the reference names a usable key, without opening any storage.
pub fn check_content_key(keys: &KeyLookup, key_ref: &str) -> Result<(), KeyError> {
    match cipher(keys, key_ref) {
        Ok(_) => Ok(()),
        Err(ContentError::Key(error)) => Err(error),
        Err(_) => Err(KeyError::Malformed),
    }
}

fn digest(handle: &SourceHandle) -> String {
    let hash = Sha256::digest(handle.as_str().as_bytes());
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a row's ciphertext is bound to.
struct Binding<'a> {
    digest: &'a str,
    project: &'a str,
    principal: &'a str,
    session: &'a str,
    run: &'a str,
    source: &'a str,
    revision: i64,
    ranges: &'a str,
    destinations: &'a str,
    length: i64,
    key_ref: &'a str,
    expires: i64,
}

impl Binding<'_> {
    fn bytes(&self) -> Vec<u8> {
        bound(&[
            "zipthink.source.1",
            self.digest,
            self.project,
            self.principal,
            self.session,
            self.run,
            self.source,
            &self.revision.to_string(),
            self.ranges,
            self.destinations,
            &self.length.to_string(),
            self.key_ref,
            &self.expires.to_string(),
        ])
    }
}

/// The durable [`SourceStore`]. Every read and write needs the caller's session
/// grant.
pub struct SessionSources {
    content: Arc<ContentStore>,
    settings: CaptureSettings,
    limits: SourceLimits,
}

impl SessionSources {
    /// Refused unless the installation's policy retains sources for a session
    /// and the key is the one used before. `settings` is as for capture, but
    /// does not turn capture on; its `ttl` is how long a source can be read.
    pub async fn open(
        content: Arc<ContentStore>,
        policy: &PolicyV1,
        settings: CaptureSettings,
        limits: SourceLimits,
    ) -> Result<Self, ContentError> {
        if policy.source_retention != Retention::Session || policy.storage == Storage::None {
            return Err(ContentError::NotPermitted);
        }
        let cipher = cipher(&settings.keys, &settings.key_ref)?;
        let key_ref = settings.key_ref.clone();
        content
            .store
            .write(move |c| Box::pin(async move { check_key(c, &cipher, &key_ref).await }))
            .await?;
        Ok(Self {
            content,
            settings,
            limits,
        })
    }

    async fn keep(
        &self,
        caller: &SourceCaller,
        source: NewSource<'_>,
    ) -> Result<SourceHandle, PutError> {
        let (Some(grant), Some(session), true) =
            (caller.grant(), &caller.session, caller.may_run())
        else {
            return Err(PutError::NotPermitted);
        };
        let length = check_new(&source, &self.limits)?;
        if would_redact(source.text, &self.settings.secrets) {
            return Err(PutError::Sensitive);
        }
        let text = Zeroizing::new(source.text.to_owned());
        let failed = |_| PutError::Unavailable;
        // Looked up each time, so that a withdrawn key stops retention at once.
        let cipher = cipher(&self.settings.keys, &self.settings.key_ref).map_err(failed)?;
        let handle = OsHandles.handle().ok_or(PutError::Unavailable)?;
        let destinations: BTreeSet<&str> = source
            .destinations
            .intersection(&grant.destinations)
            .map(Alias::as_str)
            .collect();
        let destinations = serde_json::json!(destinations).to_string();
        let ranges: Vec<[u64; 2]> = source
            .allowed
            .ranges
            .iter()
            .map(|r| [r.start, r.end])
            .collect();
        let ranges = serde_json::json!(ranges).to_string();
        let at = now(&*self.content.clock).map_err(|_| PutError::Unavailable)?;
        let ttl = self.settings.ttl.min(CaptureSettings::MAX_TTL);
        let ttl = i64::try_from(ttl.as_millis()).map_err(|_| PutError::Unavailable)?;
        let expires = at.saturating_add(ttl);
        let length = millis(length).map_err(|_| PutError::TooLarge)?;
        let limits = self.limits;

        let digest = digest(&handle);
        let (project, principal) = (caller.project().clone(), caller.principal().clone());
        let (session, run) = (session.clone(), caller.run.clone());
        let name = source.allowed.source.clone();
        let revision = i64::from(source.allowed.revision);
        let key_ref = self.settings.key_ref.clone();
        let written = self
            .content
            .store
            .write(move |c| {
                Box::pin(async move {
                    let (project, run) = (project.as_str(), run.as_str());
                    let (principal, session) = (principal.as_str(), session.as_str());
                    let live = sqlx::query(
                        "SELECT 1 FROM runs WHERE project_id = ?1 AND id = ?2 \
                         AND principal_id = ?3 AND session_id = ?4 AND NOT EXISTS \
                         (SELECT 1 FROM content_revocations \
                         WHERE project_id = ?1 AND run_id = ?2)",
                    )
                    .bind(project)
                    .bind(run)
                    .bind(principal)
                    .bind(session)
                    .fetch_optional(&mut *c)
                    .await
                    .map_err(database)?;
                    live.ok_or(ContentError::NotPermitted)?;
                    let row = sqlx::query(
                        "SELECT COUNT(*) AS items, COALESCE(SUM(length), 0) AS used \
                         FROM retained_sources WHERE project_id = ?1 AND run_id = ?2",
                    )
                    .bind(project)
                    .bind(run)
                    .fetch_one(&mut *c)
                    .await
                    .map_err(database)?;
                    let items: i64 = row.try_get("items").map_err(database)?;
                    let used: i64 = row.try_get("used").map_err(database)?;
                    let fits = used
                        .checked_add(length)
                        .and_then(|used| u64::try_from(used).ok())
                        .is_some_and(|used| used <= limits.run_bytes);
                    if !fits || usize::try_from(items).map_or(true, |n| n >= limits.items) {
                        return Err(ContentError::TooLarge);
                    }
                    check_key(c, &cipher, &key_ref).await?;
                    let binding = Binding {
                        digest: &digest,
                        project,
                        principal,
                        session,
                        run,
                        source: &name,
                        revision,
                        ranges: &ranges,
                        destinations: &destinations,
                        length,
                        key_ref: &key_ref,
                        expires,
                    };
                    let (nonce, sealed) = seal(&cipher, text.as_bytes(), &binding.bytes())?;
                    sqlx::query(
                        "INSERT INTO retained_sources (handle_digest, project_id, principal_id, \
                         session_id, run_id, source_id, revision, ranges, destinations, length, \
                         key_ref, created_at, expires_at, nonce, sealed) VALUES (?1, ?2, ?3, ?4, \
                         ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                    )
                    .bind(digest.as_str())
                    .bind(project)
                    .bind(principal)
                    .bind(session)
                    .bind(run)
                    .bind(name.as_str())
                    .bind(revision)
                    .bind(ranges.as_str())
                    .bind(destinations.as_str())
                    .bind(length)
                    .bind(key_ref.as_str())
                    .bind(at)
                    .bind(expires)
                    .bind(nonce.as_slice())
                    .bind(sealed)
                    .execute(c)
                    .await
                    .map_err(database)?;
                    Ok::<_, ContentError>(())
                })
            })
            .await;
        match written {
            Ok(()) => Ok(handle),
            Err(ContentError::NotPermitted) => Err(PutError::NotPermitted),
            Err(ContentError::TooLarge) => Err(PutError::TooLarge),
            Err(_) => Err(PutError::Unavailable),
        }
    }

    async fn read(&self, caller: &SourceCaller, request: &Resolve) -> Option<Recovered> {
        let grant = caller.grant().filter(|_| caller.may_run())?;
        let session = caller.session.as_ref()?;
        if !grant.destinations.contains(&request.destination) {
            return None;
        }
        let digest = digest(&request.handle);
        let row = sqlx::query(
            "SELECT run_id, source_id, revision, ranges, destinations, length, key_ref, \
             expires_at, nonce, sealed FROM retained_sources s WHERE handle_digest = ?1 \
             AND project_id = ?2 AND principal_id = ?3 AND session_id = ?4 AND revision = ?5 \
             AND NOT EXISTS (SELECT 1 FROM content_revocations r \
             WHERE r.project_id = s.project_id AND r.run_id = s.run_id)",
        )
        .bind(digest.as_str())
        .bind(caller.project().as_str())
        .bind(caller.principal().as_str())
        .bind(session.as_str())
        .bind(i64::from(request.revision))
        .fetch_optional(self.content.store.reader())
        .await
        .ok()??;
        let expires: i64 = row.try_get("expires_at").ok()?;
        if now(&*self.content.clock).ok()? >= expires {
            return None;
        }
        let destinations: String = row.try_get("destinations").ok()?;
        let allowed: Value = serde_json::from_str(&destinations).ok()?;
        let wanted = request.destination.as_str();
        if !allowed.as_array()?.iter().any(|d| d == wanted) {
            return None;
        }
        let run: String = row.try_get("run_id").ok()?;
        let source: String = row.try_get("source_id").ok()?;
        let ranges: String = row.try_get("ranges").ok()?;
        let key_ref: String = row.try_get("key_ref").ok()?;
        let binding = Binding {
            digest: &digest,
            project: caller.project().as_str(),
            principal: caller.principal().as_str(),
            session: session.as_str(),
            run: &run,
            source: &source,
            revision: request.revision.into(),
            ranges: &ranges,
            destinations: &destinations,
            length: row.try_get("length").ok()?,
            key_ref: &key_ref,
            expires,
        };
        let cipher = cipher(&self.settings.keys, &key_ref).ok()?;
        let sealed: Vec<u8> = row.try_get("sealed").ok()?;
        let nonce = row.try_get("nonce").ok()?;
        let text = Zeroizing::new(unseal(&cipher, nonce, &sealed, &binding.bytes())?);
        let text = std::str::from_utf8(&text).ok()?;
        let ranges: Vec<[u64; 2]> = serde_json::from_str(&ranges).ok()?;
        let ranges: Vec<ByteRange> = ranges
            .into_iter()
            .map(|[start, end]| ByteRange::new(start, end))
            .collect();
        let found = authorized_bytes(text, &ranges, &request.ranges, &self.limits)?;
        // It may have expired or been revoked while being read.
        let revoked = {
            let list = lock(&self.content.list);
            list.revoked_sources.contains(&digest)
                || list
                    .revoked
                    .iter()
                    .any(|(p, r)| p == caller.project() && r.as_str() == run)
        };
        (!revoked && now(&*self.content.clock).ok()? < expires).then_some(found)
    }

    /// Listed first, so that neither a failed commit nor a restored copy
    /// revives it.
    async fn end(&self, caller: &SourceCaller, handle: &SourceHandle) -> Result<(), ContentError> {
        let session = caller.session.clone().ok_or(ContentError::NotFound)?;
        let (project, principal) = (caller.project().clone(), caller.principal().clone());
        let digest = digest(handle);
        let list = self.content.list.clone();
        self.content
            .store
            .write(move |c| {
                Box::pin(async move {
                    let owned = sqlx::query(
                        "SELECT 1 FROM retained_sources WHERE handle_digest = ?1 \
                         AND project_id = ?2 AND principal_id = ?3 AND session_id = ?4",
                    )
                    .bind(digest.as_str())
                    .bind(project.as_str())
                    .bind(principal.as_str())
                    .bind(session.as_str())
                    .fetch_optional(&mut *c)
                    .await
                    .map_err(database)?;
                    owned.ok_or(ContentError::NotFound)?;
                    lock(&list).add_source(&digest)?;
                    sqlx::query("DELETE FROM retained_sources WHERE handle_digest = ?1")
                        .bind(digest.as_str())
                        .execute(c)
                        .await
                        .map_err(database)?;
                    Ok::<_, ContentError>(())
                })
            })
            .await?;
        // Best effort: cleanup tries again.
        let _ = self.content.store.truncate_wal().await;
        Ok(())
    }
}

impl SourceStore for SessionSources {
    fn put<'a>(
        &'a self,
        caller: &'a SourceCaller,
        source: NewSource<'a>,
    ) -> BoxFuture<'a, Result<SourceHandle, PutError>> {
        Box::pin(self.keep(caller, source))
    }

    fn resolve<'a>(
        &'a self,
        caller: &'a SourceCaller,
        request: &'a Resolve,
    ) -> BoxFuture<'a, Result<Recovered, Unavailable>> {
        Box::pin(async move { self.read(caller, request).await.ok_or(Unavailable) })
    }

    fn revoke<'a>(
        &'a self,
        caller: &'a SourceCaller,
        handle: &'a SourceHandle,
    ) -> BoxFuture<'a, Result<(), Unavailable>> {
        Box::pin(async move { self.end(caller, handle).await.map_err(|_| Unavailable) })
    }

    /// The content cleanup, which also removes expired content.
    fn expire(&self) -> BoxFuture<'_, Result<u32, Unavailable>> {
        Box::pin(async move {
            self.content
                .cleanup(u32::MAX)
                .await
                .map_err(|_| Unavailable)
        })
    }
}
