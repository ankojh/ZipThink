//! A streamed body from the provider to the client: the original chunks,
//! through a bounded channel, with a copy parsed on the side.

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use axum::body::{Body, Bytes};
use hyper::body::Frame;
use tokio::sync::mpsc;
use zipthink_core::{BoxFuture, Clock, ErrorCode};
use zipthink_providers::openai::responses::Kept;
use zipthink_runtime::{Attempt, RunBudget};

use crate::dialect::Observe;

/// Chunks read from the provider that the client has not taken yet. When it is
/// full, nothing more is read.
const QUEUED_CHUNKS: usize = 4;

/// The writing side of a response body. Dropped without [`Relayed`] having
/// reached the provider's end, the body ends in an error, so a cut answer is
/// not mistaken for a whole one.
pub(crate) struct Sender {
    chunks: mpsc::Sender<Bytes>,
    ended: Arc<AtomicBool>,
}

struct Relay {
    chunks: mpsc::Receiver<Bytes>,
    ended: Arc<AtomicBool>,
    failed: bool,
}

/// Dropping the body, as a client disconnect does, is seen by [`pump`] at once.
pub(crate) fn channel() -> (Sender, Body) {
    let (send, receive) = mpsc::channel(QUEUED_CHUNKS);
    let ended = Arc::new(AtomicBool::new(false));
    let body = Relay {
        chunks: receive,
        ended: ended.clone(),
        failed: false,
    };
    let sender = Sender {
        chunks: send,
        ended,
    };
    (sender, Body::new(body))
}

impl hyper::body::Body for Relay {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        match self.chunks.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            Poll::Ready(None) if self.failed || self.ended.load(Ordering::Acquire) => {
                Poll::Ready(None)
            }
            Poll::Ready(None) => {
                self.failed = true;
                // The cause is in the run's events, not on the wire.
                Poll::Ready(Some(Err(io::ErrorKind::ConnectionAborted.into())))
            }
        }
    }
}

/// Why reading stopped.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Ended {
    /// The provider ended its body.
    Eof,
    ClientGone,
    /// A lost connection, the deadline or cancellation.
    Failed(ErrorCode),
}

/// What a relayed stream showed.
pub(crate) struct Relayed {
    pub ended: Ended,
    /// When the first content arrived, in UTC milliseconds.
    pub first_useful: Option<u64>,
    /// The chunk with the terminal event was handed to the client's body.
    pub answered: bool,
}

/// Reads the attempt to its end, or until the client leaves. Each chunk is
/// passed on unchanged; the observer only sees it. What a later turn may
/// continue is handed to `keep` before the client can see the response ended.
pub(crate) async fn pump(
    attempt: &mut Attempt,
    budget: &RunBudget,
    observer: &mut dyn Observe,
    sender: &mut Sender,
    clock: &dyn Clock,
    keep: &(dyn Fn(Kept) -> BoxFuture<'static, ()> + Send + Sync),
) -> Relayed {
    let mut relayed = Relayed {
        ended: Ended::Eof,
        first_useful: None,
        answered: false,
    };
    relayed.ended = loop {
        // Watched together, so that a silent provider does not hide that the
        // client left.
        let chunk = tokio::select! {
            biased;
            () = sender.chunks.closed() => break Ended::ClientGone,
            chunk = attempt.chunk() => chunk,
        };
        let chunk = match chunk {
            Ok(Some(chunk)) => chunk,
            Ok(None) => {
                sender.ended.store(true, Ordering::Release);
                break Ended::Eof;
            }
            Err(error) => break Ended::Failed(error.safe().code),
        };
        if observer.read(&chunk) && relayed.first_useful.is_none() {
            relayed.first_useful = clock.now().ok().map(|now| now.unix_ms);
        }
        if let Some(kept) = observer.take_kept() {
            keep(kept).await;
        }
        // A client that stops reading is still bound by the deadline.
        match budget.wait(sender.chunks.send(chunk)).await {
            Ok(Ok(())) => relayed.answered = observer.is_complete(),
            Ok(Err(_)) => break Ended::ClientGone,
            Err(error) => break Ended::Failed(error.safe().code),
        }
    };
    relayed
}
