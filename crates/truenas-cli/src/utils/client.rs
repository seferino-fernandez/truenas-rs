//! A command builds its client here when its inputs are ready. Main retains the handle.
use truenas_core::Client;
use truenas_frontend::Config;

pub(crate) struct CommandClient<'a> {
    pub(crate) config: Config,
    pub(crate) handle: &'a mut Option<Client>,
}

impl CommandClient<'_> {
    pub(crate) fn lazy(&mut self) -> crate::Result<&Client> {
        Ok(self.handle.insert(self.config.builder().connect_lazy()?))
    }

    pub(crate) async fn connect(&mut self) -> crate::Result<&Client> {
        Ok(self.handle.insert(self.config.builder().connect().await?))
    }
}
