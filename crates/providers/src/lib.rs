//! Approved provider destinations and the one place a request leaves ZipThink.
//!
//! [`Transport::send_once`] checks the destination, model, data class and policy,
//! then reads the credential, then sends the native bytes at most once. It never
//! retries, follows a redirect or uses a proxy.

pub mod anthropic;
mod credentials;
pub mod local;
pub mod openai;
mod sse;
mod transport;

pub use credentials::{Ask, ConnectionId, Destination, Refusal, SecretLookup, environment_lookup};
pub use reqwest::header;
pub use tokio_util::sync::CancellationToken;
pub use transport::{SendRequest, Transport, UpstreamResponse};
