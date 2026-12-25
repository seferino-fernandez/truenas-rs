use super::{Suite, TestResult, after_cleanup, datasets::clean_datasets, require, rows};
use serde_json::json;
use truenas_core::{NewDataset, NewSmbShare, UpdateSmbShare, query::Filter};

const NAME: &str = "rs-test-smb-share";
const DATASET: &str = "tank/rs-test-smb-share";
const PATH: &str = "/mnt/tank/rs-test-smb-share";

pub(super) async fn smb_share_lifecycle(suite: &Suite) -> TestResult {
    let _guard = suite.pool_and_services.lock().await;
    let client = &suite.admin;
    let shares = client.smb_shares();
    let owned = json!([[["id", "=", DATASET]]]);
    let named = || shares.query().filter(Filter::eq("name", NAME));
    require(
        rows(client, "pool.dataset.query", owned.clone())
            .await?
            .is_empty()
            && named().first().await?.is_none(),
        "SMB scratch objects already exist",
    )?;
    let test = async {
        client.datasets().create(NewDataset::new(DATASET)).send().await?;
        let state = client.services().get("cifs").await?.state;
        let share = suite.typed(shares.create(NewSmbShare::new(NAME, PATH)).send()).await?;
        let id = share.id.ok_or("created share has no id")?;
        require(client.services().get("cifs").await?.state == state, "SMB service state changed during share create")?;
        let listed = suite.list("sharing.smb.query", named(), json!([[["name", "=", NAME]]])).await?;
        require(matches!(listed.as_slice(), [row] if row.id == share.id && row.name.as_deref() == Some(NAME) && row.path.as_deref() == Some(PATH)), "unexpected SMB listing")?;
        let update = UpdateSmbShare::new(id).comment("updated scratch share").readonly(true).enabled(false);
        let changed = suite.typed(shares.update(update).send()).await?;
        require(changed.enabled == Some(false) && changed.readonly == Some(true) && changed.comment.as_deref() == Some("updated scratch share"), "SMB update did not apply")?;
        suite.typed(shares.delete(id).send()).await?;
        require(named().all().await?.is_empty(), "deleted SMB share still visible")
    }.await;
    let cleanup = async {
        for row in named().all().await? {
            require(
                row.name.as_deref() == Some(NAME) && row.path.as_deref() == Some(PATH),
                "unexpected scratch share",
            )?;
            shares
                .delete(row.id.ok_or("scratch share has no id")?)
                .send()
                .await?;
        }
        clean_datasets(suite, &[DATASET], owned).await
    }
    .await;
    after_cleanup(test, cleanup)
}
