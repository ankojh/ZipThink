//! Keeps the offline suite on this machine.

use std::{fmt, net::SocketAddr};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, body::Incoming, client::conn::http1};
use hyper_util::rt::TokioIo;
use tokio::{net::TcpStream, task::JoinHandle};

/// The target is not a loopback address. It is not repeated here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonLocalTarget;

impl fmt::Display for NonLocalTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("offline tests reach loopback only")
    }
}

impl std::error::Error for NonLocalTarget {}

/// Accepts a loopback `ip:port` or `localhost:port`. No name is resolved.
pub fn loopback_addr(target: &str) -> Result<SocketAddr, NonLocalTarget> {
    let target = match target.strip_prefix("localhost:") {
        Some(port) => format!("127.0.0.1:{port}"),
        None => target.to_owned(),
    };
    let addr: SocketAddr = target.parse().map_err(|_| NonLocalTarget)?;
    if addr.ip().is_loopback() {
        Ok(addr)
    } else {
        Err(NonLocalTarget)
    }
}

/// Why a loopback request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientError {
    NonLocal,
    /// The connection failed or closed early.
    Connection,
}

/// One response being read from a loopback server. Dropping it disconnects.
pub struct LoopbackClient {
    status: u16,
    headers: hyper::HeaderMap,
    body: Incoming,
    connection: JoinHandle<()>,
}

impl LoopbackClient {
    /// Sends one request. A non-loopback target is refused before connecting.
    pub async fn send(
        target: &str,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Result<Self, ClientError> {
        Self::send_with(target, method, path, &[], body).await
    }

    /// [`send`](Self::send) with extra headers. A `host` header replaces the
    /// default one.
    pub async fn send_with(
        target: &str,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Self, ClientError> {
        let addr = loopback_addr(target).map_err(|_| ClientError::NonLocal)?;
        let failed = |_| ClientError::Connection;
        let stream = TcpStream::connect(addr)
            .await
            .map_err(|_| ClientError::Connection)?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(failed)?;
        let connection = tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut request = Request::builder().method(method).uri(path);
        if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("host")) {
            request = request.header("host", addr.to_string());
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = request
            .body(Full::new(Bytes::copy_from_slice(body)))
            .map_err(|_| ClientError::Connection)?;
        let response = sender.send_request(request).await.map_err(failed)?;
        let (parts, body) = response.into_parts();
        Ok(Self {
            status: parts.status.as_u16(),
            headers: parts.headers,
            body,
            connection,
        })
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    /// The next chunk as it arrives, or `None` at a proper end of body.
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>, ClientError> {
        while let Some(frame) = self.body.frame().await {
            let frame = frame.map_err(|_| ClientError::Connection)?;
            if let Ok(data) = frame.into_data() {
                return Ok(Some(data.to_vec()));
            }
        }
        Ok(None)
    }
}

impl Drop for LoopbackClient {
    fn drop(&mut self) {
        self.connection.abort();
    }
}
