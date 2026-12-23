//! Service inspection and changes.
use super::exec::{WriteFlags, table};
use crate::{CommandClient, Ui, ui::Notes};

use clap::Subcommand;
use truenas_core::{Service, query::Queryable};
use truenas_frontend::changes::{
    RestartService, StartService, StopService, TypedChange, UpdateService,
};

pub(crate) type Window = super::list::Window<Service>;

pub(crate) const METHODS: crate::help::Methods = crate::help::Methods::Area(&[
    ("list", Service::METHOD),
    ("start", StartService::METHOD),
    ("stop", StopService::METHOD),
    ("restart", RestartService::METHOD),
    ("update", UpdateService::METHOD),
]);

#[derive(Subcommand)]
pub(crate) enum Command {
    /// List service names, runtime states and boot settings.
    List(Window),
    #[command(about = "Start a service.")]
    #[command(after_long_help = "Examples:\n  truenas service start cifs")]
    Start {
        #[command(flatten)]
        data: StartService,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(about = "Stop a service.")]
    #[command(after_long_help = "Examples:\n  truenas service stop cifs --dry-run")]
    Stop {
        #[command(flatten)]
        data: StopService,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(about = "Restart a service.")]
    #[command(after_long_help = "Examples:\n  truenas service restart cifs --dry-run")]
    Restart {
        #[command(flatten)]
        data: RestartService,
        #[command(flatten)]
        flags: WriteFlags,
    },
    #[command(about = "Set whether a service starts at boot.")]
    #[command(after_long_help = "Examples:\n  truenas service update cifs --enable true")]
    Update {
        #[command(flatten)]
        flags: WriteFlags,
        #[command(flatten)]
        data: UpdateService,
    },
}

const HEADERS: [&str; 3] = ["SERVICE", "STATE", "ENABLE"];

fn row(service: &Service) -> [String; 3] {
    [
        service.service.clone().unwrap_or_default(),
        service.state.clone().unwrap_or_default(),
        service.enable.map_or_default(|v| v.to_string()),
    ]
}

pub(crate) async fn run(
    connection: &mut CommandClient<'_>,
    command: &Command,
    ui: &Ui,
) -> crate::Result<()> {
    let mut view = table(connection, ui, HEADERS, |s| Ok(row(s)));
    match command {
        Command::List(args) => view.list(args, "services").await,
        Command::Start { data, flags } => {
            view.change(data.clone(), flags, Notes::UnlessQuiet).await
        }
        Command::Stop { data, flags } => view.change(data.clone(), flags, Notes::UnlessQuiet).await,
        Command::Restart { data, flags } => {
            view.change(data.clone(), flags, Notes::UnlessQuiet).await
        }
        Command::Update { data, flags } => {
            view.change(data.clone(), flags, Notes::UnlessQuiet).await
        }
    }
}
