//! The in-process backend. It creates no files and forgets everything when
//! dropped, so it has nothing to recover.
//!
//! It is bounded. Past [`MemoryStore::MAX_RUNS`] runs in a project, the oldest
//! run with no attempt reserved or in flight is forgotten, with its idempotency
//! key: a retry that old is admitted as new.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use zipthink_core::{
    Admission, Admitted, AttemptId, AttemptRecord, AttemptState, BoxFuture, Clock, Cursor, Event,
    Fingerprint, IdempotencyKey, PageRequest, ProjectId, RunId, RunRecord, RunStore, SessionId,
    SessionRecord, Store, StoreError, TaskId, TaskRecord,
};

use crate::{check_event, millis, now, page_limit};

struct Run {
    /// Admission order within the project.
    number: u64,
    record: RunRecord,
    key: Option<IdempotencyKey>,
    fingerprint: Fingerprint,
    events: Vec<Event>,
}

#[derive(Default)]
struct Project {
    sessions: BTreeMap<SessionId, SessionRecord>,
    tasks: BTreeMap<TaskId, TaskRecord>,
    runs: BTreeMap<RunId, Run>,
    attempts: BTreeMap<AttemptId, AttemptRecord>,
    admitted: u64,
}

impl Project {
    /// Forgets the oldest idle run, or refuses if every run is busy.
    fn evict(&mut self) -> Result<(), StoreError> {
        let busy: BTreeSet<&RunId> = self
            .attempts
            .values()
            .filter(|a| {
                matches!(
                    a.state,
                    AttemptState::Reserved | AttemptState::DispatchIntent
                )
            })
            .map(|a| &a.run_id)
            .collect();
        let oldest = self
            .runs
            .iter()
            .filter(|(id, _)| !busy.contains(id))
            .min_by_key(|(_, run)| run.number)
            .map(|(id, _)| id.clone())
            .ok_or(StoreError::Unavailable)?;
        let Some(run) = self.runs.remove(&oldest) else {
            return Ok(());
        };
        self.attempts.retain(|_, a| a.run_id != oldest);
        let task = run.record.task_id;
        if !self.runs.values().any(|r| r.record.task_id == task) {
            self.tasks.remove(&task);
        }
        if let Some(session) = run.record.session_id
            && !self
                .runs
                .values()
                .any(|r| r.record.session_id.as_ref() == Some(&session))
            && !self
                .tasks
                .values()
                .any(|t| t.session_id.as_ref() == Some(&session))
        {
            self.sessions.remove(&session);
        }
        Ok(())
    }
}

/// [`RunStore`] in memory, with the semantics of the SQLite store.
pub struct MemoryStore {
    clock: Arc<dyn Clock>,
    projects: Mutex<BTreeMap<ProjectId, Project>>,
}

impl MemoryStore {
    /// Runs kept for each project.
    pub const MAX_RUNS: usize = 1000;
    /// Attempts and events kept for each run.
    const MAX_ATTEMPTS: usize = 64;
    const MAX_EVENTS: usize = 1000;

    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            projects: Mutex::default(),
        }
    }

    fn with<T>(
        &self,
        work: impl FnOnce(&mut BTreeMap<ProjectId, Project>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        work(&mut *self.projects.lock().map_err(|_| StoreError::Unavailable)?)
    }

    fn project<T>(
        &self,
        id: &ProjectId,
        work: impl FnOnce(&mut Project) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        self.with(|projects| match projects.get_mut(id) {
            Some(project) => work(project),
            None => work(&mut Project::default()),
        })
    }

    fn admit_now(&self, a: Admission) -> Result<Admitted, StoreError> {
        let at = now(&*self.clock)? as u64;
        self.with(|projects| {
            let known = projects.get(&a.project_id);
            if let (Some(key), Some(project)) = (a.key, known) {
                let earlier = project.runs.values().find(|run| {
                    run.key == Some(key)
                        && run.record.principal_id == a.principal_id
                        && run.record.endpoint == a.endpoint
                });
                if let Some(run) = earlier {
                    return if run.fingerprint == a.fingerprint {
                        Ok(Admitted::Existing(run.record.id.clone()))
                    } else {
                        Err(StoreError::Conflict)
                    };
                }
            }
            if known.is_some_and(|p| p.runs.contains_key(&a.run_id)) {
                return Err(StoreError::Conflict);
            }
            let has_task = known.is_some_and(|p| p.tasks.contains_key(&a.task_id));
            match (a.resumes_task, has_task) {
                (true, false) => return Err(StoreError::NotFound),
                (false, true) => return Err(StoreError::Conflict),
                _ => {}
            }

            let project = projects.entry(a.project_id).or_default();
            if project.runs.len() >= Self::MAX_RUNS {
                project.evict()?;
                // The resumed task may have gone with that run.
                if a.resumes_task && !project.tasks.contains_key(&a.task_id) {
                    return Err(StoreError::NotFound);
                }
            }
            project.admitted += 1;
            if let Some(id) = &a.session_id {
                project
                    .sessions
                    .entry(id.clone())
                    .or_insert_with(|| SessionRecord {
                        id: id.clone(),
                        created_at_unix_ms: at,
                    });
            }
            project
                .tasks
                .entry(a.task_id.clone())
                .or_insert_with(|| TaskRecord {
                    id: a.task_id.clone(),
                    session_id: a.session_id.clone(),
                    created_at_unix_ms: at,
                });
            let record = RunRecord {
                id: a.run_id.clone(),
                task_id: a.task_id,
                session_id: a.session_id,
                principal_id: a.principal_id,
                trace_id: a.trace_id,
                endpoint: a.endpoint,
                created_at_unix_ms: at,
            };
            let run = Run {
                number: project.admitted,
                record,
                key: a.key,
                fingerprint: a.fingerprint,
                events: Vec::new(),
            };
            project.runs.insert(a.run_id.clone(), run);
            Ok(Admitted::New(a.run_id))
        })
    }

    fn append_now(&self, event: Event) -> Result<u64, StoreError> {
        check_event(&event)?;
        self.project(&event.project_id.clone(), |project| {
            let run = project
                .runs
                .get_mut(&event.run_id)
                .ok_or(StoreError::NotFound)?;
            if run.record.task_id != event.task_id || run.record.trace_id != event.trace_id {
                return Err(StoreError::Conflict);
            }
            if let Some(id) = &event.attempt_id
                && project
                    .attempts
                    .get(id)
                    .is_none_or(|a| a.run_id != event.run_id)
            {
                return Err(StoreError::NotFound);
            }
            if run.events.len() >= Self::MAX_EVENTS {
                return Err(StoreError::Unavailable);
            }
            run.events.push(event);
            Ok(run.events.len() as u64)
        })
    }

    fn create_now(
        &self,
        project: ProjectId,
        run: RunId,
        attempt: AttemptId,
    ) -> Result<(), StoreError> {
        let at = now(&*self.clock)? as u64;
        self.project(&project, |project| {
            if !project.runs.contains_key(&run) {
                return Err(StoreError::NotFound);
            }
            if project.attempts.contains_key(&attempt) {
                return Err(StoreError::Conflict);
            }
            let of_run = project.attempts.values().filter(|a| a.run_id == run);
            if of_run.count() >= Self::MAX_ATTEMPTS {
                return Err(StoreError::Unavailable);
            }
            let record = AttemptRecord {
                id: attempt.clone(),
                run_id: run,
                state: AttemptState::Reserved,
                created_at_unix_ms: at,
                updated_at_unix_ms: at,
                dispatched_at_unix_ms: None,
            };
            project.attempts.insert(attempt, record);
            Ok(())
        })
    }

    fn transition_now(
        &self,
        project: ProjectId,
        attempt: AttemptId,
        to: AttemptState,
    ) -> Result<(), StoreError> {
        let at = now(&*self.clock)? as u64;
        self.project(&project, |project| {
            let record = project
                .attempts
                .get_mut(&attempt)
                .ok_or(StoreError::NotFound)?;
            if !record.state.can_become(to) {
                return Err(StoreError::Conflict);
            }
            record.state = to;
            record.updated_at_unix_ms = at;
            if to == AttemptState::DispatchIntent {
                record.dispatched_at_unix_ms = Some(at);
            }
            Ok(())
        })
    }
}

/// Newest first, after the cursor.
fn page<T>(
    items: impl Iterator<Item = T>,
    request: &PageRequest,
    key: impl Fn(&T) -> (u64, &str),
) -> Result<Vec<T>, StoreError> {
    let after = match &request.after {
        Some(Cursor {
            created_at_unix_ms,
            id,
        }) => {
            millis(*created_at_unix_ms)?;
            Some((*created_at_unix_ms, id.as_str()))
        }
        None => None,
    };
    let mut items: Vec<T> = items
        .filter(|item| after.is_none_or(|after| key(item) < after))
        .collect();
    items.sort_by(|a, b| key(b).cmp(&key(a)));
    items.truncate(page_limit(request.limit));
    Ok(items)
}

fn ready<'a, T: Send + 'a>(result: Result<T, StoreError>) -> BoxFuture<'a, Result<T, StoreError>> {
    Box::pin(std::future::ready(result))
}

impl Store for MemoryStore {
    fn append(&self, event: Event) -> BoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(async move { self.append_now(event) })
    }
}

impl RunStore for MemoryStore {
    fn admit(&self, admission: Admission) -> BoxFuture<'_, Result<Admitted, StoreError>> {
        Box::pin(async move { self.admit_now(admission) })
    }

    fn create_attempt(
        &self,
        project: ProjectId,
        run: RunId,
        attempt: AttemptId,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move { self.create_now(project, run, attempt) })
    }

    fn transition_attempt(
        &self,
        project: ProjectId,
        attempt: AttemptId,
        to: AttemptState,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move { self.transition_now(project, attempt, to) })
    }

    fn run(&self, project: ProjectId, run: RunId) -> BoxFuture<'_, Result<RunRecord, StoreError>> {
        ready(self.project(&project, |p| {
            let run = p.runs.get(&run).ok_or(StoreError::NotFound)?;
            Ok(run.record.clone())
        }))
    }

    fn attempt(
        &self,
        project: ProjectId,
        attempt: AttemptId,
    ) -> BoxFuture<'_, Result<AttemptRecord, StoreError>> {
        ready(self.project(&project, |p| {
            p.attempts
                .get(&attempt)
                .cloned()
                .ok_or(StoreError::NotFound)
        }))
    }

    fn attempts(
        &self,
        project: ProjectId,
        run: RunId,
    ) -> BoxFuture<'_, Result<Vec<AttemptRecord>, StoreError>> {
        ready(self.project(&project, |p| {
            if !p.runs.contains_key(&run) {
                return Err(StoreError::NotFound);
            }
            let mut found: Vec<_> = p
                .attempts
                .values()
                .filter(|a| a.run_id == run)
                .cloned()
                .collect();
            found.sort_by_key(|a| (a.created_at_unix_ms, a.id.clone()));
            Ok(found)
        }))
    }

    fn events(
        &self,
        project: ProjectId,
        run: RunId,
        after: u64,
        limit: u32,
    ) -> BoxFuture<'_, Result<Vec<(u64, Event)>, StoreError>> {
        ready(self.project(&project, |p| {
            let events = &p.runs.get(&run).ok_or(StoreError::NotFound)?.events;
            Ok((1..)
                .zip(events)
                .filter(|(seq, _)| *seq > after)
                .take(page_limit(limit))
                .map(|(seq, event)| (seq, event.clone()))
                .collect())
        }))
    }

    fn sessions(
        &self,
        project: ProjectId,
        request: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>> {
        ready(self.project(&project, |p| {
            page(p.sessions.values().cloned(), &request, |s| {
                (s.created_at_unix_ms, s.id.as_str())
            })
        }))
    }

    fn tasks(
        &self,
        project: ProjectId,
        request: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<TaskRecord>, StoreError>> {
        ready(self.project(&project, |p| {
            page(p.tasks.values().cloned(), &request, |t| {
                (t.created_at_unix_ms, t.id.as_str())
            })
        }))
    }

    fn runs(
        &self,
        project: ProjectId,
        request: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<RunRecord>, StoreError>> {
        ready(self.project(&project, |p| {
            page(p.runs.values().map(|r| r.record.clone()), &request, |r| {
                (r.created_at_unix_ms, r.id.as_str())
            })
        }))
    }

    fn unresolved_attempts(
        &self,
        project: ProjectId,
        request: PageRequest,
    ) -> BoxFuture<'_, Result<Vec<AttemptRecord>, StoreError>> {
        ready(self.project(&project, |p| {
            let unresolved = p
                .attempts
                .values()
                .filter(|a| a.state == AttemptState::Unresolved)
                .cloned();
            page(unresolved, &request, |a| {
                (a.created_at_unix_ms, a.id.as_str())
            })
        }))
    }
}
