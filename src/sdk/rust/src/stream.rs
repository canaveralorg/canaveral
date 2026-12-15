use crate::Error;
use futures_util::{Stream, StreamExt};
use std::{
    fmt,
    pin::Pin,
    task::{Context, Poll},
};

/// Values that arrive over time. It is a [`Stream`], and [`EventStream::next`]
/// reads it without that trait. It works only while it is polled, so a slow
/// reader slows the sender instead of filling memory. The first error ends it,
/// and dropping it closes its connection.
pub struct EventStream<T>(Pin<Box<dyn Stream<Item = Result<T, Error>> + Send>>);

impl<T> EventStream<T> {
    pub(crate) fn new(stream: impl Stream<Item = Result<T, Error>> + Send + 'static) -> Self {
        Self(Box::pin(stream))
    }

    /// The next value, or `None` after the end. A dropped call loses nothing.
    pub async fn next(&mut self) -> Option<Result<T, Error>> {
        self.0.next().await
    }
}

impl<T> Stream for EventStream<T> {
    type Item = Result<T, Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.as_mut().poll_next(context)
    }
}

impl<T> fmt::Debug for EventStream<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("EventStream")
    }
}
