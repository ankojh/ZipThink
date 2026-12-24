//! The scripted mock provider. A [`Scenario`] lists the dispatches to expect
//! and what each one answers; a [`Script`] is one cursor over it, served in
//! process ([`MockProvider`]) or over loopback HTTP ([`MockServer`]).
//!
//! Safe for production binaries: it holds no test assertions and no fake clock,
//! it needs no key, and it keeps no request body unless asked to.

mod clock;
mod price;
mod provider;
mod scenario;
mod script;
mod server;

pub use clock::SystemClock;
pub use price::{PriceCatalog, Rates};
pub use provider::{MockProvider, protocol_path};
pub use scenario::{
    BodyMatch, Chunk, Fault, Response, SCENARIO_VERSION, Scenario, ScenarioError, Step,
};
pub use script::{
    Broken, DispatchRecord, DispatchState, Exchange, Head, MockEvent, MockEventKind,
    RecordedRequest, Script, ScriptError, ScriptErrorKind,
};
pub use server::{MAX_REQUEST_BYTES, MockServer};
