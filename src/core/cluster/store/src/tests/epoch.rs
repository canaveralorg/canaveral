use super::*;
use canaveral_domain::persistence::{installation_epoch, Transaction};
use canaveral_domain::{StoreError, INITIAL_EPOCH};

pub(super) fn set_fixture_epoch(path: &Path, marker: u64, committed: Option<u64>) {
    let mut db = Connection::open(path).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute(
        "UPDATE identity SET epoch = ?1",
        [i64::try_from(marker).unwrap()],
    )
    .unwrap();
    write_fixture_epoch(&tx, committed);
    tx.commit().unwrap();
}

/// Record the entry that opened the fixture's second epoch, as publication
/// does: the applied roster's position.
fn record_recovery_base(path: &Path) -> serde_json::Value {
    let db = Connection::open(path).unwrap();
    let membership: crate::raft::Membership = database::raft_state(&db, crate::raft::MEMBERSHIP)
        .unwrap()
        .unwrap();
    let base = crate::replication::LogPosition::from_log_id(membership.log_id().as_ref().unwrap());
    let mut state = crate::replication::control_state(&db).unwrap();
    state.recovery_bases = vec![base];
    crate::replication::save_control_state(&db, &state).unwrap();
    serde_json::to_value(base).unwrap()
}

fn write_fixture_epoch(db: &Connection, committed: Option<u64>) {
    let key = database::encode(&RecordKey::InstallationEpoch).unwrap();
    db.execute("DELETE FROM records WHERE key = ?1", [&key])
        .unwrap();
    if let Some(epoch) = committed {
        db.execute(
            "INSERT INTO records (key, data) VALUES (?1, ?2)",
            rusqlite::params![
                key,
                database::encode(&Record::InstallationEpoch(epoch)).unwrap()
            ],
        )
        .unwrap();
    }
}

#[tokio::test]
async fn committed_epoch_must_match_marker_at_open() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let original = store.marker();
    let progress = store.health().await.unwrap().last_applied;
    store.shutdown().await.unwrap();

    let existing = SqliteStore::open(&path, original).await.unwrap();
    assert!(existing.health().await.unwrap().last_applied >= progress);
    existing
        .database
        .run(|handle| {
            let rows = Rows::new(&handle.connection, None);
            assert_eq!(rows.get(&RecordKey::InstallationEpoch)?, None);
            assert_eq!(installation_epoch(&rows)?, INITIAL_EPOCH);
            assert!(canaveral_domain::persistence::installation_row(&rows)?.is_some());
            Ok(())
        })
        .await
        .unwrap();
    existing.shutdown().await.unwrap();

    let next = StoreMarker {
        epoch: 2,
        ..original
    };
    for (marker, record, committed) in [
        (next, None, INITIAL_EPOCH),
        (original, Some(2), 2),
        (next, Some(3), 3),
    ] {
        set_fixture_epoch(&path, marker.epoch, record);
        let error = SqliteStore::open(&path, marker).await.err().unwrap();
        assert_eq!(
            error,
            OpenError::EpochStateMismatch {
                marker: marker.epoch,
                committed
            }
        );
        assert!(error.to_string().contains("committed epoch"));
    }

    set_fixture_epoch(&path, 2, Some(2));
    let reopen_next = || Database::open(path.clone(), OpenMode::Existing(next.into()), false);
    let reopened = reopen_next().unwrap();
    assert_eq!(reopened.marker(), next);
    reopened.close().await.unwrap();
    assert_eq!(
        SqliteStore::open(&path, original).await.err(),
        Some(OpenError::ForeignEpoch {
            expected: INITIAL_EPOCH,
            found: 2
        }),
    );

    let fresh = tempdir().unwrap();
    let fresh_path = fresh.path().join("store.db");
    assert_eq!(
        SqliteStore::create_empty_member(&fresh_path, next)
            .await
            .err(),
        Some(OpenError::EpochStateMismatch {
            marker: 2,
            committed: INITIAL_EPOCH
        }),
    );
    assert!(!fresh_path.exists());
    let empty = SqliteStore::create_empty_member(&fresh_path, original)
        .await
        .unwrap();
    empty.shutdown().await.unwrap();
    set_fixture_epoch(&fresh_path, 2, Some(2));
    assert_eq!(
        Database::open(fresh_path, OpenMode::Existing(next.into()), false).err(),
        Some(OpenError::CorruptDatabase)
    );
}

#[tokio::test]
async fn snapshot_epoch_matches_record_identity_and_local_marker() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let initial = store.marker();
    let next = StoreMarker {
        epoch: 2,
        ..initial
    };
    let limits = SnapshotLimits::default();
    let mut old = snapshot::build(&store.database).await.unwrap();
    store.shutdown().await.unwrap();
    set_fixture_epoch(&path, 2, Some(2));
    // An epoch after the initial one names the entry that opened it.
    let base = record_recovery_base(&path);
    let mut absent = snapshot::rewrite_test_header(&mut old.snapshot, initial, |h| {
        h["epoch"] = 2.into();
        h["control"]["recovery_bases"] = serde_json::json!([base]);
    });
    let reopen_next = || Database::open(path.clone(), OpenMode::Existing(next.into()), false);
    let receiver = reopen_next().unwrap();
    let mut current = snapshot::build(&receiver).await.unwrap();

    assert_eq!(
        snapshot::validate(&mut absent, next, limits)
            .err()
            .unwrap()
            .to_string(),
        "snapshot committed epoch does not match snapshot identity",
    );
    assert_eq!(
        snapshot::install(&receiver, old.meta, old.snapshot)
            .await
            .err()
            .unwrap()
            .to_string(),
        "snapshot belongs to another installation or epoch",
    );
    let mut ahead = snapshot::rewrite_test_header(&mut current.snapshot, next, |h| {
        h["epoch"] = INITIAL_EPOCH.into();
        h["control"]
            .as_object_mut()
            .unwrap()
            .remove("recovery_bases");
    });
    assert_eq!(
        snapshot::validate(&mut ahead, initial, limits)
            .err()
            .unwrap()
            .to_string(),
        "snapshot committed epoch does not match snapshot identity",
    );

    let (header, bytes) = snapshot::validate(&mut current.snapshot, next, limits).unwrap();
    let file = current.snapshot.into_file();
    let forged_destination = snapshot::SnapshotFile::verified(file, header, bytes, limits);
    let initial_dir = tempdir().unwrap();
    let initial_receiver =
        SqliteStore::create_empty_member(initial_dir.path().join("store.db"), initial)
            .await
            .unwrap();
    assert_eq!(
        snapshot::install(
            &initial_receiver.database,
            current.meta.clone(),
            forged_destination
        )
        .await
        .err()
        .unwrap()
        .to_string(),
        "snapshot belongs to another installation or epoch",
    );
    assert_eq!(initial_receiver.health().await.unwrap().last_applied, None);
    assert!(snapshot::current(&initial_receiver.database)
        .await
        .unwrap()
        .is_none());
    initial_receiver.shutdown().await.unwrap();

    let mut current = snapshot::build(&receiver).await.unwrap();
    let duplicate = copy_snapshot(&mut current.snapshot);
    snapshot::install(&receiver, current.meta, duplicate)
        .await
        .unwrap();
    let mut rebuilt = snapshot::build(&receiver).await.unwrap();
    assert_same_snapshot(&mut current.snapshot, &mut rebuilt.snapshot);
    receiver.close().await.unwrap();
    let receiver = reopen_next().unwrap();
    receiver
        .run(|handle| {
            Rows::new(&handle.connection, None)
                .put(RecordKey::Subject(Subject::Installation), Record::Pruned)
        })
        .await
        .unwrap();
    let mut incomplete = snapshot::build(&receiver).await.unwrap();
    assert_eq!(
        snapshot::validate(&mut incomplete.snapshot, next, limits)
            .err()
            .unwrap()
            .to_string(),
        "snapshot committed epoch does not match snapshot identity"
    );
    receiver.close().await.unwrap();
}

#[tokio::test]
async fn normal_entries_cannot_write_or_prune_epoch() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = create(&path).await;
    let command = initialise(store.identity());
    let epoch_record = Record::InstallationEpoch(2);
    let mut forged = serde_json::to_value(&command).unwrap();
    forged["command"]["mutation"] =
        serde_json::json!({ "kind": "set_installation_epoch", "epoch": 2 });
    assert!(serde_json::from_value::<crate::raft::Prepared>(forged).is_err());
    let first = store.propose(command.clone()).await.unwrap();
    assert!(matches!(
        first,
        Outcome::V1(Applied::Resource(Resource::Node(_)))
    ));
    assert_eq!(
        store.propose(command).await.unwrap(),
        Outcome::V1(Applied::Empty)
    );
    store
        .database
        .run(move |handle| {
            let mut rows = Rows::new(&handle.connection, None);
            assert_eq!(
                rows.put(RecordKey::InstallationEpoch, epoch_record.clone()),
                Err(StoreError::Corrupt)
            );
            assert_eq!(
                rows.put(RecordKey::InstallationEpoch, Record::Pruned),
                Err(StoreError::Corrupt)
            );
            assert_eq!(
                rows.put(RecordKey::Subject(Subject::Installation), epoch_record),
                Err(StoreError::Corrupt)
            );
            assert_eq!(rows.get(&RecordKey::InstallationEpoch)?, None);
            Ok(())
        })
        .await
        .unwrap();
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn committed_forwarded_entry_requires_the_installation_epoch() {
    use crate::raft::{Backend, Entry, LogId, Payload, Prepared, Vote};
    use openraft::{storage::RaftStateMachine, vote::RaftLeaderId};

    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let marker = store.marker();
    store.shutdown().await.unwrap();
    let db = Database::open(path, OpenMode::Existing(marker.into()), false).unwrap();
    let read = |handle: &mut crate::database::Handle| {
        let rows = Rows::new(&handle.connection, None);
        Ok((
            crate::raft::last_applied(&handle.connection)?
                .unwrap()
                .index,
            canaveral_domain::persistence::installation_row(&rows)?
                .unwrap()
                .name,
        ))
    };
    let (index, before) = db.run(read).await.unwrap();
    let peer = crate::replication::PeerIdentity {
        installation_id: marker.installation_id,
        node_id: marker.node_id,
        incarnation: 1,
        epoch: marker.epoch,
    };
    let leader = Vote::new_committed(7, peer.node_id)
        .leader_id()
        .to_committed();
    let mut backend = Backend(db.clone());
    for (offset, origin, expected) in [
        (
            1,
            crate::replication::PeerIdentity { epoch: 2, ..peer },
            before.clone(),
        ),
        (
            2,
            crate::replication::PeerIdentity {
                installation_id: Uuid::new_v4(),
                ..peer
            },
            before,
        ),
        (3, peer, edit_name(1)),
    ] {
        let entry = Entry {
            log_id: LogId::new(leader, index + offset),
            payload: Payload::Normal(Prepared::Command {
                command: Box::new(edit(1)),
                forwarded_by: Some(origin),
            }),
        };
        backend
            .apply(stream::iter([Ok((entry, None))]))
            .await
            .unwrap();
        assert_eq!(db.run(read).await.unwrap(), (index + offset, expected));
    }
    db.run(|handle| {
        write_fixture_epoch(&handle.connection, Some(2));
        Ok(())
    })
    .await
    .unwrap();
    let entry = Entry {
        log_id: LogId::new(leader, index + 4),
        payload: Payload::Blank,
    };
    assert!(backend
        .apply(stream::iter([Ok((entry, None))]))
        .await
        .is_err());
    assert_eq!(db.run(read).await.unwrap(), (index + 3, edit_name(1)));
    db.close().await.unwrap();
}

#[tokio::test]
async fn protected_inventory_and_loss_observations_require_the_current_epoch() {
    let dir = tempdir().unwrap();
    let (store, sequence) = protected_store(&dir.path().join("store.db")).await;
    assert_eq!(
        store
            .propose(sequence.admit(AT, protected_operation(4)))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let node = sequence.admission.execution.node;
    let (hosts, _, _) = store.loss_detector_state().await.unwrap();
    assert!(hosts.iter().any(|host| host.node == node));
    store
        .database
        .run(move |handle| {
            let rows = Rows::new(&handle.connection, None);
            assert!(rows.has_active_protected_execution(node)?);
            write_fixture_epoch(&handle.connection, Some(2));
            assert!(!rows.has_active_protected_execution(node)?);
            Ok(())
        })
        .await
        .unwrap();
    assert!(matches!(
        store.loss_detector_state().await,
        Err(StoreError::Corrupt)
    ));
    store
        .database
        .run(|handle| {
            write_fixture_epoch(&handle.connection, None);
            Ok(())
        })
        .await
        .unwrap();
    store.shutdown().await.unwrap();
}
