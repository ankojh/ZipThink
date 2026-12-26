//! Revocation lists: private append-only files beside the database, which
//! [`SqliteStore::backup`] does not copy. Restoring an older copy of the
//! database cannot undo what a current list records.

use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{Mutex, MutexGuard},
};

use sqlx::SqliteConnection;
use zipthink_core::{PrincipalId, StoreError};

use crate::{
    ContentError, SqliteStore,
    content::database,
    sqlite::{private_file, sync_directory},
    store_error,
};

/// The list of replaced and revoked remote principals in the data directory.
pub const ACCESS_REVOCATION_FILE: &str = "access.revoked";
pub(crate) const ACCESS_HEADER: &str = "zipthink-access-revocations 1 ";

/// One list file: a header line naming it, then one entry per line.
pub(crate) struct ListFile {
    file: File,
    /// Where the last complete entry ends.
    end: u64,
}

impl ListFile {
    /// Opens or creates `name`, returning its ID and its entry lines.
    /// `expected` is the ID the database records, or `None` for a database
    /// that never had a list, which may create it.
    pub(crate) fn open(
        directory: &Path,
        name: &str,
        header: &str,
        expected: Option<&str>,
    ) -> Result<(Self, String, String), ContentError> {
        let refused = ContentError::Revocations;
        let mut file = private_file(&directory.join(name), expected.is_none())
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
            text = format!("{header}{:032x}\n", u128::from_be_bytes(id));
            file.write_all(text.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|_| refused)?;
            sync_directory(directory).map_err(|_| refused)?;
        }
        let end = text.len() as u64;
        let (first, entries) = text.split_once('\n').ok_or(refused)?;
        let id = first.strip_prefix(header).ok_or(refused)?.to_owned();
        if expected.is_some_and(|expected| expected != id) {
            return Err(refused);
        }
        Ok((Self { file, end }, id, entries.to_owned()))
    }

    /// Returns once the line is on disk.
    pub(crate) fn append(&mut self, line: &str) -> Result<(), ContentError> {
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

fn principal_id(line: &str) -> bool {
    line.strip_prefix("remote_")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Remote principals that must never act again. A principal names one revision
/// of a membership or service token, so the list holds no subject or token.
pub struct AccessRevocations {
    list: Mutex<(ListFile, HashSet<String>)>,
}

impl AccessRevocations {
    fn list(&self) -> MutexGuard<'_, (ListFile, HashSet<String>)> {
        // A set and an append-only file stay usable after a panic.
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns once the principal is on disk. Call it before the change that
    /// replaces or revokes the principal commits.
    pub fn add(&self, principal: &PrincipalId) -> Result<(), StoreError> {
        let mut list = self.list();
        if !list.1.contains(principal.as_str()) {
            list.0
                .append(&format!("{principal}\n"))
                .map_err(|_| StoreError::Unavailable)?;
            list.1.insert(principal.as_str().to_owned());
        }
        Ok(())
    }

    pub fn contains(&self, principal: &str) -> bool {
        self.list().1.contains(principal)
    }

    /// Ends every listed membership and token that the database still holds,
    /// as an older copy does. Run it in the writer's transaction.
    pub async fn apply(&self, connection: &mut SqliteConnection) -> Result<(), StoreError> {
        let listed: Vec<String> = self.list().1.iter().cloned().collect();
        for principal in listed {
            sqlx::query("UPDATE workspace_access SET expires = 0 WHERE principal = ?1")
                .bind(principal)
                .execute(&mut *connection)
                .await
                .map_err(store_error)?;
        }
        Ok(())
    }
}

impl SqliteStore {
    /// Opens the access list this database belongs to, creating it for a
    /// database that never had one. A lost, foreign or damaged list is an
    /// error. The list's ID is kept in the audit log, which needs no schema
    /// change, so the previous build still opens the database.
    pub async fn access_revocations(&self) -> Result<AccessRevocations, ContentError> {
        let expected: Option<String> = sqlx::query_scalar(
            "SELECT target FROM workspace_audit WHERE action = 'revocation_list' \
             ORDER BY id LIMIT 1",
        )
        .fetch_optional(self.reader())
        .await
        .map_err(database)?;
        let (file, id, entries) = ListFile::open(
            self.directory(),
            ACCESS_REVOCATION_FILE,
            ACCESS_HEADER,
            expected.as_deref(),
        )?;
        let mut listed = HashSet::new();
        for line in entries.lines() {
            if !principal_id(line) {
                return Err(ContentError::Revocations);
            }
            listed.insert(line.to_owned());
        }
        if expected.is_none() {
            self.write(move |c| {
                Box::pin(async move {
                    sqlx::query(
                        "INSERT INTO workspace_audit(project,actor,action,target,result) \
                         VALUES('', 'system', 'revocation_list', ?1, 'ok')",
                    )
                    .bind(id)
                    .execute(c)
                    .await
                    .map_err(store_error)?;
                    Ok::<_, StoreError>(())
                })
            })
            .await?;
        }
        Ok(AccessRevocations {
            list: Mutex::new((file, listed)),
        })
    }
}
