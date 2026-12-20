use super::*;
use canaveral_domain::{persistence::Transaction, LossTimingProfile, LossTimingProvenance};

async fn put_profile(store: &SqliteStore, profile: LossTimingProfile) {
    store
        .database
        .run(move |handle| {
            let tx = handle
                .connection
                .transaction()
                .map_err(crate::database::sql_error)?;
            Rows::new(&tx, None).put(
                RecordKey::LossTimingProfile,
                Record::LossTimingProfile(Box::new(profile)),
            )?;
            tx.commit().map_err(crate::database::sql_error)
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn applied_loss_timing_profile_separates_absent_applied_and_corrupt() {
    let dir = tempdir().unwrap();
    let store = create(&dir.path().join("store.db")).await;
    assert_eq!(store.applied_loss_timing_profile().await.unwrap(), None);
    let profile = LossTimingProfile {
        version: 3,
        provenance: LossTimingProvenance::Unqualified,
        evidence: "local status fixture".into(),
        executions: Default::default(),
        mesh_drain: None,
    };
    put_profile(&store, profile.clone()).await;
    assert_eq!(
        store.applied_loss_timing_profile().await.unwrap(),
        Some(profile.clone())
    );
    put_profile(
        &store,
        LossTimingProfile {
            version: 0,
            ..profile
        },
    )
    .await;
    assert!(matches!(
        store.applied_loss_timing_profile().await,
        Err(StoreError::Corrupt)
    ));
    store.shutdown().await.unwrap();
}
