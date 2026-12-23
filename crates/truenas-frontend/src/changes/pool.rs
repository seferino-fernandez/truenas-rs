use super::{Args, Deserialize, JsonSchema, TypedJob, ValueEnum};
use truenas_core::{Client, JobCall};

/// Action sent to a pool scrub job.
#[derive(Clone, Copy, Debug, Default, ValueEnum, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScrubAction {
    /// Begin checking the pool.
    #[default]
    Start,
    /// Pause the current scan.
    Pause,
    /// Stop the current scan.
    Stop,
}

impl From<ScrubAction> for truenas_core::ScrubAction {
    fn from(value: ScrubAction) -> Self {
        match value {
            ScrubAction::Start => Self::Start,
            ScrubAction::Pause => Self::Pause,
            ScrubAction::Stop => Self::Stop,
        }
    }
}

/// Arguments for `pool.scrub.scrub`.
#[derive(Clone, Args, Deserialize, JsonSchema)]
pub struct ScrubPool {
    /// Pool name as printed by pool list.
    #[arg(value_name = "POOL")]
    pub name: String,
    /// Action to perform.
    #[arg(long, value_enum, default_value = "start")]
    #[serde(default)]
    #[schemars(default = "default_action")]
    pub action: ScrubAction,
}

fn default_action() -> &'static str {
    "start"
}

impl TypedJob for ScrubPool {
    const METHOD: &'static str = "pool.scrub.scrub";
    const USAGE: &'static str = "Supply a pool name and optional action.";
    type Output = ();

    fn prepare(self, client: &Client) -> JobCall<Self::Output> {
        client.pools().scrub(&self.name, self.action.into())
    }
}
