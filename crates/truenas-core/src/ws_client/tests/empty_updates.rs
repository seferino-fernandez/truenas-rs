use super::*;
use crate::{UpdateDataset, UpdateNfsShare, UpdateSmbShare, access};
use std::assert_matches;

#[tokio::test]
async fn empty_updates_refuse_params_preview_and_send_without_connecting() {
    let fake = Fake::default();
    let dials = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let client = builder("https://nas")
        .lazy_with({
            let fake = fake.clone();
            let dials = Arc::clone(&dials);
            move |_| {
                dials.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                std::future::ready(Ok(fake.in_memory().0))
            }
        })
        .unwrap();
    for (call, fields) in [
        (
            client
                .datasets()
                .update(UpdateDataset::new("tank/media"))
                .raw(),
            "comments, quota or readonly",
        ),
        (
            client
                .nfs_shares()
                .update(UpdateNfsShare::new(crate::NfsShareId::from(1)))
                .raw(),
            "enabled, ro or comment",
        ),
        (
            client
                .smb_shares()
                .update(UpdateSmbShare::new(crate::SmbShareId::from(1)))
                .raw(),
            "enabled, readonly or comment",
        ),
    ] {
        let method = call.method().to_owned();
        let params = call.params().unwrap_err();
        let preview = call.preview().await.err().unwrap();
        let send = call.send().await.unwrap_err();
        for error in [params, preview, send] {
            assert_eq!(error.kind(), crate::ErrorKind::NoChanges);
            assert_eq!(
                error.to_string(),
                format!("{method} needs at least one change: {fields}.")
            );
        }
    }
    assert_eq!(dials.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert_eq!(fake.received(), [] as [Received; 0]);
}

#[tokio::test]
async fn malformed_destructive_raw_call_requires_confirmation_before_preview() {
    let fake = Fake::default();
    let client = lazy_memory(builder("https://nas"), &fake).unwrap();
    let call = client.call("pool.dataset.update", "not an array");
    assert_matches!(
        access::Policy::new(MethodClass::Destructive, access::Confirmation::Require)
            .decide(call)
            .await
            .map(drop),
        Err(Error::ConfirmationRequired { .. })
    );
    assert_eq!(fake.received(), [] as [Received; 0]);
}
