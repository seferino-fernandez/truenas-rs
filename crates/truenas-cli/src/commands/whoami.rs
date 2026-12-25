use crate::{CommandClient, Ui};
use truenas_frontend::SessionIdentity;

pub(crate) const METHODS: crate::help::Methods = crate::help::Methods::Session;

pub(crate) async fn run(connection: &mut CommandClient<'_>, ui: &Ui) -> crate::Result<()> {
    let client = connection.connect().await?;
    let session = client.session().await?;
    let identity = SessionIdentity::from_config(session, &connection.config);
    if ui.json() {
        return ui.print_json(&identity);
    }

    let roles = identity
        .roles
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    ui.print_record(
        ["USERNAME", "ROLES", "FULL_ADMIN", "BASE_URL", "API_VERSION"],
        [
            &identity.username,
            &roles,
            if identity.full_admin { "true" } else { "false" },
            &identity.base_url,
            &identity.api_version,
        ],
    )?;
    Ok(())
}
