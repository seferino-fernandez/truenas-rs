use std::{
    collections::{HashMap, hash_map::Entry},
    sync::Arc,
};

use serde_json::Value;
use tokio::sync::oneshot;

use super::Rpc;
use crate::{Event, Result, event::Publisher};

pub(super) enum ListenerKind {
    Reader(Publisher),
    Internal,
}

pub(super) struct Listener {
    kind: ListenerKind,
    ready: Option<oneshot::Sender<Result<()>>>,
}

impl Listener {
    pub(super) fn new(kind: ListenerKind, ready: oneshot::Sender<Result<()>>) -> Self {
        Self {
            kind,
            ready: Some(ready),
        }
    }

    fn acknowledge(&mut self, result: Result<()>) {
        if let Some(ready) = self.ready.take() {
            let _caller_gone = ready.send(result);
        }
    }

    fn present(&self) -> bool {
        match &self.kind {
            ListenerKind::Reader(publisher) => publisher.events.receiver_count() != 0,
            ListenerKind::Internal => true,
        }
    }
}

enum Phase {
    Starting,
    Active(String),
    // A dynamic source may end even before core.subscribe replies.
    EndedWhileStarting,
    Stopping,
}

struct Group {
    phase: Phase,
    listeners: Vec<Listener>,
    // New readers arriving during teardown wait for a fresh server subscription.
    waiting: Vec<Listener>,
}

impl Group {
    fn has_internal(&self) -> bool {
        self.listeners
            .iter()
            .any(|listener| matches!(listener.kind, ListenerKind::Internal))
    }

    fn add_listener(&mut self, listener: Listener) {
        if matches!(listener.kind, ListenerKind::Internal) && self.has_internal() {
            return;
        }
        self.listeners.push(listener);
    }
}

#[derive(Default)]
pub(super) struct Subscriptions(HashMap<String, Group>);

pub(super) enum Operation {
    Subscribe(String),
    Unsubscribe { name: String, id: String },
}

impl Operation {
    pub(super) fn request(self) -> (Rpc, Value) {
        let (kind, arg) = match self {
            Self::Subscribe(name) => (Rpc::Subscribe(name.clone()), name),
            Self::Unsubscribe { name, id } => (Rpc::Unsubscribe(name), id),
        };
        (kind, serde_json::json!([arg]))
    }
}

impl Subscriptions {
    pub(super) fn active_internal(&self, name: &str) -> bool {
        self.0
            .get(name)
            .is_some_and(|group| matches!(group.phase, Phase::Active(_)) && group.has_internal())
    }

    pub(super) fn join(&mut self, name: String, mut listener: Listener) -> Option<Operation> {
        match self.0.entry(name) {
            Entry::Vacant(entry) => {
                let op = Operation::Subscribe(entry.key().clone());
                entry.insert(Group {
                    phase: Phase::Starting,
                    listeners: vec![listener],
                    waiting: Vec::new(),
                });
                Some(op)
            }
            Entry::Occupied(mut entry) => {
                let group = entry.get_mut();
                match group.phase {
                    Phase::Active(_) => {
                        listener.acknowledge(Ok(()));
                        group.add_listener(listener);
                    }
                    Phase::Starting => group.listeners.push(listener),
                    Phase::EndedWhileStarting | Phase::Stopping => group.waiting.push(listener),
                }
                None
            }
        }
    }

    pub(super) fn wanted(&mut self, name: &str) -> bool {
        if self
            .0
            .get(name)
            .is_some_and(|group| group.listeners.iter().any(Listener::present))
        {
            return true;
        }
        self.0.remove(name);
        false
    }

    pub(super) fn release(&mut self, name: &str) -> Option<Operation> {
        let group = self.0.get_mut(name)?;
        group.listeners.retain(Listener::present);
        group.waiting.retain(Listener::present);
        if group.listeners.is_empty()
            && let Phase::Active(id) = &mut group.phase
        {
            let id = std::mem::take(id);
            group.phase = Phase::Stopping;
            return Some(Operation::Unsubscribe {
                name: name.to_owned(),
                id,
            });
        }
        None
    }

    pub(super) fn subscribed(&mut self, name: &str, id: Result<String>) -> Option<Operation> {
        let group = self.0.get_mut(name)?;

        for mut listener in std::mem::take(&mut group.listeners) {
            listener.acknowledge(id.as_ref().map(|_| ()).map_err(Clone::clone));
            group.add_listener(listener);
        }
        if matches!(group.phase, Phase::EndedWhileStarting) || id.is_err() {
            return self.retired(name);
        }
        group.phase = Phase::Active(id.ok()?);
        self.release(name)
    }

    pub(super) fn retired(&mut self, name: &str) -> Option<Operation> {
        let mut group = self.0.remove(name)?;
        group.waiting.retain(Listener::present);
        if group.waiting.is_empty() {
            return None;
        }
        self.0.insert(
            name.to_owned(),
            Group {
                phase: Phase::Starting,
                listeners: group.waiting,
                waiting: Vec::new(),
            },
        );
        Some(Operation::Subscribe(name.to_owned()))
    }

    pub(super) fn ended(&mut self, name: &str, redacted: &str) {
        let Some(group) = self.0.get_mut(name) else {
            return;
        };
        if matches!(group.phase, Phase::Stopping | Phase::EndedWhileStarting) {
            return;
        }
        for listener in &mut group.listeners {
            if let ListenerKind::Reader(publisher) = &listener.kind {
                publisher.end(redacted);
            } else {
                listener.acknowledge(Err(crate::Error::SubscriptionEnded {
                    name: redacted.to_owned(),
                }));
            }
        }
        if matches!(group.phase, Phase::Starting) {
            group.phase = Phase::EndedWhileStarting;
        } else {
            self.0.remove(name);
        }
    }

    pub(super) fn publish(&self, params: Value) {
        let Ok(event) = serde_json::from_value::<Event>(params) else {
            tracing::warn!("ignoring malformed collection_update");
            return;
        };
        let event = Arc::new(event);
        self.deliver(&event.collection, &event);
        if event.collection != "*" {
            self.deliver("*", &event);
        }
    }

    fn deliver(&self, name: &str, event: &Arc<Event>) {
        if let Some(group) = self.0.get(name)
            && matches!(group.phase, Phase::Starting | Phase::Active(_))
        {
            for listener in &group.listeners {
                if let ListenerKind::Reader(publisher) = &listener.kind {
                    let _reader_gone = publisher.events.send(Arc::clone(event));
                }
            }
        }
    }
}
