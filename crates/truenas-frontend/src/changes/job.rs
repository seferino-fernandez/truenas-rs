use super::{
    AbortRequested, Args, ChangeError, ChangeOutcome, Deserialize, JsonSchema, TypedChange,
    ready_outcome,
};
use truenas_core::{Call, Client, JobId};

/// Arguments for `core.job_abort`.
#[derive(Clone, Args, Deserialize, JsonSchema)]
pub struct AbortJob {
    /// Job id reported by the server.
    pub id: JobId,
}

impl TypedChange for AbortJob {
    const METHOD: &'static str = "core.job_abort";
    const USAGE: &'static str = "Supply a numeric job id.";
    type Wire = ();
    type Output = AbortRequested;
    type State = JobId;

    fn build(self, client: &Client) -> (Call<()>, JobId) {
        (client.jobs().abort(self.id), self.id)
    }

    fn finish(
        _client: Client,
        (): (),
        id: JobId,
    ) -> impl Future<Output = Result<ChangeOutcome<AbortRequested>, ChangeError>> + Send {
        ready_outcome(
            AbortRequested {
                id,
                abort_requested: true,
            },
            Vec::new(),
        )
    }
}
