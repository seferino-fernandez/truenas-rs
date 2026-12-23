//! CLI commands.

pub(crate) mod alert;
pub(crate) mod app;
pub(crate) mod call;
pub(crate) mod dataset;
pub(crate) mod disk;
mod exec;
pub(crate) mod job;
mod list;
pub(crate) mod nfs_share;
pub(crate) mod pool;
pub(crate) mod service;
pub(crate) mod smb_share;
pub(crate) mod snapshot;
pub(crate) mod subscribe;
pub(crate) mod system;
pub(crate) mod update;
pub(crate) mod whoami;

#[cfg(test)]
mod tests {
    use truenas_frontend::changes::*;

    #[test]
    fn assembled_write_arguments_use_shared_help() {
        fn check<T: clap::Args>(root: &clap::Command, area: &str, name: &str) {
            let command = root
                .find_subcommand(area)
                .unwrap()
                .find_subcommand(name)
                .unwrap();
            for arg in T::augment_args(clap::Command::new("t")).get_arguments() {
                let actual = command
                    .get_arguments()
                    .find(|a| a.get_id() == arg.get_id())
                    .unwrap();
                assert_eq!(
                    actual.get_help(),
                    arg.get_help(),
                    "{area} {name} {}",
                    arg.get_id()
                );
            }
        }
        let root = crate::Cli::tagged_command();
        check::<AbortJob>(&root, "job", "abort");
        check::<ScrubPool>(&root, "pool", "scrub");
        check::<StartService>(&root, "service", "start");
        check::<StopService>(&root, "service", "stop");
        check::<RestartService>(&root, "service", "restart");
        check::<UpdateService>(&root, "service", "update");
        check::<NewSnapshot>(&root, "snapshot", "create");
        check::<DeleteSnapshot>(&root, "snapshot", "delete");
        check::<RollbackSnapshot>(&root, "snapshot", "rollback");
        check::<DeleteNfsShare>(&root, "nfs-share", "delete");
        check::<DeleteSmbShare>(&root, "smb-share", "delete");
        check::<NewDataset>(&root, "dataset", "create");
        check::<NewSmbShare>(&root, "smb-share", "create");
        check::<NewNfsShare>(&root, "nfs-share", "create");
        check::<UpdateDataset>(&root, "dataset", "update");
        check::<UpdateSmbShare>(&root, "smb-share", "update");
        check::<UpdateNfsShare>(&root, "nfs-share", "update");
        check::<DeleteDataset>(&root, "dataset", "delete");
    }
}
