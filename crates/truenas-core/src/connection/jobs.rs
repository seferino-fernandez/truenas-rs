//! Job following on one connection. Once acknowledged, the internal listener
//! stays subscribed to `core.get_jobs` across local handle and reader drops.
//! `TrueNAS` does not replay missed events. Unsubscribing between jobs could lose
//! progress or the first event before a start returns its id.
//! A server-reported end requires a fresh acknowledgement. Closing the
//! connection ends the feed and reconnecting does not restore it.

use std::collections::{HashMap, hash_map::Entry};

use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use super::{Command, Frame, Reply, ReplyAction, Status, finish_call};
use crate::{
    Error, Interruption, JobId, Result,
    call::{ErrorTranslator, decode_json, decode_value},
    jobs::{COLLECTION, Report, Tracking, filter, query_row},
    secret::SecretScrubber,
};

pub(crate) enum JobRequest {
    Start {
        method: String,
        accepted: oneshot::Sender<JobId>,
        translate: Option<ErrorTranslator>,
    },
    Lookup(Box<Lookup>),
}

impl JobRequest {
    pub(crate) fn start(method: String, accepted: oneshot::Sender<JobId>) -> Self {
        Self::Start {
            method,
            accepted,
            translate: None,
        }
    }

    pub(crate) fn follow(id: JobId) -> Self {
        Self::lookup(id, crate::Resource::Job.missing(id))
    }

    fn lookup(id: JobId, missing: Error) -> Self {
        Self::Lookup(Box::new(Lookup {
            id,
            missing,
            event: None,
        }))
    }

    pub(super) fn with_error_translation(&mut self, translate: ErrorTranslator) {
        if let Self::Start {
            translate: slot, ..
        } = self
        {
            *slot = Some(translate);
        }
    }

    pub(super) fn method(&self) -> &str {
        match self {
            Self::Start { method, .. } => method,
            Self::Lookup(_) => COLLECTION,
        }
    }

    fn translate_error(&mut self, error: Error) -> Error {
        match self {
            Self::Start { translate, .. } => crate::call::translate_error(translate.take(), error),
            Self::Lookup(_) => error,
        }
    }
}

// Each lookup holds only events seen since it registered its interest. A second
// follow of a finished job must read the masked result even if a handle still
// remembers the original final event.
pub(crate) struct Lookup {
    id: JobId,
    missing: Error,
    event: Option<Result<Report>>,
}

impl Lookup {
    fn observe(&mut self, report: impl FnOnce() -> Result<Report>) {
        if self
            .event
            .as_ref()
            .is_none_or(|last| last.as_ref().is_ok_and(|r| !r.terminal()))
        {
            self.event = Some(report());
        }
    }

    fn reconcile(self, response: &Value, key: &SecretScrubber) -> Result<Report> {
        let row = query_row(self.id, response)?;
        if row.is_none() && matches!(self.missing, Error::NotFound { .. }) {
            return Err(self.missing);
        }
        let event = self.event.transpose()?;
        match (event, row) {
            (Some(event), _) if event.terminal() => Ok(event),
            (event, Some(row)) => {
                let snapshot = Report::read(row, key)?;
                if snapshot.terminal() {
                    Ok(snapshot)
                } else {
                    Ok(event.unwrap_or(snapshot))
                }
            }
            (event, None) => event.ok_or(self.missing),
        }
    }
}

// A pending start or a live handle. Cancellation wakes the driver even if the peer is silent.
pub(crate) struct JobInterest(pub(super) mpsc::UnboundedSender<Command>);

impl Drop for JobInterest {
    fn drop(&mut self) {
        let _driver_gone = self.0.send(Command::PruneJobs);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Tag(u64);

struct InFlight {
    request: JobRequest,
    reply: Reply<Tracking>,
    deadline: Option<Instant>,
    sent: bool,
}

impl InFlight {
    fn expired(&self) -> bool {
        self.reply.is_closed() || self.deadline.is_some_and(|end| Instant::now() >= end)
    }
}

#[derive(Default)]
pub(super) struct Jobs {
    // An early report that could not be read keeps its error for the start that asks for it.
    reports: HashMap<JobId, Result<watch::Sender<Report>>>,
    calls: HashMap<Tag, InFlight>,
}

impl Jobs {
    pub(super) fn register(
        &mut self,
        id: u64,
        request: JobRequest,
        reply: Reply<Tracking>,
        deadline: Option<Instant>,
    ) -> Tag {
        let tag = Tag(id);
        self.calls.insert(
            tag,
            InFlight {
                request,
                reply,
                deadline,
                sent: false,
            },
        );
        tag
    }

    pub(super) fn sent(&mut self, tag: Tag) {
        if let Some(call) = self.calls.get_mut(&tag) {
            call.sent = true;
        }
    }

    pub(super) fn expired(&mut self, tag: Tag) -> bool {
        match self.calls.entry(tag) {
            Entry::Occupied(entry) if entry.get().expired() => {
                entry.remove();
                true
            }
            Entry::Occupied(_) => false,
            Entry::Vacant(_) => true,
        }
    }

    pub(super) fn fail(&mut self, tag: Tag, error: Error) {
        if let Some(call) = self.calls.remove(&tag) {
            let _caller_gone = call.reply.send(Err(error));
        }
    }

    // A caller can enqueue a lookup with an acknowledgement obtained just before
    // the server ended the feed. While slots are full it still observes raw events,
    // including ones received via a wildcard before the replacement feed is ready.
    pub(super) fn has_pending(&self) -> bool {
        !self.calls.is_empty()
    }

    fn starting(&self) -> bool {
        self.calls.values().any(|call| {
            call.sent && matches!(call.request, JobRequest::Start { .. }) && !call.expired()
        })
    }

    /// Fails every start already sent. Unsent starts and lookups stay registered.
    pub(super) fn interrupt_starts(&mut self, error: &Error) {
        for (_, call) in self
            .calls
            .extract_if(|_, call| call.sent && matches!(call.request, JobRequest::Start { .. }))
        {
            let _caller_gone = call.reply.send(Err(error.clone()));
        }
    }

    pub(super) fn end_subscription(&mut self, name: &str) {
        for tx in self.reports.drain().filter_map(|(_, tx)| tx.ok()) {
            tx.send_if_modified(|report| report.end_subscription(name));
        }
        self.interrupt_starts(&Error::CallInterrupted {
            reason: Interruption::JobSubscriptionEnded,
        });
        for (_, call) in self.calls.drain() {
            let _caller_gone = call.reply.send(Err(Error::SubscriptionEnded {
                name: name.to_owned(),
            }));
        }
    }

    pub(super) fn publish(&mut self, params: &Value, key: &SecretScrubber) {
        if params.get("msg").and_then(Value::as_str) == Some("removed") {
            return;
        }
        let Some(id) = params.get("id").and_then(Value::as_u64).map(JobId::from) else {
            return;
        };
        let report = || {
            params
                .get("fields")
                .ok_or_else(|| Error::unexpected(COLLECTION, Some("fields")))
                .and_then(|fields| Report::read(fields, key))
        };
        let starting = self.starting();
        for call in self.calls.values_mut() {
            if !call.expired()
                && let JobRequest::Lookup(lookup) = &mut call.request
                && lookup.id == id
            {
                lookup.observe(report);
            }
        }
        match self.reports.entry(id) {
            Entry::Vacant(entry) if starting => {
                entry.insert(report().map(|report| watch::channel(report).0));
            }
            Entry::Occupied(entry) => {
                if let Ok(tx) = entry.get()
                    && !tx.borrow().terminal()
                {
                    match report() {
                        Ok(next) => {
                            tx.send_replace(next);
                        }
                        Err(error) => tx.send_modify(|last| last.invalidate(error)),
                    }
                }
            }
            Entry::Vacant(_) => {}
        }
    }

    pub(super) fn replied(
        &mut self,
        tag: Tag,
        frame: &Frame<'_>,
        key: &SecretScrubber,
        status: &watch::Sender<Status>,
    ) -> Answer {
        let Some(mut call) = self.calls.remove(&tag) else {
            return Answer::Finished(ReplyAction::Continue);
        };
        let result = frame
            .result(call.request.method(), key)
            .and_then(|result| {
                decode_json(result).map_err(|error| error.in_reply_to(call.request.method(), key))
            })
            .map_err(|error| call.request.translate_error(error))
            .and_then(|answer| self.resolve(call.request, &answer, key));
        let result = match result {
            Ok(Resolution::Query(id)) => {
                // Register the fallback in this dispatch, with the original caller and deadline.
                return Answer::Lookup(
                    JobRequest::lookup(id, Error::JobCannotBeFollowed),
                    call.reply,
                    call.deadline,
                    filter(id),
                );
            }
            Ok(Resolution::Handle(job)) => Ok(job),
            Err(error) => Err(error),
        };
        Answer::Finished(finish_call(result, call.reply, status))
    }

    fn resolve(
        &mut self,
        request: JobRequest,
        answer: &Value,
        key: &SecretScrubber,
    ) -> Result<Resolution> {
        match request {
            JobRequest::Start {
                accepted, method, ..
            } => {
                let id = decode_value::<JobId>(answer)
                    .map_err(|error| error.in_reply_to(&method, key))?;
                match self.reports.get(&id) {
                    Some(Ok(tx)) => Ok(Resolution::Handle(Self::tracking(id, tx))),
                    Some(Err(error)) => Err(error.clone()),
                    None => {
                        // The caller owns the deadline and needs the id even if the lookup never replies.
                        let _caller_gone = accepted.send(id);
                        Ok(Resolution::Query(id))
                    }
                }
            }
            JobRequest::Lookup(lookup) => {
                self.followed(*lookup, answer, key).map(Resolution::Handle)
            }
        }
    }

    fn followed(
        &mut self,
        lookup: Lookup,
        response: &Value,
        key: &SecretScrubber,
    ) -> Result<Tracking> {
        let id = lookup.id;
        let report = lookup.reconcile(response, key)?;
        if report.terminal() {
            return Ok(Self::tracking(id, &watch::channel(report).0));
        }
        let tx = match self.reports.remove(&id) {
            Some(Ok(tx)) => tx,
            Some(Err(_)) | None => watch::channel(report).0,
        };
        let tracking = Self::tracking(id, &tx);
        self.reports.insert(id, Ok(tx));
        Ok(tracking)
    }

    fn tracking(id: JobId, tx: &watch::Sender<Report>) -> Tracking {
        let mut reports = tx.subscribe();
        // subscribe() marks the current watch value seen. It is the first report for this handle.
        reports.mark_changed();
        Tracking { id, reports }
    }

    pub(super) fn prune(&mut self) {
        if self.starting() {
            return;
        }
        self.reports
            .retain(|_, tx| tx.as_ref().is_ok_and(|tx| tx.receiver_count() > 0));
    }
}

enum Resolution {
    Handle(Tracking),
    Query(JobId),
}

pub(super) enum Answer {
    Finished(ReplyAction),
    Lookup(JobRequest, Reply<Tracking>, Option<Instant>, Value),
}
