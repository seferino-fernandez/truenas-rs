use crate::{CommandClient, Ui, ui::Notes};
use serde_json::Value;

use super::exec::{JobWaitFlags, WriteFlags, start_job};

#[derive(clap::Args)]
#[command(
    about = "Call a method by name. Its method class decides confirmation.",
    after_long_help = "Examples:\n  truenas call core.ping\n  truenas call service.start '[\"cifs\"]' --dry-run\n  truenas call pool.dataset.query -"
)]
pub(crate) struct Args {
    /// Method name to send to the server.
    method: String,

    /// Positional arguments as one JSON array. Omit for [] or use - to read from stdin.
    #[arg(value_name = "ARRAY")]
    params: Option<String>,

    #[command(flatten)]
    follow: JobFlags,

    /// Print the preview without sending the call.
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// Send a destructive or unclassified method without asking.
    #[arg(short = 'y', long)]
    yes: bool,
}

#[derive(clap::Args)]
struct JobFlags {
    /// Follow the job started by this method and print its result.
    #[arg(long)]
    job: bool,

    /// Print the job id and exit immediately.
    #[arg(long, requires = "job", conflicts_with = "wait_timeout")]
    no_wait: bool,

    /// Stop waiting after this many seconds. The job carries on.
    #[arg(long, requires = "job", value_name = "SECS")]
    wait_timeout: Option<u64>,
}

impl JobFlags {
    fn wait(&self) -> JobWaitFlags {
        JobWaitFlags {
            no_wait: self.no_wait,
            wait_timeout: self.wait_timeout,
        }
    }
}

fn arguments(input: Option<&str>, ui: &Ui) -> crate::Result<Vec<Value>> {
    let parsed = match input {
        None => return Ok(Vec::new()),
        Some("-") => {
            let bytes = ui.read_stdin()?;
            serde_json::from_slice(&bytes)
        }
        Some(text) => serde_json::from_str(text),
    };
    parsed.map_err(|_invalid_array| {
        clap::Error::raw(
            clap::error::ErrorKind::InvalidValue,
            "call arguments must be one JSON array",
        )
        .into()
    })
}

pub(crate) async fn run(
    connection: &mut CommandClient<'_>,
    args: &Args,
    ui: &Ui,
) -> crate::Result<()> {
    let flags = WriteFlags {
        yes: args.yes,
        dry_run: args.dry_run,
    };
    let method = &args.method;
    let params = arguments(args.params.as_deref(), ui)?;
    let client = connection.lazy()?;
    if args.follow.job {
        let job = client.job(method, params);
        let Some(job) = flags
            .preview_or_confirm(job, ui, Notes::UnlessQuiet)
            .await?
        else {
            return Ok(());
        };
        if let Some(result) = start_job(job, args.follow.wait(), ui).await? {
            ui.print_json(&result)?;
        }
        return Ok(());
    }
    let call = client.call(method, params);
    let Some(call) = flags
        .preview_or_confirm(call, ui, Notes::UnlessQuiet)
        .await?
    else {
        return Ok(());
    };
    ui.print_json(&call.send().await?)
}

#[cfg(test)]
mod tests {
    use crate::Cli;

    #[test]
    fn call_wait_flags_require_job() {
        for args in [
            &["truenas", "call", "core.ping", "--no-wait"][..],
            &["truenas", "call", "core.ping", "--wait-timeout", "1"][..],
        ] {
            let error = Cli::parse_args(args)
                .err()
                .expect("wait flag without --job must fail parsing");
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::MissingRequiredArgument
            );
            assert!(
                error.to_string().contains("--job"),
                "unexpected error for {args:?}: {error}"
            );
        }
    }
}
