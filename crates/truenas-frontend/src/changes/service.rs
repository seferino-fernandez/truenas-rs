use super::{
    Args, ChangeError, ChangeNote, ChangeOutcome, Deserialize, JsonSchema, TypedChange,
    after_change_error, flatten_target,
};
use truenas_core::{Call, Client, Service};

const READ_FAILED: &str = "The change was sent and completed. Reading the service record failed.";
const TARGET_USAGE: &str = "Supply a service name.";

#[derive(Clone, Args, Deserialize, JsonSchema)]
struct ServiceTarget {
    /// Service name used by the system (cifs is SMB).
    service: String,
}

async fn finish_service(
    client: Client,
    name: String,
    note: &'static str,
) -> Result<ChangeOutcome<Service>, ChangeError> {
    let record = client
        .services()
        .get(&name)
        .await
        .map_err(|cause| after_change_error(cause, "service.query", READ_FAILED))?;
    Ok(ChangeOutcome {
        output: record,
        notes: vec![ChangeNote::Message(note.into())],
    })
}

macro_rules! service_action {
    ($name:ident, $method:literal, $op:ident, $note:literal) => {
        flatten_target!($name, $method, ServiceTarget);

        impl TypedChange for $name {
            const METHOD: &'static str = $method;
            const USAGE: &'static str = TARGET_USAGE;
            type Wire = bool;
            type Output = Service;
            type State = String;

            fn build(self, client: &Client) -> (Call<Self::Wire>, Self::State) {
                let name = self.target.service;
                let call = client.services().$op(&name);
                (call, name)
            }

            async fn finish(
                client: Client,
                _wire: Self::Wire,
                name: Self::State,
            ) -> Result<ChangeOutcome<Self::Output>, ChangeError> {
                finish_service(client, name, $note).await
            }
        }
    };
}

service_action!(
    StartService,
    "service.start",
    start,
    "Sent the service start request."
);
service_action!(
    StopService,
    "service.stop",
    stop,
    "Sent the service stop request."
);
service_action!(
    RestartService,
    "service.restart",
    restart,
    "Sent the service restart request."
);

/// Arguments for `service.update`.
#[derive(Clone, Args, Deserialize, JsonSchema)]
pub struct UpdateService {
    /// The service whose startup setting will change.
    #[command(flatten)]
    #[serde(flatten)]
    target: ServiceTarget,
    /// Start this service at boot.
    #[arg(long, required = true, action = clap::ArgAction::Set)]
    enable: bool,
}

impl From<&UpdateService> for truenas_core::UpdateService {
    fn from(args: &UpdateService) -> Self {
        Self::new(&args.target.service, args.enable)
    }
}

impl TypedChange for UpdateService {
    const METHOD: &'static str = "service.update";
    const USAGE: &'static str = "Supply a service name and a boolean enable.";
    type Wire = u64;
    type Output = Service;
    type State = (String, bool);

    fn build(self, client: &Client) -> (Call<Self::Wire>, Self::State) {
        let call = client.services().update((&self).into());
        (call, (self.target.service, self.enable))
    }

    async fn finish(
        client: Client,
        _wire: Self::Wire,
        (name, enable): Self::State,
    ) -> Result<ChangeOutcome<Self::Output>, ChangeError> {
        let note = if enable {
            "Enabled service startup at boot."
        } else {
            "Disabled service startup at boot."
        };
        finish_service(client, name, note).await
    }
}
