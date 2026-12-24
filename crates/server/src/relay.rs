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
use zipthink_core::{Clock, ErrorCode};
use zipthink_providers::anthropic::stream::{Event, Observer};
use zipthink_runtime::{Attempt, RunBudget};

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
    /// The partial `usage` of `message_start`.
    pub start: Option<Vec<u8>>,
    /// The latest cumulative `usage` of a `message_delta`.
    pub delta: Option<Vec<u8>>,
    /// When the first content arrived, in UTC milliseconds.
    pub first_useful: Option<u64>,
    /// The chunk with the terminal event was handed to the client's body.
    pub answered: bool,
}

/// Reads the attempt to its end, or until the client leaves. Each chunk is
/// passed on unchanged; the observer only sees it.
pub(crate) async fn pump(
    attempt: &mut Attempt,
    budget: &RunBudget,
    observer: &mut Observer,
    sender: &mut Sender,
    clock: &dyn Clock,
) -> Relayed {
    let mut relayed = Relayed {
        ended: Ended::Eof,
        start: None,
        delta: None,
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
        for event in observer.observe_chunk(&chunk) {
            if event.is_useful() && relayed.first_useful.is_none() {
                relayed.first_useful = clock.now().ok().map(|now| now.unix_ms);
            }
            match event {
                Event::MessageStart { usage } => relayed.start = usage,
                Event::MessageDelta { usage: Some(usage) } => relayed.delta = Some(usage),
                _ => {}
            }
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
