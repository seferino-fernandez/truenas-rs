use super::{
    Args, ChangeError, ChangeNote, ChangeOutcome, Deleted, Deserialize, JsonSchema, ShareProtocol,
    TypedChange, after_change_error, ready_deleted, ready_record, unreadable_reply,
};
use crate::unexpected_response;
use truenas_core::{Call, Client, NfsShare, NfsShareId, SmbShare, SmbShareId};

macro_rules! apply_settings {
    ($share:ident, $fields:expr, $readonly:ident) => {{
        if let Some(comment) = $fields.comment {
            $share = $share.comment(comment);
        }
        if let Some(readonly) = $fields.$readonly {
            $share = $share.$readonly(readonly);
        }
        $share
    }};
}

macro_rules! share_update {
    ($name:ident, $id:ident, $settings:ident, $readonly:ident, $any_of:literal, $method:literal, $usage:literal, $area:ident, $record:ty, $identity:ident) => {
        #[derive(Clone, Args, Deserialize, JsonSchema)]
        struct $settings {
            /// Set the share comment.
            #[arg(long)]
            #[serde(default, deserialize_with = "super::deserialize_some")]
            #[schemars(with = "String", skip_serializing_if = "Option::is_none")]
            comment: Option<String>,
            /// Set read-only access.
            #[arg(long, value_name = "true|false", hide_possible_values = true)]
            #[serde(default, deserialize_with = "super::deserialize_some")]
            #[schemars(with = "bool", skip_serializing_if = "Option::is_none")]
            $readonly: Option<bool>,
        }

        /// Changes to one share, identified by its numeric id.
        #[derive(Clone, Args, Deserialize, JsonSchema)]
        #[schemars(extend("anyOf" = [{"required":["enabled"]},{"required":[$any_of]},{"required":["comment"]}]))]
        pub struct $name {
            /// Numeric share id.
            id: $id,
            #[serde(flatten)]
            #[command(flatten)]
            settings: $settings,
            /// Enable or disable this share.
            #[arg(long, value_name = "true|false", hide_possible_values = true)]
            #[serde(default, deserialize_with = "super::deserialize_some")]
            #[schemars(with = "bool", skip_serializing_if = "Option::is_none")]
            enabled: Option<bool>,
        }

        impl From<$name> for truenas_core::$name {
            fn from(args: $name) -> Self {
                let mut share = Self::new(args.id);
                if let Some(enabled) = args.enabled {
                    share = share.enabled(enabled);
                }
                apply_settings!(share, args.settings, $readonly)
            }
        }

        impl TypedChange for $name {
            const METHOD: &'static str = $method;
            const USAGE: &'static str = $usage;
            type Wire = $record;
            type Output = $record;
            type State = ();

            fn build(self, client: &Client) -> (Call<Self::Wire>, Self::State) {
                (client.$area().update(self.into()), ())
            }

            fn finish(
                _client: Client,
                wire: $record,
                (): (),
            ) -> impl Future<Output = Result<ChangeOutcome<$record>, ChangeError>> + Send {
                ready_record(
                    Self::METHOD,
                    wire,
                    stringify!($identity),
                    |r| r.$identity.as_deref(),
                    "updated",
                )
            }
        }
    };
}

async fn finish_created_share<T>(
    client: Client,
    share: T,
    identity: &str,
    protocol: ShareProtocol,
    read_failed: &'static str,
) -> Result<ChangeOutcome<T>, ChangeError> {
    let mut notes = vec![ChangeNote::Message(format!("created {identity}"))];
    let service = client
        .services()
        .get(protocol.service())
        .await
        .map_err(|cause| after_change_error(cause, "service.query", read_failed))?;
    match service.state.as_deref() {
        Some("RUNNING") => {}
        Some(_) => notes.push(ChangeNote::ShareServiceNotRunning { protocol }),
        None => notes.push(ChangeNote::ShareServiceStateUnknown { protocol }),
    }
    Ok(ChangeOutcome {
        output: share,
        notes,
    })
}

/// Arguments to create an NFS directory share.
#[derive(Clone, Args, Deserialize, JsonSchema)]
pub struct NewNfsShare {
    /// Directory to share.
    path: String,
    /// Networks permitted to access the share.
    #[arg(long = "network", value_name = "CIDR")]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "Vec<String>", skip_serializing_if = "Option::is_none")]
    networks: Option<Vec<String>>,
    /// Hosts permitted to access the share.
    #[arg(long = "host", value_name = "HOST")]
    #[serde(default, deserialize_with = "super::deserialize_some")]
    #[schemars(with = "Vec<String>", skip_serializing_if = "Option::is_none")]
    hosts: Option<Vec<String>>,
    #[command(flatten)]
    #[serde(flatten)]
    settings: NfsSettings,
}

impl From<NewNfsShare> for truenas_core::NewNfsShare {
    fn from(args: NewNfsShare) -> Self {
        let mut share = Self::new(args.path);
        if let Some(networks) = args.networks {
            share = share.networks(networks);
        }
        if let Some(hosts) = args.hosts {
            share = share.hosts(hosts);
        }
        apply_settings!(share, args.settings, ro)
    }
}

macro_rules! share_create_change {
    ($name:ident, $method:literal, $usage:literal, $area:ident, $record:ty, $identity:ident, $protocol:expr, $read_failed:literal) => {
        impl TypedChange for $name {
            const METHOD: &'static str = $method;
            const USAGE: &'static str = $usage;
            type Wire = $record;
            type Output = $record;
            type State = ();

            fn build(self, client: &Client) -> (Call<$record>, ()) {
                (client.$area().create(self.into()), ())
            }

            async fn finish(
                client: Client,
                wire: $record,
                (): (),
            ) -> Result<ChangeOutcome<$record>, ChangeError> {
                let identity = wire.$identity.clone().ok_or_else(|| {
                    unreadable_reply(unexpected_response(
                        Self::METHOD,
                        Some(stringify!($identity)),
                    ))
                })?;
                finish_created_share(client, wire, &identity, $protocol, $read_failed).await
            }
        }
    };
}

share_create_change!(
    NewNfsShare,
    "sharing.nfs.create",
    "Supply a directory path and optional networks, hosts, ro or comment.",
    nfs_shares,
    NfsShare,
    path,
    ShareProtocol::Nfs,
    "The share was created. Reading the NFS service failed."
);

share_update!(
    UpdateNfsShare,
    NfsShareId,
    NfsSettings,
    ro,
    "ro",
    "sharing.nfs.update",
    "Supply a numeric id and at least one of enabled, ro or comment.",
    nfs_shares,
    NfsShare,
    path
);

/// Arguments to create an SMB directory share.
#[derive(Clone, Args, Deserialize, JsonSchema)]
pub struct NewSmbShare {
    /// Network share name.
    name: String,
    /// Directory to share.
    #[arg(long, value_name = "DIR")]
    path: String,
    #[command(flatten)]
    #[serde(flatten)]
    settings: SmbSettings,
}

impl From<NewSmbShare> for truenas_core::NewSmbShare {
    fn from(args: NewSmbShare) -> Self {
        let mut share = Self::new(args.name, args.path);
        apply_settings!(share, args.settings, readonly)
    }
}

share_create_change!(
    NewSmbShare,
    "sharing.smb.create",
    "Supply a share name, path and optional comment or readonly setting.",
    smb_shares,
    SmbShare,
    name,
    ShareProtocol::Smb,
    "The share was created. Reading the SMB service failed."
);

share_update!(
    UpdateSmbShare,
    SmbShareId,
    SmbSettings,
    readonly,
    "readonly",
    "sharing.smb.update",
    "Supply a numeric id and at least one of enabled, readonly or comment.",
    smb_shares,
    SmbShare,
    name
);

macro_rules! share_delete {
    ($name:ident, $id:ident, $method:literal, $area:ident) => {
        #[doc = concat!("Arguments for `", $method, "`.")]
        #[derive(Clone, Args, Deserialize, JsonSchema)]
        pub struct $name {
            /// Numeric share id.
            id: $id,
        }

        impl TypedChange for $name {
            const METHOD: &'static str = $method;
            const USAGE: &'static str = "Supply a numeric share id.";
            type Wire = ();
            type Output = Deleted<$id>;
            type State = $id;

            fn build(self, client: &Client) -> (Call<Self::Wire>, Self::State) {
                (client.$area().delete(self.id), self.id)
            }

            fn finish(
                _client: Client,
                (): (),
                id: $id,
            ) -> impl Future<Output = Result<ChangeOutcome<Deleted<$id>>, ChangeError>> + Send {
                ready_deleted(id)
            }
        }
    };
}

share_delete!(DeleteNfsShare, NfsShareId, "sharing.nfs.delete", nfs_shares);
share_delete!(DeleteSmbShare, SmbShareId, "sharing.smb.delete", smb_shares);
