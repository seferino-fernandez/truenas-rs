use super::{Suite, TestResult, after_cleanup, datasets::clean_datasets, require, rows};
use serde_json::json;
use truenas_core::{NewDataset, NewNfsShare, UpdateNfsShare, query::Filter};

const DATASET: &str = "tank/rs-test-nfs-share";
const PATH: &str = "/mnt/tank/rs-test-nfs-share";
const NETWORK: &str = "192.0.2.0/24";
const HOST: &str = "198.51.100.7";

/// Records the complete NFS lifecycle on an isolated directory, leaving nfs as found.
pub(super) async fn nfs_share_lifecycle(suite: &Suite) -> TestResult {
    let _guard = suite.pool_and_services.lock().await;
    let client = &suite.admin;
    let shares = client.nfs_shares();
    let owned = json!([[["id", "=", DATASET]]]);
    let at_path = || shares.query().filter(Filter::eq("path", PATH));
    require(
        rows(client, "pool.dataset.query", owned.clone())
            .await?
            .is_empty()
            && at_path().first().await?.is_none(),
        "NFS scratch objects already exist",
    )?;
    let test = async {
        client.datasets().create(NewDataset::new(DATASET)).send().await?;
        let state = client.services().get("nfs").await?.state;
        let create = NewNfsShare::new(PATH).networks(vec![NETWORK.into()]).hosts(vec![HOST.into()]).comment("scratch NFS share");
        let share = suite.typed(shares.create(create).send()).await?;
        let id = share.id.ok_or("created share has no id")?;
        require(client.services().get("nfs").await?.state == state, "NFS service state changed during share create")?;
        for (field, member) in [("networks", NETWORK), ("hosts", HOST)] {
            let query = at_path().try_filter(field, "=", json!(member))?;
            let list = suite.list("sharing.nfs.query", query, json!([[["path", "=", PATH], [field, "rin", member]]])).await?;
            require(matches!(list.as_slice(), [row] if row.id == Some(id) && row.path.as_deref() == Some(PATH)), "NFS membership query missed the share")?;
        }
        let update = UpdateNfsShare::new(id).enabled(false).ro(true).comment("updated NFS share");
        let changed = suite.typed(shares.update(update).send()).await?;
        require(changed.id == Some(id) && changed.enabled == Some(false) && changed.ro == Some(true) && changed.comment.as_deref() == Some("updated NFS share"), "unexpected updated NFS share")?;
        suite.typed(shares.delete(id).send()).await?;
        require(at_path().all().await?.is_empty(), "deleted NFS share still visible")
    }.await;
    let cleanup = async {
        for row in at_path().all().await? {
            require(
                row.path.as_deref() == Some(PATH),
                "unexpected scratch share path",
            )?;
            shares
                .delete(row.id.ok_or("missing scratch share id")?)
                .send()
                .await?;
        }
        clean_datasets(suite, &[DATASET], owned).await
    }
    .await;
    after_cleanup(test, cleanup)
}
