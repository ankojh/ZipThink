//! The loopback listener, the shared shutdown signal and the system clock.

use std::{
    io,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, watch},
    task::JoinSet,
};
use zipthink_core::{BoxFuture, Clock, ClockError, Moment};

/// Connections served at once; more wait to be accepted.
const MAX_CONNECTIONS: usize = 128;

/// A one-way stop signal. Clones share it.
#[derive(Clone)]
pub struct Shutdown(Arc<watch::Sender<bool>>);

impl Default for Shutdown {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }
}

impl Shutdown {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trigger(&self) {
        self.0.send_replace(true);
    }

    pub fn is_triggered(&self) -> bool {
        *self.0.borrow()
    }

    /// Completes once [`Self::trigger`] has been called.
    pub async fn triggered(&self) {
        // This clone keeps the sender alive, so the wait cannot fail.
        let _ = self.0.subscribe().wait_for(|stop| *stop).await;
    }
}

/// A bound socket that is known to be on loopback.
pub struct Listener {
    socket: TcpListener,
    addr: SocketAddr,
}

/// Binds `addr`; port 0 picks a free port. Anything but a loopback address is
/// refused before a socket exists. Needs a Tokio runtime.
pub async fn bind(addr: SocketAddr) -> io::Result<Listener> {
    if !addr.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the gateway binds loopback only",
        ));
    }
    let socket = TcpListener::bind(addr).await?;
    let addr = socket.local_addr()?;
    Ok(Listener { socket, addr })
}

impl Listener {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Accepts until `shutdown`, closes the socket, then waits at most `drain`
    /// for requests in flight.
    pub(crate) async fn serve(self, router: Router, shutdown: Shutdown, drain: Duration) {
        let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let mut connections = JoinSet::new();
        loop {
            let accept = async {
                let slot = slots.clone().acquire_owned().await;
                (slot, self.socket.accept().await)
            };
            let (slot, accepted) = tokio::select! {
                _ = shutdown.triggered() => break,
                next = accept => next,
            };
            while connections.try_join_next().is_some() {}
            let Ok((stream, _)) = accepted else {
                // Out of descriptors, for example: do not spin.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            let connection = serve_connection(stream, router.clone(), shutdown.clone());
            connections.spawn(async move {
                connection.await;
                drop(slot);
            });
        }
        drop(self.socket);
        let finished = async { while connections.join_next().await.is_some() {} };
        if tokio::time::timeout(drain, finished).await.is_err() {
            connections.shutdown().await;
        }
    }
}

async fn serve_connection(stream: TcpStream, router: Router, shutdown: Shutdown) {
    // The timer bounds how long a client may take to send its headers.
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router));
    let mut connection = std::pin::pin!(connection);
    // A transport error ends only this connection and is not logged: it can
    // quote what the client sent.
    tokio::select! {
        _ = connection.as_mut() => {}
        _ = shutdown.triggered() => {
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        }
    }
}

/// The operating system's clocks. `sleep_until` needs a Tokio runtime.
pub struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Result<Moment, ClockError> {
        let wall = SystemTime::now().duration_since(UNIX_EPOCH);
        let unix_ms = wall.ok().and_then(|d| u64::try_from(d.as_millis()).ok());
        Ok(Moment {
            unix_ms: unix_ms.ok_or(ClockError)?,
            monotonic: self.0.elapsed(),
        })
    }

    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'_, Result<(), ClockError>> {
        let wait = deadline.saturating_sub(self.0.elapsed());
        Box::pin(async move {
            tokio::time::sleep(wait).await;
            Ok(())
        })
    }
}
