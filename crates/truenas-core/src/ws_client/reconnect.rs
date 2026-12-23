use std::{
    future::Future,
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::{
    runtime::Handle,
    sync::watch,
    time::{Instant, timeout_at},
};

use crate::{Error, Result, Session, connection::Connection};

const INITIAL_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(60);

pub(super) struct Authenticated {
    pub(super) connection: Connection,
    pub(super) session: Session,
}

type Outcome = std::result::Result<Arc<Authenticated>, Arc<Failure>>;
// None while the attempt runs. Each waiter keeps its own receiver so another
// attempt cannot overwrite the result of the one that caller joined.
type Attempt = watch::Receiver<Option<Outcome>>;

struct Failure {
    error: Error,
    delay: Duration,
    failed_at: Instant,
}

impl Failure {
    fn new(mut error: Error, delay: Duration) -> Self {
        if let Error::CannotConnect { retry_in, .. } = &mut error {
            *retry_in = delay;
        }
        let delay = error.retry_after().unwrap_or(delay);
        Self {
            error,
            delay,
            failed_at: Instant::now(),
        }
    }

    fn backoff(&self, retry_in: Duration) -> Error {
        let cause =
            if let Error::CannotConnect { cause, .. } | Error::Connection(_, cause) = &self.error {
                Arc::clone(cause)
            } else {
                Arc::new(io::Error::other(self.error.clone()))
            };
        Error::CannotConnect { cause, retry_in }
    }

    fn next_delay(&self) -> Result<Duration> {
        if let Error::LoginFailed(failure) = &self.error
            && failure.is_permanent()
        {
            return Err(self.error.clone());
        }
        let remaining = self.delay.saturating_sub(self.failed_at.elapsed());
        if remaining.is_zero() {
            Ok(self.delay.saturating_mul(2).min(MAX_DELAY))
        } else {
            Err(self.backoff(remaining))
        }
    }
}

pub(super) struct Connections {
    current: Mutex<Option<Attempt>>,
    closed: watch::Sender<bool>,
}

impl Connections {
    pub(super) fn new() -> Self {
        Self {
            current: Mutex::default(),
            closed: watch::channel(false).0,
        }
    }

    pub(super) fn closed_signal(&self) -> watch::Receiver<bool> {
        self.closed.subscribe()
    }

    fn current(&self) -> MutexGuard<'_, Option<Attempt>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Eager construction has no other handles and the login has its own deadline.
    pub(super) async fn connect_eager<F>(
        &self,
        open: impl FnOnce(watch::Receiver<bool>) -> F,
    ) -> Result<()>
    where
        F: Future<Output = Result<Authenticated>> + Send,
    {
        runtime()?;
        tracing::info!("connecting to TrueNAS");
        let active = open(self.closed.subscribe())
            .await
            .inspect_err(|_| tracing::warn!("TrueNAS connection attempt failed"))?;
        *self.current() = Some(watch::channel(Some(Ok(Arc::new(active)))).1);
        Ok(())
    }

    fn attempt<F>(&self, open: impl FnOnce(watch::Receiver<bool>) -> F) -> Result<Attempt>
    where
        F: Future<Output = Result<Authenticated>> + Send + 'static,
    {
        let mut current = self.current();
        if *self.closed.borrow() {
            return Err(Error::ClientClosed);
        }
        let mut delay = INITIAL_DELAY;
        if let Some(attempt) = current.as_ref() {
            match attempt.borrow().as_ref() {
                None if attempt.has_changed().is_ok() => return Ok(attempt.clone()),
                // The runtime owning an unfinished attempt may have shut down.
                None => {}
                Some(Ok(active)) => match active.connection.ensure_open() {
                    Ok(()) => return Ok(attempt.clone()),
                    Err(Error::ConnectionLost { job: None }) => {}
                    Err(error) => return Err(error),
                },
                Some(Err(failure)) => {
                    delay = failure.next_delay().inspect_err(|_| {
                        tracing::warn!("TrueNAS connection attempt refused");
                    })?;
                }
            }
            tracing::info!("reconnecting to TrueNAS");
        } else {
            tracing::info!("connecting to TrueNAS");
        }
        let runtime = runtime()?;
        let open = open(self.closed.subscribe());
        let (publish, attempt) = watch::channel(None);
        runtime.spawn(async move {
            let outcome = open.await.map(Arc::new).map_err(|error| {
                tracing::warn!("TrueNAS connection attempt failed");
                Arc::new(Failure::new(error, delay))
            });
            publish.send_replace(Some(outcome));
        });
        *current = Some(attempt.clone());
        Ok(attempt)
    }

    pub(super) async fn acquire<F>(
        &self,
        deadline: Option<Instant>,
        open: impl FnOnce(watch::Receiver<bool>) -> F,
    ) -> Result<Arc<Authenticated>>
    where
        F: Future<Output = Result<Authenticated>> + Send + 'static,
    {
        let mut closed = self.closed.subscribe();
        let attempt = self.attempt(open)?;
        // An authenticated handle can read its snapshot without scheduling a timer.
        if let Some(outcome) = attempt.borrow().as_ref() {
            return outcome
                .as_ref()
                .map(Arc::clone)
                .map_err(|failure| failure.error.clone());
        }
        let result = async {
            match deadline {
                Some(end) => timeout_at(end, wait(attempt))
                    .await
                    .map_err(|_elapsed| Error::CallTimedOut)?,
                None => wait(attempt).await,
            }
        };
        let outcome = tokio::select! {
            biased;
            _ = closed.changed() => return Err(Error::ClientClosed),
            outcome = result => outcome?,
        };
        outcome.map_err(|failure| failure.error.clone())
    }

    pub(super) async fn close(&self) {
        let attempt = {
            let current = self.current();
            self.closed.send_replace(true);
            current.clone()
        };
        if let Some(attempt) = attempt
            && let Ok(Ok(active)) = wait(attempt).await
        {
            active.connection.close().await;
        }
    }
}

async fn wait(mut attempt: Attempt) -> Result<Outcome> {
    attempt
        .wait_for(Option::is_some)
        .await
        .ok()
        .and_then(|result| result.clone())
        .ok_or(Error::ConnectionLost { job: None })
}

fn runtime() -> Result<Handle> {
    Handle::try_current()
        .map_err(|_no_runtime| Error::InvalidConnection("connect requires a Tokio runtime"))
}
