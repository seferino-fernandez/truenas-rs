use crate::{CommandClient, Ui};
use std::num::NonZeroU64;

use serde_json::json;
use truenas_core::{Client, Delivery};
use truenas_frontend::unexpected_response;

pub(crate) const METHODS: crate::help::Methods = crate::help::Methods::Fixed("core.subscribe");

#[derive(clap::Args)]
#[command(
    about = "Stream live events as one JSON object per line.",
    after_long_help = "Press Ctrl-C to stop. A mistyped name gives a full-admin key silence. Other keys get a not authorized error.\n\nExamples:\n  truenas subscribe pool.query --count 3\n  truenas subscribe '*' --for 30"
)]
pub(crate) struct Args {
    /// Event name to send to the server as written.
    #[arg(value_name = "EVENT")]
    event: String,

    /// Stop after this many events. Gap markers do not count.
    #[arg(long, value_name = "N")]
    count: Option<NonZeroU64>,

    #[arg(
        long = "for",
        value_name = "SECS",
        help = "Stop this many seconds after TrueNAS acknowledges the subscription."
    )]
    seconds: Option<NonZeroU64>,
}

pub(crate) async fn run(
    connection: &mut CommandClient<'_>,
    args: &Args,
    ui: &Ui,
) -> crate::Result<()> {
    let interrupted = async {
        tokio::signal::ctrl_c().await?;
        Err(crate::Failure::Interrupted { job: None })
    };
    tokio::pin!(interrupted);

    let client = tokio::select! {
        biased;
        result = &mut interrupted => return result,
        result = connection.connect() => result?,
    };
    tokio::select! {
        biased;
        result = &mut interrupted => result,
        result = stream(client, args, ui) => result,
    }
}

async fn stream(client: &Client, args: &Args, ui: &Ui) -> crate::Result<()> {
    let mut subscription = client.subscribe(args.event.as_str()).await?;
    let deadline = super::exec::wait_deadline(args.seconds.map(NonZeroU64::get));
    tokio::pin!(deadline);
    let mut remaining = args.count.map(NonZeroU64::get);
    while let Some(delivery) = tokio::select! {
        biased;
        () = &mut deadline => return Ok(()),
        delivery = subscription.next() => delivery,
    } {
        match delivery? {
            Delivery::Event(event) | Delivery::Undecoded(event) => {
                let line = serde_json::to_string(&event)?;
                ui.stdout(|out| writeln!(out, "{line}"))?;
                if let Some(count) = &mut remaining {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        return Ok(());
                    }
                }
            }
            Delivery::Missed(count) => {
                ui.stdout(|out| writeln!(out, "{}", json!({ "missed": count })))?;
            }
            _ => {
                return Err(unexpected_response(&args.event, None).into());
            }
        }
    }
    Ok(())
}
