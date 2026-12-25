//! One cursor over a scenario, and the response stream of each dispatch.

use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use zipthink_core::{Clock, Measure, Usage};

use crate::{
    price::PriceCatalog,
    scenario::{BodyMatch, Fault, Scenario, ScenarioError, Step},
};

/// Entries kept in each log, so a repeating mock cannot grow without limit.
const LOG_LIMIT: usize = 4096;

/// A dispatch the script did not expect, or a required step that never ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptError {
    pub case: String,
    /// The expected or unused step. For an extra call, the last step.
    pub step: Option<String>,
    pub kind: ScriptErrorKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptErrorKind {
    /// No step is left.
    UnexpectedCall,
    /// The request is not the next expected one. The step is not consumed.
    Mismatch,
    /// A required step was never dispatched.
    Unused,
}

impl ScriptErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnexpectedCall => "unexpected_call",
            Self::Mismatch => "mismatch",
            Self::Unused => "unused_step",
        }
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "case {}", self.case)?;
        if let Some(step) = &self.step {
            write!(f, " step {step}")?;
        }
        write!(f, ": {}", self.kind.as_str())
    }
}

impl std::error::Error for ScriptError {}

/// One thing the mock did. `step` is the zero-based step number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MockEvent {
    pub step: Option<usize>,
    pub kind: MockEventKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockEventKind {
    Dispatched,
    /// Refused as unexpected or mismatched.
    Rejected,
    Head {
        status: u16,
    },
    Chunk {
        index: usize,
        len: usize,
    },
    Completed,
    /// The script dropped the connection.
    Disconnected,
    /// The consumer went away before the end.
    Cancelled,
}

/// How a dispatch ended, if it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchState {
    Open,
    Completed,
    Disconnected,
    Lost,
    Cancelled,
}

/// The accounting facts of one matched dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchRecord {
    /// 1-based send number.
    pub send: u64,
    pub step: usize,
    pub state: DispatchState,
    pub possible_charge: bool,
    /// Unknown until the response completes.
    pub usage: Usage,
    /// Microdollars. `Absent` when nothing can be billed; `Unknown` while the
    /// exposure has no known amount.
    pub charge: Measure<u64>,
}

/// A request kept in memory for test inspection.
#[derive(Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    /// Names are lower case. Empty for an in-process dispatch.
    pub headers: Vec<(String, Vec<u8>)>,
    pub body: Vec<u8>,
}

impl fmt::Debug for RecordedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RecordedRequest(<{} bytes redacted>)", self.body.len())
    }
}

#[derive(Default)]
struct State {
    cursor: usize,
    sends: u64,
    used: Vec<bool>,
    events: VecDeque<MockEvent>,
    records: VecDeque<DispatchRecord>,
    violations: VecDeque<ScriptError>,
    requests: Option<VecDeque<RecordedRequest>>,
}

fn push<T>(log: &mut VecDeque<T>, value: T) {
    if log.len() == LOG_LIMIT {
        log.pop_front();
    }
    log.push_back(value);
}

/// A scenario and how far it has run. Share one between both interfaces.
pub struct Script {
    scenario: Scenario,
    prices: PriceCatalog,
    state: Mutex<State>,
}

impl Script {
    pub fn new(scenario: Scenario) -> Result<Arc<Self>, ScenarioError> {
        scenario.validate()?;
        let state = State {
            used: vec![false; scenario.steps.len()],
            ..State::default()
        };
        Ok(Arc::new(Self {
            scenario,
            prices: PriceCatalog::artificial(),
            state: Mutex::new(state),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps requests, with their headers and bodies, in memory from now on.
    /// For tests; off by default.
    pub fn record_requests(&self) {
        self.state().requests.get_or_insert_default();
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state().requests.iter().flatten().cloned().collect()
    }

    /// Every dispatch attempted, expected or not.
    pub fn sends(&self) -> u64 {
        self.state().sends
    }

    pub fn events(&self) -> Vec<MockEvent> {
        self.state().events.iter().copied().collect()
    }

    pub fn records(&self) -> Vec<DispatchRecord> {
        self.state().records.iter().copied().collect()
    }

    /// Fails on a refused dispatch, even if the caller swallowed the error,
    /// and on a required step that never ran.
    pub fn check_finished(&self) -> Result<(), ScriptError> {
        let state = self.state();
        if let Some(violation) = state.violations.front() {
            return Err(violation.clone());
        }
        let mut steps = self.scenario.steps.iter().zip(&state.used);
        match steps.find(|(step, used)| step.required && !**used) {
            Some((step, _)) => Err(self.error(Some(&step.id), ScriptErrorKind::Unused)),
            None => Ok(()),
        }
    }

    fn error(&self, step: Option<&str>, kind: ScriptErrorKind) -> ScriptError {
        ScriptError {
            case: self.scenario.name.clone(),
            step: step.map(str::to_owned),
            kind,
        }
    }

    /// Consumes the step that expects this request. It counts as sent even if
    /// the returned exchange is dropped at once.
    pub fn dispatch(
        self: &Arc<Self>,
        clock: Arc<dyn Clock>,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Result<Exchange, ScriptError> {
        self.dispatch_with_headers(clock, method, path, &[], body)
    }

    /// [`Script::dispatch`], also keeping `headers` if requests are recorded.
    pub(crate) fn dispatch_with_headers(
        self: &Arc<Self>,
        clock: Arc<dyn Clock>,
        method: &str,
        path: &str,
        headers: &[(&str, &[u8])],
        body: &[u8],
    ) -> Result<Exchange, ScriptError> {
        let steps = &self.scenario.steps;
        let mut state = self.state();
        state.sends += 1;
        if let Some(requests) = &mut state.requests {
            let request = RecordedRequest {
                method: method.into(),
                path: path.into(),
                headers: headers
                    .iter()
                    .map(|(name, value)| ((*name).into(), value.to_vec()))
                    .collect(),
                body: body.to_vec(),
            };
            push(requests, request);
        }

        let mut index = state.cursor;
        if self.scenario.repeat && index == steps.len() {
            index = 0;
        }
        // Skipping optional steps may go round a repeating scenario once.
        let mut wrapped = !self.scenario.repeat || index == 0;
        let failure = loop {
            let Some(step) = steps.get(index) else {
                if !std::mem::replace(&mut wrapped, true) {
                    index = 0;
                    continue;
                }
                let last = steps.last().map(|step| step.id.as_str());
                break Some(self.error(last, ScriptErrorKind::UnexpectedCall));
            };
            if step.matches(method, path, body) {
                break None;
            }
            if step.required {
                break Some(self.error(Some(&step.id), ScriptErrorKind::Mismatch));
            }
            index += 1;
        };
        if let Some(error) = failure {
            let expected = (index < steps.len()).then_some(index);
            push(
                &mut state.events,
                MockEvent {
                    step: expected,
                    kind: MockEventKind::Rejected,
                },
            );
            push(&mut state.violations, error.clone());
            return Err(error);
        }

        let step = &steps[index];
        state.cursor = index + 1;
        state.used[index] = true;
        let send = state.sends;
        let record = DispatchRecord {
            send,
            step: index,
            state: DispatchState::Open,
            possible_charge: step.possible_charge,
            usage: Usage::default(),
            charge: if step.possible_charge {
                Measure::Unknown
            } else {
                Measure::Absent
            },
        };
        push(&mut state.records, record);
        push(
            &mut state.events,
            MockEvent {
                step: Some(index),
                kind: MockEventKind::Dispatched,
            },
        );
        drop(state);

        Ok(Exchange {
            model: model(body),
            deadline: deadline(&*clock, step.delay_ms),
            script: self.clone(),
            clock,
            step: index,
            send,
            position: Position::Head,
        })
    }
}

impl Step {
    fn matches(&self, method: &str, path: &str, body: &[u8]) -> bool {
        self.method == method
            && self.path == path
            && match &self.body {
                None => true,
                Some(BodyMatch::Exact(text)) => text.as_bytes() == body,
                Some(BodyMatch::Json(expected)) => {
                    serde_json::from_slice::<serde_json::Value>(body)
                        .is_ok_and(|actual| actual == *expected)
                }
            }
    }
}

fn model(body: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Model {
        model: String,
    }
    serde_json::from_slice::<Model>(body).ok().map(|m| m.model)
}

/// `None` when there is nothing to wait for. A clock that cannot be read is
/// reported by the wait itself.
fn deadline(clock: &dyn Clock, delay_ms: i64) -> Option<Duration> {
    let delay = Duration::from_millis(u64::try_from(delay_ms).unwrap_or(0));
    if delay.is_zero() {
        return None;
    }
    let now = clock.now().map_or(Duration::ZERO, |now| now.monotonic);
    Some(now.saturating_add(delay))
}

/// Status line of a scripted response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Deterministic: case, step number and send number.
    pub request_id: String,
}

/// Why an exchange stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Broken {
    /// The connection closed before any response.
    Lost,
    /// The connection closed inside the response body.
    Disconnected,
    Clock,
}

#[derive(Clone, Copy)]
enum Position {
    Head,
    Chunk(usize),
    Completed,
    Broken(Broken),
}

/// The response to one dispatch, pulled a piece at a time. Every wait goes
/// through the clock. Dropping it early records a cancellation.
pub struct Exchange {
    script: Arc<Script>,
    clock: Arc<dyn Clock>,
    step: usize,
    send: u64,
    model: Option<String>,
    position: Position,
    /// When the next piece is due. Kept so a cancelled wait can resume.
    deadline: Option<Duration>,
}

impl Exchange {
    fn step(&self) -> &Step {
        &self.script.scenario.steps[self.step]
    }

    async fn wait(&mut self) -> Result<(), Broken> {
        if let Some(deadline) = self.deadline {
            let waited = self.clock.sleep_until(deadline).await;
            waited.map_err(|_| Broken::Clock)?;
            self.deadline = None;
        }
        Ok(())
    }

    fn event(&self, kind: MockEventKind) {
        push(
            &mut self.script.state().events,
            MockEvent {
                step: Some(self.step),
                kind,
            },
        );
    }

    fn end(&mut self, state: DispatchState) {
        let step = self.step();
        let completed = state == DispatchState::Completed;
        let usage = if completed {
            step.usage
        } else {
            Usage::default()
        };
        let charge = if !step.possible_charge {
            Measure::Absent
        } else if completed {
            let model = self.model.as_deref().unwrap_or_default();
            self.script.prices.charge(model, &usage)
        } else {
            Measure::Unknown
        };
        let mut shared = self.script.state();
        if let Some(record) = shared.records.iter_mut().find(|r| r.send == self.send) {
            (record.state, record.usage, record.charge) = (state, usage, charge);
        }
        let kind = match state {
            DispatchState::Completed => MockEventKind::Completed,
            DispatchState::Disconnected | DispatchState::Lost => MockEventKind::Disconnected,
            DispatchState::Cancelled => MockEventKind::Cancelled,
            DispatchState::Open => return,
        };
        push(
            &mut shared.events,
            MockEvent {
                step: Some(self.step),
                kind,
            },
        );
    }

    /// Waits for the status line. Call once, before the chunks.
    pub async fn head(&mut self) -> Result<Head, Broken> {
        if let Position::Broken(broken) = self.position {
            return Err(broken);
        }
        self.wait().await?;
        match self.step().fault {
            Some(Fault::Stall) => {
                // A wait the clock can see, so a test can tell it is released.
                let waited = self.clock.sleep_until(Duration::MAX).await;
                waited.map_err(|_| Broken::Clock)?;
                std::future::pending::<()>().await;
            }
            Some(Fault::ConnectionLoss) => {
                self.position = Position::Broken(Broken::Lost);
                self.end(DispatchState::Lost);
                return Err(Broken::Lost);
            }
            None => {}
        }
        let response = self.step().response.as_ref().ok_or(Broken::Lost)?;
        let head = Head {
            status: response.status,
            headers: response.headers.clone().into_iter().collect(),
            request_id: format!(
                "req_{}_{}_{}",
                self.script.scenario.name, self.step, self.send
            ),
        };
        self.event(MockEventKind::Head {
            status: head.status,
        });
        self.advance(0);
        Ok(head)
    }

    /// Moves to chunk `index`, finishing if there is nothing left to do.
    fn advance(&mut self, index: usize) {
        let Some(response) = &self.step().response else {
            return;
        };
        let next = response.chunks.get(index).map(|chunk| chunk.delay_ms);
        let disconnects = response.disconnect_at.is_some();
        self.position = Position::Chunk(index);
        self.deadline = next.and_then(|delay| deadline(&*self.clock, delay));
        if next.is_none() && !disconnects {
            self.position = Position::Completed;
            self.end(DispatchState::Completed);
        }
    }

    /// The next body chunk, or `None` after a complete response. Call after
    /// [`Exchange::head`].
    pub async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, Broken> {
        let index = match self.position {
            Position::Chunk(index) => index,
            Position::Completed => return Ok(None),
            Position::Broken(broken) => return Err(broken),
            Position::Head => return Err(Broken::Lost),
        };
        let response = self.step().response.as_ref().ok_or(Broken::Lost)?;
        let cut = response.disconnect_at == Some(index);
        if cut || index >= response.chunks.len() {
            self.position = Position::Broken(Broken::Disconnected);
            self.end(DispatchState::Disconnected);
            return Err(Broken::Disconnected);
        }
        self.wait().await?;
        let response = self.step().response.as_ref().ok_or(Broken::Lost)?;
        let bytes = response.chunks[index].bytes().ok_or(Broken::Lost)?;
        self.event(MockEventKind::Chunk {
            index,
            len: bytes.len(),
        });
        self.advance(index + 1);
        Ok(Some(bytes))
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        if matches!(self.position, Position::Head | Position::Chunk(_)) {
            self.end(DispatchState::Cancelled);
        }
    }
}
