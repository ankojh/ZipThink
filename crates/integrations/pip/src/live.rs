use super::*;
use std::sync::{
    Arc, Mutex, OnceLock, RwLock,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{mpsc, watch};
use zipthink_core::{EventSink, RunStore, SinkError};

type Item = Option<Arc<(u64, Event)>>;
struct Outlet {
    tx: mpsc::Sender<Item>,
    gap: Arc<OnceLock<(RunId, u64)>>,
}

/// A single project. Registration only locks an unused slot for writing.
pub struct Bridge {
    grant: Grant,
    registering: Mutex<()>,
    disabled: AtomicBool,
    revoked: watch::Sender<bool>,
    slots: [RwLock<Option<Outlet>>; 16],
}

impl Bridge {
    pub fn new(config: &InstallationConfig) -> Result<Self, Error> {
        Ok(Self {
            registering: Mutex::new(()),
            disabled: AtomicBool::new(false),
            grant: Grant::from_config(config)?,
            revoked: watch::channel(false).0,
            slots: Default::default(),
        })
    }
    fn check(&self) -> Result<(), Error> {
        if *self.revoked.borrow() {
            Err(DENIED)
        } else {
            Ok(())
        }
    }
    pub fn revoke(&self) {
        self.disabled.store(true, Ordering::Release);
        self.revoked.send_replace(true);
        for slot in &self.slots {
            slot.write().unwrap().take();
        }
    }
    pub fn subscribe(&self, capacity: usize) -> Result<Subscription, Error> {
        self.check()?;
        if !(1..=4096).contains(&capacity) {
            return Err("invalid_capacity");
        }
        // Serialize registrations so no writer ever contends with a
        // producer reading an active slot.
        let _registration = self.registering.lock().unwrap();
        for slot in &self.slots {
            if slot.read().unwrap().as_ref().is_some_and(Outlet::active) {
                continue;
            }
            let mut writer = slot.write().unwrap();
            self.check()?;
            let (tx, rx) = mpsc::channel(capacity);
            let gap = Arc::new(OnceLock::new());
            *writer = Some(Outlet {
                tx,
                gap: gap.clone(),
            });
            return Ok(Subscription {
                rx,
                gap,
                grant: self.grant.clone(),
                revoked: self.revoked.subscribe(),
                timelines: BTreeMap::new(),
                tracked: 0,
                done: false,
            });
        }
        Err("subscriber_limit")
    }

    /// Replay stored events only. Ledger snapshots come from the history export.
    pub async fn replay(
        &self,
        store: &dyn RunStore,
        run: &RunId,
        after: Option<&str>,
    ) -> Result<Vec<Line>, Error> {
        self.check()?;
        let key = self.grant.key(run);
        let position = self.grant.position(&key, after)?;
        let mut state = Timeline::default();
        let mut lines = Vec::new();
        loop {
            self.check()?;
            let page = store
                .events(self.grant.project.clone(), run.clone(), state.last, 128)
                .await
                .map_err(|_| "store_unavailable")?;
            self.check()?;
            if page.is_empty() {
                break;
            }
            for (seq, event) in page {
                if event.project_id != self.grant.project || event.run_id != *run {
                    return Err(DENIED);
                }
                let line = state.project(&key, seq, &event)?;
                if seq > position {
                    lines.push(line)
                }
            }
        }
        if position > state.last {
            return Err(INVALID);
        }
        lines.push(state.end(&self.grant, &key));
        self.check()?;
        Ok(lines)
    }
}
impl Outlet {
    fn active(&self) -> bool {
        !self.tx.is_closed() && self.gap.get().is_none()
    }
}
impl EventSink for Bridge {
    fn emit(&self, _: Event) -> Result<(), SinkError> {
        Err(SinkError)
    }
    fn recorded(&self, seq: u64, event: Event) -> Result<(), SinkError> {
        if self.disabled.load(Ordering::Acquire)
            || event.project_id != self.grant.project
            || seq == 0
        {
            return Err(SinkError);
        }
        let item = Arc::new((seq, event));
        for slot in &self.slots {
            let Ok(reader) = slot.try_read() else {
                continue;
            };
            if let Some(out) = reader.as_ref()
                && out.active()
                && let Err(mpsc::error::TrySendError::Full(_)) = out.tx.try_send(Some(item.clone()))
                && out.gap.set((item.1.run_id.clone(), seq)).is_ok()
            {
                // The receiver may have drained the queue between
                // try_send and setting gap. Wake it in that case.
                let _ = out.tx.try_send(None);
            }
        }
        Ok(())
    }
}

pub struct Subscription {
    rx: mpsc::Receiver<Item>,
    gap: Arc<OnceLock<(RunId, u64)>>,
    grant: Grant,
    revoked: watch::Receiver<bool>,
    timelines: BTreeMap<RunId, Timeline>,
    tracked: usize,
    done: bool,
}
impl Subscription {
    fn discard(&mut self) {
        self.done = true;
        self.rx.close();
        while self.rx.try_recv().is_ok() {}
        self.timelines.clear();
    }

    /// Last delivered sequence for this run, even after overflow.
    pub fn cursor(&self, run: &RunId) -> Option<String> {
        if *self.revoked.borrow() {
            return None;
        }
        self.timelines
            .get(run)
            .map(|t| self.grant.cursor(&self.grant.key(run), t.last))
    }

    pub async fn next(&mut self) -> Option<Line> {
        if self.done {
            return None;
        }
        if *self.revoked.borrow() {
            self.discard();
            return None;
        }
        if self.gap.get().is_some() {
            self.rx.close()
        }
        let item = tokio::select! {
            item=self.rx.recv()=>item,
            _=self.revoked.changed()=>None,
        };
        if *self.revoked.borrow() {
            self.discard();
            return None;
        }
        if let Some(Some(item)) = item {
            let (seq, e) = &*item;
            let key = self.grant.key(&e.run_id);
            // Bound retained cursor and parent state even for a reader
            // that drains promptly but never drops its subscription.
            let existing = self.timelines.get(&e.run_id);
            // A late subscription or out-of-order notification must never
            // advance a resume cursor past a missing event.
            let expected = existing.map_or(1, |state| state.last.saturating_add(1));
            if *seq != expected {
                self.rx.close();
                self.done = true;
                return Some(Line::new(
                    &key,
                    Body::Gap {
                        first_missing_seq: expected,
                        reason: "sequence",
                    },
                ));
            }
            let new_attempt = e
                .attempt_id
                .as_ref()
                .is_some_and(|id| existing.is_none_or(|state| !state.attempts.contains_key(id)));
            self.tracked += usize::from(existing.is_none()) + usize::from(new_attempt);
            if self.tracked > 4096 {
                self.rx.close();
                self.done = true;
                return Some(Line::new(
                    &key,
                    Body::Gap {
                        first_missing_seq: *seq,
                        reason: "overflow",
                    },
                ));
            }
            let state = self.timelines.entry(e.run_id.clone()).or_default();
            return state.project(&key, *seq, e).ok();
        }
        self.done = true;
        let (run, seq) = self.gap.get()?;
        Some(Line::new(
            &self.grant.key(run),
            Body::Gap {
                first_missing_seq: *seq,
                reason: "overflow",
            },
        ))
    }
}
