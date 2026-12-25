//! Live events from an acknowledged subscription. Each reader starts at its own
//! subscription point. There is no snapshot or replay across readers or connections.

use std::{
    fmt,
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll},
};

use futures_util::{
    Stream, StreamExt,
    stream::{self, BoxStream},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;

use crate::{Error, Result};

/// What changed in the collection.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    /// A record appeared.
    Added,
    /// A record changed.
    Changed,
    /// A record disappeared.
    Removed,
    /// The kind as sent by a release with a new event kind.
    #[serde(untagged)]
    Other(String),
}

/// An untyped event. Debug formatting omits the payload.
#[derive(Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct Event {
    /// Change reported by the source.
    #[serde(alias = "msg")]
    pub kind: EventKind,
    /// Exact collection name supplied by the source.
    pub collection: String,
    /// Record identifier, if supplied.
    #[serde(
        default,
        deserialize_with = "present_json",
        skip_serializing_if = "Option::is_none"
    )]
    pub id: Option<Value>,
    /// Record data, if supplied.
    #[serde(
        default,
        deserialize_with = "present_json",
        skip_serializing_if = "Option::is_none"
    )]
    pub fields: Option<Value>,
    /// Additional JSON supplied by the source.
    #[serde(
        default,
        deserialize_with = "present_json",
        skip_serializing_if = "Option::is_none"
    )]
    pub extra: Option<Value>,
}

// A missing member and an explicit JSON null are different wire values.
fn present_json<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(decoder).map(Some)
}

impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event").finish_non_exhaustive()
    }
}

/// One item from a subscription's bounded buffer.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Delivery<E = Event> {
    /// An event received from the server.
    Event(E),
    /// Number of oldest events dropped for this reader since its last delivery.
    Missed(u64),
    /// Original JSON for an event a typed subscription could not decode.
    Undecoded(Event),
}

/// A stream of deliveries for one event name.
///
/// Each reader buffers up to 64 events. A reader that falls further behind loses the
/// oldest events and receives [`Delivery::Missed`]. An error is the final item.
/// Dropping the last reader for a name unsubscribes, and reconnecting never
/// restarts a stream.
#[must_use = "dropping the last reader for an event name unsubscribes"]
#[non_exhaustive]
pub struct Subscription<E = Event> {
    items: BoxStream<'static, Result<Delivery<E>>>,
    // Fields drop in declaration order. Release only after the receiver is gone.
    _release: Release,
}

struct Release(Box<dyn Fn() + Send + Sync>);

impl Drop for Release {
    fn drop(&mut self) {
        (self.0)();
    }
}

impl<E> Subscription<E> {
    /// Waits for the next delivery, or returns `None` after a terminal error.
    ///
    /// # Errors
    /// Yields [`Error::SubscriptionEnded`] when `TrueNAS` ends the event source, or
    /// [`Error::ConnectionLost`] when the connection ends for any reason, including
    /// [`Client::close`](crate::Client::close).
    ///
    /// # Cancel safety
    /// This method is cancel safe. No delivery is lost if the future is dropped.
    pub async fn next(&mut self) -> Option<Result<Delivery<E>>> {
        self.items.next().await
    }
}

impl<E> Stream for Subscription<E> {
    type Item = Result<Delivery<E>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.items.as_mut().poll_next(cx)
    }
}

pub(crate) const CAPACITY: usize = 64;

pub(crate) struct Publisher {
    pub(crate) events: broadcast::Sender<Arc<Event>>,
    ended: Arc<OnceLock<String>>,
}

impl Publisher {
    pub(crate) fn new(release: impl Fn() + Send + Sync + 'static) -> (Self, Subscription) {
        let (events, reader) = broadcast::channel(CAPACITY);
        let ended = Arc::new(OnceLock::new());
        let deliveries = stream::unfold(reader, |mut reader| async move {
            let delivery = match reader.recv().await {
                Ok(event) => Delivery::Event(Arc::unwrap_or_clone(event)),
                Err(broadcast::error::RecvError::Lagged(n)) => Delivery::Missed(n),
                Err(broadcast::error::RecvError::Closed) => return None,
            };
            Some((Ok(delivery), reader))
        });
        let reason = Arc::clone(&ended);
        let terminal = stream::once(async move {
            Err(reason
                .get()
                .map_or(Error::ConnectionLost { job: None }, |name: &String| {
                    Error::SubscriptionEnded { name: name.clone() }
                }))
        });
        (
            Self { events, ended },
            Subscription {
                items: deliveries.chain(terminal).boxed(),
                _release: Release(Box::new(release)),
            },
        )
    }

    pub(crate) fn end(&self, name: &str) {
        let _first_reason = self.ended.set(name.to_owned());
    }
}
