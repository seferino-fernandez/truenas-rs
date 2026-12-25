//! Jobs accepted on one authenticated connection, queried, followed or aborted by id.

use std::time::SystemTime;

use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::{
    ApiError, Call, Client, Error, JobId, Resource, Result, Timestamp,
    call::{MethodResult, ResultDecoder, decode_result, decode_value},
    connection::{JobInterest, JobRequest},
    query::{
        Query, Queryable,
        fields::{Field, FieldMap, FieldType, Sort, TimeFormat},
    },
    secret::SecretScrubber,
};

/// The state reported by the job.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "UPPERCASE")]
#[non_exhaustive]
pub enum JobState {
    /// Queued at the server.
    Waiting,
    /// Executing.
    Running,
    /// Completed with a result.
    Success,
    /// Completed with a server error.
    Failed,
    /// The server stopped tracking the job.
    Aborted,
    /// An unrecognised state, preserved as received.
    #[serde(untagged)]
    Other(String),
}

impl JobState {
    /// Returns the state exactly as the server spells it.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Waiting => "WAITING",
            Self::Running => "RUNNING",
            Self::Success => "SUCCESS",
            Self::Failed => "FAILED",
            Self::Aborted => "ABORTED",
            Self::Other(state) => state,
        }
    }
}

/// The latest progress reported by the server.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct JobProgress {
    /// The job's state.
    pub state: JobState,
    /// Completion percentage, when supplied.
    pub percent: Option<i64>,
    /// Progress description, when supplied.
    pub description: Option<String>,
}

/// An owned, unsent legacy job call.
#[must_use = "a job does nothing until start() or run()"]
#[non_exhaustive]
pub struct JobCall<T>(pub(crate) Call<T>);

impl<T> JobCall<T> {
    /// Starts the job and returns its id immediately, without subscribing or looking it up.
    ///
    /// # Errors
    /// Returns the errors of [`Call::send`]. [`Error::UnexpectedResponse`] means the
    /// reply was not a job id, although the job may be running.
    ///
    /// # Cancel safety
    /// Dropping the future after the request was sent leaves the job running with
    /// its id unknown to the caller.
    pub async fn start_only(self) -> Result<JobId> {
        self.0.raw().decode::<JobId>().send().await
    }

    /// The method used to start the job.
    pub fn method(&self) -> &str {
        self.0.method()
    }

    /// The positional arguments used to start the job.
    ///
    /// # Errors
    /// Returns [`Error::InvalidParams`] if the input cannot be serialized as arguments.
    pub fn params(&self) -> Result<&Value> {
        self.0.params()
    }

    /// The method class of this job.
    pub fn class(&self) -> crate::MethodClass {
        self.0.class()
    }

    /// Previews the request that starts the job, without sending it.
    ///
    /// # Errors
    /// Returns the errors of [`Call::preview`].
    pub async fn preview(&self) -> Result<crate::Preview> {
        self.0.preview().await
    }

    /// Starts the job and returns a handle from its first event or lookup.
    ///
    /// # Errors
    /// Returns the errors of [`Call::send`], and [`Error::SubscriptionEnded`] if
    /// `TrueNAS` ends the job subscription before the request is sent. If it ends
    /// between the request and its reply, this returns [`Error::CallInterrupted`] and
    /// the job may still start.
    ///
    /// The job was accepted, but no handle is available, when this returns:
    ///
    /// - [`Error::JobFollowFailed`]: the id arrived without a job event and the first
    ///   lookup failed or timed out. It carries the running job's id and the lookup error.
    /// - [`Error::ConnectionLost`] with a job id: the connection was lost during that lookup.
    /// - [`Error::JobCannotBeFollowed`]: the job produced neither an event nor a row.
    ///
    /// # Cancel safety
    /// Dropping the future after the request was sent leaves the job running with
    /// its id unknown to the caller.
    pub async fn start(self) -> Result<JobHandle<T>> {
        let parts = self.0.into_parts()?;
        let (accepted, mut id) = tokio::sync::oneshot::channel();
        let request = JobRequest::start(parts.method, accepted);
        let (tracking, interest) = parts
            .client
            .track_job(request, parts.params, parts.translate)
            .await
            .map_err(|error| match (id.try_recv(), error) {
                (Ok(job), Error::ConnectionLost { .. }) => Error::ConnectionLost { job: Some(job) },
                (Err(_), error) | (_, error @ Error::JobCannotBeFollowed) => error,
                (Ok(job), source) => Error::JobFollowFailed {
                    job,
                    source: Box::new(source),
                },
            })?;
        Ok(JobHandle::new(
            parts.client,
            tracking,
            interest,
            parts.decode_result,
        ))
    }

    /// Starts the job and waits for its final result.
    ///
    /// # Errors
    /// Returns the errors of [`start`](Self::start) and [`JobHandle::wait`].
    ///
    /// # Cancel safety
    /// Dropping the future stops the wait and leaves a started job running. Use
    /// [`start`](Self::start) to keep a handle when the wait has a deadline.
    pub async fn run(self) -> Result<T> {
        self.start().await?.wait().await
    }
}

impl JobCall<Value> {
    /// Decodes the final event's result into the requested type.
    pub fn decode<U: DeserializeOwned>(self) -> JobCall<U> {
        JobCall(self.0.decode())
    }
}

/// A live interest in one job.
///
/// Dropping the handle releases local state and leaves the job running.
#[non_exhaustive]
pub struct JobHandle<T> {
    client: Client,
    tracking: Tracking,
    method: String,
    time_started: SystemTime,
    progress_done: bool,
    // Release after dropping the watch receiver so the driver can prune the entry.
    _interest: JobInterest,
    decode_result: ResultDecoder<T>,
}

impl<T> JobHandle<T> {
    pub(crate) fn new(
        client: Client,
        tracking: Tracking,
        interest: JobInterest,
        decode_result: ResultDecoder<T>,
    ) -> Self {
        let initial = tracking.reports.borrow();
        let method = initial.method.clone();
        let time_started = initial.time_started;
        drop(initial);
        Self {
            client,
            tracking,
            method,
            time_started,
            progress_done: false,
            _interest: interest,
            decode_result,
        }
    }

    /// Builds a request to abort this job.
    ///
    /// Sending it only requests the abort. The outcome still comes from [`wait`](Self::wait).
    pub fn abort(&self) -> Call<()> {
        self.client.jobs().abort(self.id())
    }

    /// Identifier of the job being followed.
    pub fn id(&self) -> JobId {
        self.tracking.id
    }

    /// Method reported by the server for this job.
    pub fn method(&self) -> &str {
        &self.method
    }

    /// Creation time from the server's `time_started` field.
    pub fn time_started(&self) -> SystemTime {
        self.time_started
    }

    /// Reads the latest report without advancing the progress stream.
    pub fn latest(&self) -> JobProgress {
        self.tracking.reports.borrow().progress.clone()
    }

    /// Waits for the latest unread report.
    ///
    /// Reports that arrive between two calls are merged into the latest one. The final
    /// report is delivered once, and then this returns `None`.
    ///
    /// # Errors
    /// Yields one error, and then `None`, if the final report cannot arrive:
    /// [`Error::SubscriptionEnded`] when `TrueNAS` ends the job subscription, or
    /// [`Error::ConnectionLost`] with the job id when the connection is lost.
    /// A failed or aborted job is a report here, and an error from [`wait`](Self::wait).
    ///
    /// # Cancel safety
    /// This method is cancel safe. A report not yet returned is delivered by the next call.
    pub async fn progress(&mut self) -> Option<Result<JobProgress>> {
        if self.progress_done {
            return None;
        }
        if self.tracking.reports.changed().await.is_err() {
            self.progress_done = true;
            return Some(Err(Error::ConnectionLost {
                job: Some(self.id()),
            }));
        }
        let report = self.tracking.reports.borrow_and_update();
        self.progress_done = report.outcome.is_some();
        Some(
            if let Some(Outcome::SubscriptionEnded(name)) = &report.outcome {
                Err(Error::SubscriptionEnded { name: name.clone() })
            } else {
                Ok(report.progress.clone())
            },
        )
    }

    /// Waits for the job's result, without a deadline.
    ///
    /// # Errors
    /// The job ended without a result when this returns:
    ///
    /// - [`Error::JobFailed`]: the job failed.
    /// - [`Error::InvalidArguments`]: the job failed validating its arguments.
    /// - [`Error::JobAborted`]: the job was aborted. Its work may be partly done.
    ///
    /// [`Error::UnexpectedResponse`] means the final event was malformed or its result
    /// does not match `T`.
    ///
    /// The job may still be running after [`Error::SubscriptionEnded`] or
    /// [`Error::ConnectionLost`], which carries the job id.
    ///
    /// # Cancel safety
    /// This method is cancel safe. Dropping the future leaves the job running and the
    /// handle usable, so the wait can be wrapped in a timeout and repeated.
    pub async fn wait(&mut self) -> Result<T> {
        let mut reports = self.tracking.reports.clone();
        let report = reports
            .wait_for(|report| report.outcome.is_some())
            .await
            .map_err(|_closed| Error::ConnectionLost {
                job: Some(self.id()),
            })?;
        match &report.outcome {
            Some(Outcome::Success(value)) => (self.decode_result)(MethodResult::Job(value))
                .map_err(|error| error.in_reply_to(&self.method, self.client.api_key())),
            Some(Outcome::Failed(error)) => Err(Error::JobFailed(error.clone())),
            Some(Outcome::InvalidArguments(error)) => Err(Error::InvalidArguments(error.clone())),
            Some(Outcome::Aborted) => Err(Error::JobAborted),
            Some(Outcome::SubscriptionEnded(name)) => {
                Err(Error::SubscriptionEnded { name: name.clone() })
            }
            Some(Outcome::Malformed(error)) => Err(error.clone()),
            None => Err(Error::unexpected(COLLECTION, None)),
        }
    }
}

pub(crate) struct Tracking {
    pub(crate) id: JobId,
    pub(crate) reports: watch::Receiver<Report>,
}

pub(crate) struct Report {
    method: String,
    time_started: SystemTime,
    progress: JobProgress,
    outcome: Option<Outcome>,
}

enum Outcome {
    Success(Value),
    Failed(ApiError),
    InvalidArguments(ApiError),
    Aborted,
    SubscriptionEnded(String),
    /// The final event could not be read.
    Malformed(Error),
}

impl Report {
    pub(crate) fn terminal(&self) -> bool {
        self.outcome.is_some()
    }

    pub(crate) fn invalidate(&mut self, error: Error) {
        self.outcome = Some(Outcome::Malformed(error));
    }

    pub(crate) fn end_subscription(&mut self, name: &str) -> bool {
        if self.terminal() {
            return false;
        }
        self.outcome = Some(Outcome::SubscriptionEnded(name.to_owned()));
        true
    }

    pub(crate) fn read(fields: &Value, key: &SecretScrubber) -> Result<Self> {
        let method = read_field::<String>(fields, "method")?;
        let time_started = read_field::<Timestamp>(fields, "time_started")?
            .to_system_time()
            .ok_or_else(|| Error::unexpected(COLLECTION, Some("time_started")))?;
        let progress = JobProgress {
            state: read_field(fields, "state")?,
            percent: read_field(fields, "progress.percent")?,
            description: read_field(fields, "progress.description")?,
        };
        let outcome = match progress.state {
            JobState::Waiting | JobState::Running | JobState::Other(_) => None,
            JobState::Aborted => Some(Outcome::Aborted),
            JobState::Success => {
                Some(read_field(fields, "result").map_or_else(Outcome::Malformed, Outcome::Success))
            }
            JobState::Failed => {
                let reason = read_field::<String>(fields, "error")?;
                let info = fields.get("exc_info").unwrap_or(&Value::Null);
                let api = ApiError::from_details(&method, None, &reason, info, key);
                Some(
                    if info.get("type").and_then(Value::as_str) == Some("VALIDATION") {
                        Outcome::InvalidArguments(api)
                    } else {
                        Outcome::Failed(api)
                    },
                )
            }
        };
        Ok(Self {
            method,
            time_started,
            progress,
            outcome,
        })
    }
}

/// Reads one field of a job row by its dotted path. A field that is absent is an error
/// even when `T` accepts null.
fn read_field<T: DeserializeOwned>(row: &Value, path: &'static str) -> Result<T> {
    path.split('.')
        .try_fold(row, |value, name| value.get(name))
        .and_then(|value| T::deserialize(value).ok())
        .ok_or_else(|| Error::unexpected(COLLECTION, Some(path)))
}

impl Queryable for Job {
    const METHOD: &'static str = COLLECTION;

    /// Printed job fields and their filter and sort paths.
    ///
    /// `time_started` comparisons use no null guard, because every job seen on the
    /// supported releases had a start time. Decoding a row still accepts null.
    const FIELDS: FieldMap = FieldMap(&[
        Field::plain("id", FieldType::Number, true, Sort::Plain, false),
        Field::plain("method", FieldType::Text, true, Sort::Plain, false),
        Field::plain("state", FieldType::Text, true, Sort::Plain, false),
        Field {
            filter_path: "progress.percent",
            sort_path: "progress.percent",
            ..Field::plain("percent", FieldType::Number, true, Sort::Plain, true)
        },
        Field {
            filter_path: "progress.description",
            sort_path: "progress.description",
            ..Field::plain("description", FieldType::Text, true, Sort::Plain, true)
        },
        Field {
            filter_path: "time_started.$date",
            ..Field::plain(
                "time_started",
                FieldType::Time(TimeFormat::ZoneLess),
                true,
                Sort::Plain,
                false,
            )
        },
    ]);

    fn query(client: &Client) -> Query<Self> {
        Query::selected(client, Self::SELECT)
    }
}

/// Progress within a job row. The job's state is reported separately.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
pub struct JobRowProgress {
    /// Completion percentage.
    pub percent: Option<i64>,
    /// Description of the current progress.
    pub description: Option<String>,
}

/// A visible job and its latest reported result.
#[derive(Debug, Deserialize)]
#[cfg_attr(
    feature = "schema",
    derive(schemars::JsonSchema),
    schemars(into = "PrintedJob<'static>")
)]
#[non_exhaustive]
pub struct Job {
    /// Server-assigned job id.
    pub id: Option<JobId>,
    /// Method that started the job.
    pub method: Option<String>,
    /// State reported by the system.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub state: Option<JobState>,
    /// Latest reported progress.
    pub progress: Option<JobRowProgress>,
    /// Time the job started.
    pub time_started: Option<Timestamp>,
    /// Time the job finished.
    pub time_finished: Option<Timestamp>,
    /// Whether the system accepts abort requests for this job.
    pub abortable: Option<bool>,
    /// Error reported by the job.
    pub error: Option<String>,
    /// Method-specific result in its original JSON form.
    pub result: Option<Value>,
}

impl Job {
    /// Top-level wire keys decoded by this record; percent and description are read from `progress`.
    pub const SELECT: &'static [&'static str] = &[
        "id",
        "method",
        "state",
        "progress",
        "time_started",
        "time_finished",
        "abortable",
        "error",
        "result",
    ];
}

#[derive(Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
struct PrintedJob<'a> {
    id: Option<JobId>,
    method: Option<&'a str>,
    state: Option<&'a JobState>,
    percent: Option<i64>,
    description: Option<&'a str>,
    #[serde(serialize_with = "Timestamp::serialize_optional_utc")]
    #[cfg_attr(
        feature = "schema",
        schemars(schema_with = "Timestamp::optional_schema")
    )]
    time_started: Option<Timestamp>,
    #[serde(serialize_with = "Timestamp::serialize_optional_utc")]
    #[cfg_attr(
        feature = "schema",
        schemars(schema_with = "Timestamp::optional_schema")
    )]
    time_finished: Option<Timestamp>,
    abortable: Option<bool>,
    error: Option<&'a str>,
    result: Option<&'a Value>,
}

impl Serialize for Job {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        PrintedJob {
            id: self.id,
            method: self.method.as_deref(),
            state: self.state.as_ref(),
            percent: self.progress.as_ref().and_then(|p| p.percent),
            description: self
                .progress
                .as_ref()
                .and_then(|p| p.description.as_deref()),
            time_started: self.time_started,
            time_finished: self.time_finished,
            abortable: self.abortable,
            error: self.error.as_deref(),
            result: self.result.as_ref(),
        }
        .serialize(serializer)
    }
}

pub(crate) const COLLECTION: &str = "core.get_jobs";
pub(crate) const ABORT: &str = "core.job_abort";

pub(crate) fn filter(id: JobId) -> Value {
    json!([[["id", "=", id]]])
}

pub(crate) fn query_row(id: JobId, answer: &Value) -> Result<Option<&Value>> {
    match answer.as_array().map(Vec::as_slice) {
        Some([]) => Ok(None),
        Some([row]) if row.get("id").and_then(Value::as_u64) == Some(id.into()) => Ok(Some(row)),
        _ => Err(Error::unexpected(COLLECTION, None)),
    }
}

/// Jobs visible to this client's authenticated session.
#[non_exhaustive]
pub struct Jobs<'a>(&'a Client);

impl Client {
    /// Accesses jobs by their server id.
    pub fn jobs(&self) -> Jobs<'_> {
        Jobs(self)
    }
}

impl Jobs<'_> {
    /// Builds a query for jobs visible to the current key.
    #[doc(alias = "core.get_jobs")]
    pub fn query(&self) -> Query<Job> {
        Job::query(self.0)
    }

    /// Reads one visible job by id.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] when the key cannot see a job with this id, or any
    /// error of [`Call::send`].
    pub async fn get(&self, id: JobId) -> Result<Job> {
        let answer = self.0.call(COLLECTION, filter(id)).send().await?;
        let row = query_row(id, &answer)?.ok_or_else(|| Resource::Job.missing(id))?;
        decode_value(row).map_err(|error| error.in_reply_to(COLLECTION, self.0.api_key()))
    }

    /// Subscribes and follows a job, including one completed before the subscription.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] when the key cannot see the id,
    /// [`Error::SubscriptionEnded`] when `TrueNAS` ends the job subscription, or any
    /// error of [`Call::send`].
    #[doc(alias = "core.get_jobs")]
    pub async fn follow(&self, id: JobId) -> Result<JobHandle<Value>> {
        let (tracking, interest) = self
            .0
            .track_job(JobRequest::follow(id), filter(id), None)
            .await?;
        Ok(JobHandle::new(
            self.0.clone(),
            tracking,
            interest,
            decode_result,
        ))
    }

    /// Builds an abort request. The job's final state determines its outcome.
    #[doc(alias = "core.job_abort")]
    pub fn abort(&self, id: JobId) -> Call<()> {
        self.0
            .call(ABORT, (id,))
            .decode()
            .with_at_stake(id, |client, &id| {
                Box::pin(async move { client.jobs().abort_at_stake(id).await })
            })
            .with_error_translation(move |error| translate_abort(error, id))
    }

    async fn abort_at_stake(&self, id: JobId) -> Result<Vec<String>> {
        let job = self.get(id).await?;
        let method = job
            .method
            .as_deref()
            .ok_or_else(|| Error::unexpected(COLLECTION, Some("method")))?;
        let state = job
            .state
            .as_ref()
            .map(JobState::as_str)
            .ok_or_else(|| Error::unexpected(COLLECTION, Some("state")))?;
        let progress = job
            .progress
            .as_ref()
            .ok_or_else(|| Error::unexpected(COLLECTION, Some("progress")))?;
        let mut status = match progress.percent {
            Some(percent) => format!("Job {id} ({method}) is {state} at {percent}%"),
            None => format!("Job {id} ({method}) is {state} with no percentage reported"),
        };
        if let Some(description) = progress.description.as_deref().filter(|s| !s.is_empty()) {
            status.push_str(": ");
            status.push_str(description);
        }
        status.push('.');
        Ok(vec![
            status,
            "The work may carry on or be left partly done.".into(),
        ])
    }
}

fn translate_abort(error: Error, id: JobId) -> Error {
    if let Error::InvalidArguments(api) = &error
        && api.errname() == Some("EINVAL")
        && api
            .extra()
            .and_then(|extra| extra.pointer("/0/2"))
            .and_then(Value::as_i64)
            == Some(2)
    {
        Resource::Job.missing(id)
    } else if let Error::Api(api) = &error
        && api.code() == Some(-32001)
        && api.errname() == Some("EPERM")
    {
        Error::NotAuthorized {
            method: api.method().to_owned(),
        }
    } else {
        error
    }
}
