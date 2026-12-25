//! A streamed body from the provider to the caller: the original chunks,
//! through a bounded channel, with a copy parsed on the side.

use std::{
    fmt,
    future::poll_fn,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use http::HeaderMap;
use tokio::sync::mpsc;
use zipthink_core::{BoxFuture, Clock, ErrorCode, RunId};
use zipthink_providers::openai::responses::Kept;
use zipthink_runtime::{Attempt, RunBudget};

use crate::dialect::Observe;

/// Chunks read from the provider that the caller has not taken yet. When it is
/// full, nothing more is read.
const QUEUED_CHUNKS: usize = 4;

/// The provider's status, allowed headers and body.
pub struct Reply {
    /// The run that this answers.
    pub run: RunId,
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Body,
}

impl Reply {
    pub(crate) fn new(run: RunId, status: u16, headers: HeaderMap, body: Body) -> Self {
        Self {
            run,
            status,
            headers,
            body,
        }
    }
}

impl fmt::Debug for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Reply({}, <content redacted>)", self.status)
    }
}

/// The body of a [`Reply`]: whole, or arriving. Dropping an arriving one stops
/// the provider call.
pub struct Body(Inner);

enum Inner {
    Whole(Option<Bytes>),
    Relay {
        chunks: mpsc::Receiver<Bytes>,
        ended: Arc<AtomicBool>,
        failed: bool,
    },
}

/// The answer ended before the provider ended it. The cause is in the run's
/// events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut;

impl From<Bytes> for Body {
    /// A body that is whole.
    fn from(bytes: Bytes) -> Self {
        Self::whole(bytes)
    }
}

impl Body {
    pub(crate) fn whole(bytes: Bytes) -> Self {
        Self(Inner::Whole(Some(bytes)))
    }

    /// The bytes, if the body is whole already.
    pub fn into_whole(self) -> Result<Bytes, Self> {
        match self.0 {
            Inner::Whole(bytes) => Ok(bytes.unwrap_or_default()),
            relay => Err(Self(relay)),
        }
    }

    /// The next chunk. A cut answer ends with [`Cut`], once, so that it is not
    /// mistaken for a whole one.
    pub fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Cut>>> {
        let Inner::Relay {
            chunks,
            ended,
            failed,
        } = &mut self.0
        else {
            let Inner::Whole(bytes) = &mut self.0 else {
                return Poll::Ready(None);
            };
            return Poll::Ready(bytes.take().filter(|b| !b.is_empty()).map(Ok));
        };
        match chunks.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(chunk))),
            Poll::Ready(None) if *failed || ended.load(Ordering::Acquire) => Poll::Ready(None),
            Poll::Ready(None) => {
                *failed = true;
                Poll::Ready(Some(Err(Cut)))
            }
        }
    }

    pub async fn chunk(&mut self) -> Option<Result<Bytes, Cut>> {
        poll_fn(|cx| self.poll_chunk(cx)).await
    }
}

/// The writing side of a response body. Dropped without [`Relayed`] having
/// reached the provider's end, the body ends in [`Cut`].
pub(crate) struct Sender {
    chunks: mpsc::Sender<Bytes>,
    ended: Arc<AtomicBool>,
}

/// Dropping the body, as a client disconnect does, is seen by [`pump`] at once.
pub(crate) fn channel() -> (Sender, Body) {
    let (send, receive) = mpsc::channel(QUEUED_CHUNKS);
    let ended = Arc::new(AtomicBool::new(false));
    let body = Body(Inner::Relay {
        chunks: receive,
        ended: ended.clone(),
        failed: false,
    });
    let sender = Sender {
        chunks: send,
        ended,
    };
    (sender, body)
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
