use crate::{CommandClient, Ui};

use serde_json::Value;
use truenas_core::{Job, JobId, query::Queryable};

use super::exec::{
    ChangeCall, WriteFlags, interrupted, run_void, wait, wait_deadline, wait_expired,
};
use crate::{output, ui::Notes, utils::error::job_error};
use truenas_frontend::changes::{AbortJob, TypedChange};

pub(crate) type Window = super::list::Window<Job>;

pub(crate) const METHODS: crate::help::Methods = crate::help::Methods::Area(&[
    ("list", Job::METHOD),
    ("show", Job::METHOD),
    ("follow", Job::METHOD),
    ("abort", AbortJob::METHOD),
]);

#[derive(clap::Subcommand)]
pub(crate) enum Command {
    /// List the jobs visible to this key.
    List(Window),
    /// Show one visible job, including its result.
    #[command(after_long_help = "Examples:\n  truenas job show 42\n  truenas job show 42 -o json")]
    Show {
        /// Job id reported by the server.
        id: JobId,
    },
    #[command(about = "Request a job abort. The work may carry on or be left partly done.")]
    #[command(
        after_long_help = "Examples:\n  truenas job abort 42 --dry-run\n  truenas job abort 42"
    )]
    Abort {
        #[command(flatten)]
        data: AbortJob,
        #[command(flatten)]
        flags: WriteFlags,
    },
    /// Follow a job to its end and print its result.
    #[command(
        after_long_help = "Examples:\n  truenas job follow 42\n  truenas job follow 42 --wait-timeout 10"
    )]
    Follow {
        /// Job id reported by the server.
        id: JobId,
        /// Stop waiting after this many seconds. The job carries on.
        #[arg(long, value_name = "SECS")]
        wait_timeout: Option<u64>,
    },
}

const HEADERS: [&str; 6] = [
    "ID",
    "METHOD",
    "STATE",
    "PERCENT",
    "DESCRIPTION",
    "TIME_STARTED",
];

pub(crate) async fn run(
    connection: &mut CommandClient<'_>,
    command: &Command,
    ui: &Ui,
) -> crate::Result<()> {
    match command {
        Command::List(window) => {
            let client = connection.lazy()?;
            super::list::run(client, window, ui, ("jobs", HEADERS), |job| {
                cells(job, HEADERS)
            })
            .await
        }
        Command::Show { id } => {
            let client = connection.lazy()?;
            let job = client.jobs().get(*id).await?;

            print_job(&job, ui)
        }
        Command::Abort { data, flags } => {
            let call = ChangeCall {
                data: data.clone(),
                flags,
                notes: Notes::Always,
            };
            run_void(connection, ui, call, |out| {
                format!(
                    "Asked TrueNAS to abort job {}. That does not mean the work stopped",
                    out.id
                )
            })
            .await
        }
        Command::Follow { id, wait_timeout } => follow(connection, *id, *wait_timeout, ui).await,
    }
}

fn print_job(job: &Job, ui: &Ui) -> crate::Result<()> {
    if ui.json() {
        ui.print_json(job)
    } else {
        let [id, method, state, percent, description, started] = HEADERS;
        let headers = [
            id,
            method,
            state,
            percent,
            description,
            started,
            "TIME_FINISHED",
            "ABORTABLE",
            "ERROR",
            "RESULT",
        ];
        let row = cells(job, headers)?;
        ui.print_record(headers, row.each_ref().map(String::as_str))
    }
}

fn cells<const N: usize>(job: &Job, headers: [&str; N]) -> crate::Result<[String; N]> {
    let record = serde_json::to_value(job)?;
    let mut row = headers.map(|_| String::new());
    for (cell, header) in row.iter_mut().zip(headers) {
        *cell = match header {
            "TIME_STARTED" => job
                .time_started
                .map(output::utc_minute)
                .transpose()?
                .unwrap_or_default(),
            "TIME_FINISHED" => job
                .time_finished
                .map(output::utc_minute)
                .transpose()?
                .unwrap_or_default(),
            key => match record
                .get(key.to_ascii_lowercase())
                .ok_or(truenas_core::Error::UnexpectedResponse)?
            {
                Value::Null => String::new(),
                Value::String(text) => text.clone(),
                value
                @ (Value::Bool(_) | Value::Array(_) | Value::Object(_) | Value::Number(_)) => {
                    value.to_string()
                }
            },
        };
    }
    Ok(row)
}

async fn follow(
    connection: &mut CommandClient<'_>,
    id: JobId,
    wait_timeout: Option<u64>,
    ui: &Ui,
) -> crate::Result<()> {
    let signal = tokio::signal::ctrl_c();
    tokio::pin!(signal);
    let client = tokio::select! {
        biased;
        received = &mut signal => { received?; return Err(interrupted(id)); }
        result = connection.connect() => result?,
    };
    let deadline = wait_deadline(wait_timeout);
    let jobs = client.jobs();
    tokio::pin!(deadline);
    let handle = tokio::select! {
        biased;
        received = &mut signal => { received?; return Err(interrupted(id)); }
        () = &mut deadline => return Err(wait_expired(id,
            format!("The wait deadline passed before TrueNAS answered about job {id}."))),
        result = jobs.follow(id) => result.map_err(|error| job_error(error, id))?,
    };
    ui.print_json(&wait(handle, deadline, ui, signal).await?)
}
