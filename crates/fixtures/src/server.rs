//! The loopback HTTP form of the mock, with real chunks and disconnects.

use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use bytes::Bytes;
use http_body_util::{BodyExt, Limited, combinators::UnsyncBoxBody};
use hyper::{
    Request, StatusCode,
    body::{Body, Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
};
use zipthink_core::{BoxFuture, Clock};

use crate::script::{Broken, Exchange, Script};

/// Largest request body the mock accepts.
pub const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

/// A running mock server. Dropping it closes the listener and its connections.
pub struct MockServer {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl MockServer {
    /// Binds `addr`, which must be loopback; port 0 picks a free port.
    /// Needs a Tokio runtime.
    pub async fn bind(
        script: Arc<Script>,
        clock: Arc<dyn Clock>,
        addr: SocketAddr,
    ) -> io::Result<Self> {
        if !addr.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the mock provider binds loopback only",
            ));
        }
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(accept(listener, script, clock));
        Ok(Self { addr, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn accept(listener: TcpListener, script: Arc<Script>, clock: Arc<dyn Clock>) {
    let mut connections = JoinSet::new();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            tokio::task::yield_now().await;
            continue;
        };
        while connections.try_join_next().is_some() {}
        let (script, clock) = (script.clone(), clock.clone());
        connections.spawn(async move {
            let service = service_fn(move |request| serve(request, script.clone(), clock.clone()));
            // A scripted loss ends the connection with an error, by design.
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

type Reply = hyper::Response<UnsyncBoxBody<Bytes, Lost>>;

/// Returned to hyper to make it drop the connection.
#[derive(Debug)]
struct Lost;

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("scripted connection loss")
    }
}

impl std::error::Error for Lost {}

fn plain(status: StatusCode, body: String) -> Reply {
    let body = http_body_util::Full::new(Bytes::from(body))
        .map_err(|never: Infallible| match never {})
        .boxed_unsync();
    let mut reply = hyper::Response::new(body);
    *reply.status_mut() = status;
    reply
}

async fn serve(
    request: Request<Incoming>,
    script: Arc<Script>,
    clock: Arc<dyn Clock>,
) -> Result<Reply, Lost> {
    let (parts, body) = request.into_parts();
    let Ok(body) = Limited::new(body, MAX_REQUEST_BYTES).collect().await else {
        return Ok(plain(StatusCode::PAYLOAD_TOO_LARGE, String::new()));
    };
    let body = body.to_bytes();
    let (method, path) = (parts.method.as_str(), parts.uri.path());
    let headers: Vec<_> = parts
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_bytes()))
        .collect();
    let dispatched = script.dispatch_with_headers(clock, method, path, &headers, &body);
    let mut exchange = match dispatched {
        Ok(exchange) => exchange,
        Err(error) => {
            let body = serde_json::json!({
                "case": error.case,
                "step": error.step,
                "error": error.kind.as_str(),
            });
            return Ok(plain(StatusCode::CONFLICT, body.to_string()));
        }
    };
    let head = exchange.head().await.map_err(|_| Lost)?;
    let mut reply = hyper::Response::builder()
        .status(head.status)
        .header("x-request-id", head.request_id);
    for (name, value) in head.headers {
        reply = reply.header(name, value);
    }
    let body = ChunkBody {
        next: Some(Box::pin(pull(exchange))),
        flush: false,
        failed: false,
    };
    reply.body(body.boxed_unsync()).map_err(|_| Lost)
}

type Pulled = (Exchange, Result<Option<Vec<u8>>, Broken>);

async fn pull(mut exchange: Exchange) -> Pulled {
    let chunk = exchange.next_chunk().await;
    (exchange, chunk)
}

/// One HTTP chunk per scripted chunk.
struct ChunkBody {
    next: Option<BoxFuture<'static, Pulled>>,
    /// Yield once so hyper writes what it has before the next piece or a cut.
    flush: bool,
    failed: bool,
}

impl Body for ChunkBody {
    type Data = Bytes;
    type Error = Lost;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Lost>>> {
        if self.flush {
            self.flush = false;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        if self.failed {
            return Poll::Ready(Some(Err(Lost)));
        }
        let Some(next) = self.next.as_mut() else {
            return Poll::Ready(None);
        };
        let Poll::Ready((exchange, chunk)) = next.as_mut().poll(cx) else {
            return Poll::Pending;
        };
        self.next = None;
        match chunk {
            Ok(Some(bytes)) => {
                self.next = Some(Box::pin(pull(exchange)));
                self.flush = true;
                Poll::Ready(Some(Ok(Frame::data(bytes.into()))))
            }
            Ok(None) => Poll::Ready(None),
            Err(_) => {
                self.failed = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }
    }
}
