//! The engine's reply body as an HTTP body.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use axum::body::{Body, Bytes};
use hyper::body::Frame;

struct Relay(zipthink_engine::Body);

/// A whole body keeps its length. A cut stream ends in an error on the wire.
pub(crate) fn body(body: zipthink_engine::Body) -> Body {
    match body.into_whole() {
        Ok(bytes) => Body::from(bytes),
        Err(arriving) => Body::new(Relay(arriving)),
    }
}

impl hyper::body::Body for Relay {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        self.0.poll_chunk(cx).map(|next| {
            next.map(|chunk| {
                chunk
                    .map(Frame::data)
                    .map_err(|_| io::ErrorKind::ConnectionAborted.into())
            })
        })
    }
}
