//! A large request body that goes out in pieces, so the transport sees an upload that moves.
//!
//! The read timeout of reqwest starts with the request, not after its body: a message with a
//! large attachment on a slow line would always end there. [`within`] starts the time again with
//! each piece that the connection takes.

use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http_body::{Frame, SizeHint};
use reqwest::{Body, Request};
use tokio::time::{Instant, timeout_at};

/// A slow line takes one piece well within the timeout.
const PIECE: usize = 64 << 10;

/// When the last piece went out, or the request started.
#[derive(Clone)]
pub(crate) struct Moved(Arc<Mutex<Instant>>);

impl Moved {
    fn now() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    fn at(&self) -> Instant {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn again(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }
}

struct Pieces {
    body: Body,
    rest: Bytes,
    moved: Moved,
}

/// Makes the body of `req` go out in pieces, when it has more than one.
pub(crate) fn in_pieces(req: &mut Request) -> Moved {
    let moved = Moved::now();
    let slot = req.body_mut();
    if let Some(body) = slot.take_if(|b| b.as_bytes().is_some_and(|b| b.len() > PIECE)) {
        *slot = Some(Body::wrap(Pieces {
            body,
            rest: Bytes::new(),
            moved: moved.clone(),
        }));
    }
    moved
}

/// The result of `work`, or `None` when nothing moved for `limit`.
pub(crate) async fn within<T>(
    limit: Duration,
    moved: &Moved,
    work: impl Future<Output = T>,
) -> Option<T> {
    let mut work = pin!(work);
    loop {
        let end = moved.at() + limit;
        match timeout_at(end, &mut work).await {
            Ok(done) => return Some(done),
            Err(_) if moved.at() + limit > end => {}
            Err(_) => return None,
        }
    }
}

impl http_body::Body for Pieces {
    type Data = Bytes;
    type Error = reqwest::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, reqwest::Error>>> {
        if self.rest.is_empty() {
            match ready!(Pin::new(&mut self.body).poll_frame(cx)) {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) => self.rest = data,
                    Err(other) => return Poll::Ready(Some(Ok(other))),
                },
                end => return Poll::Ready(end),
            }
        }
        let size = self.rest.len().min(PIECE);
        let piece = self.rest.split_to(size);
        self.moved.again();
        Poll::Ready(Some(Ok(Frame::data(piece))))
    }

    fn is_end_stream(&self) -> bool {
        self.rest.is_empty() && self.body.is_end_stream()
    }

    /// Exact, so the request still says its `Content-Length`.
    fn size_hint(&self) -> SizeHint {
        let rest = self.rest.len() as u64;
        match self.body.size_hint().exact() {
            Some(body) => SizeHint::with_exact(body + rest),
            None => SizeHint::default(),
        }
    }
}
