//! The old-reader gate for service volume destinations.

use super::epoch::set_fixture_epoch;
use super::*;
use crate::format::{
    before_volume_destinations as before_gate, ALPN, RAFT_FORMAT, SCHEMA_VERSION, SNAPSHOT_FORMAT,
    VM_DISPATCH_ALPN,
};
use std::io::{Read, Seek};

/// What a binary from before the gate does with a store's schema: the same
/// check as this build's, against its own newest schema.
fn earlier_binary_opens(version: u32) -> Result<(), OpenError> {
    database::require_supported_schema(version, before_gate::SCHEMA_VERSION)
}

/// What a binary from before the gate does with a snapshot or an offered
/// protocol: it accepts only its exact marker and its own ALPNs.
fn earlier_binary_installs(image: &[u8]) -> bool {
    image.starts_with(before_gate::SNAPSHOT_FORMAT.as_bytes())
}

fn earlier_binary_negotiates(offered: &[u8]) -> bool {
    offered == before_gate::ALPN || offered == before_gate::VM_DISPATCH_ALPN
}

#[test]
fn the_formats_change_together_at_the_old_reader_gate() {
    assert_eq!(SCHEMA_VERSION, before_gate::SCHEMA_VERSION + 1);
    assert_ne!(SNAPSHOT_FORMAT, before_gate::SNAPSHOT_FORMAT);
    assert_eq!(SNAPSHOT_FORMAT.len(), before_gate::SNAPSHOT_FORMAT.len());
    for offered in [ALPN, VM_DISPATCH_ALPN] {
        assert!(!earlier_binary_negotiates(offered));
    }
    // Older entries remain readable. The schema prevents old readers.
    assert_eq!(RAFT_FORMAT, 47);
    assert_eq!(
        earlier_binary_opens(SCHEMA_VERSION),
        Err(OpenError::NewerSchema {
            found: SCHEMA_VERSION,
            supported: before_gate::SCHEMA_VERSION,
        })
    );
}

/// Every store this build writes, including one that has moved to a new
/// epoch, is at the gated schema, and every image it builds carries the
/// gated marker. Earlier binaries refuse both before reading any state.
#[tokio::test]
async fn an_earlier_binary_refuses_a_store_and_snapshot_of_a_new_epoch() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let next = StoreMarker {
        epoch: 2,
        ..store.marker()
    };
    store.shutdown().await.unwrap();
    set_fixture_epoch(&path, 2, Some(2));
    let reopened = Database::open(path.clone(), OpenMode::Existing(next.into()), false).unwrap();
    let mut image = snapshot::build(&reopened).await.unwrap();
    reopened.close().await.unwrap();

    let version: u32 = Connection::open(&path)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert!(matches!(
        earlier_binary_opens(version),
        Err(OpenError::NewerSchema { .. })
    ));

    let mut bytes = Vec::new();
    image.snapshot.rewind().unwrap();
    image.snapshot.read_to_end(&mut bytes).unwrap();
    assert!(bytes.starts_with(SNAPSHOT_FORMAT.as_bytes()));
    assert!(!earlier_binary_installs(&bytes));
}

/// A pre-upgrade edit was rejected because the field was unknown. Losing
/// the applied rows must not turn it into a successful request on restart.
#[tokio::test]
async fn service_volume_edits_replay_the_rule_of_the_original_entry() {
    use super::project_roles::{
        copy_closed, create_service, keep_only_the_log, seed_project, set_schema,
    };
    use canaveral_domain::{PermanentConfig, ServiceVolumeRef};

    let dir = tempdir().unwrap();
    let path = |name| {
        let parent = dir.path().join(name);
        fs::create_dir(&parent).unwrap();
        parent.join("store.db")
    };
    let (source, lost, replay) = (path("source"), path("lost"), path("replay"));
    let store = create(&source).await;
    bootstrap(&store).await;
    let project = seed_project(&store).await;
    let mut create = create_service(project, 820);
    let Mutation::CreatePermanent {
        object,
        spec,
        manager,
    } = &mut create
    else {
        unreachable!()
    };
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    service.containers[0].volumes.push(ServiceVolumeRef {
        id: Uuid::from_u128(841),
        destination: None,
    });
    let mut containers = service.containers.clone();
    containers[0].volumes[0].destination = Some("/data".into());
    let patch = Mutation::EditPermanent {
        object: *object,
        manager: *manager,
        patch: serde_json::json!({"workload":{"config":{"containers":containers}}}),
    };
    let created = store
        .propose(command(operator(), 8100, None, create))
        .await
        .unwrap();
    let Outcome::V1(Applied::Resource(Resource::Permanent(original))) = created else {
        panic!("service was refused")
    };
    let edit = |seq| command(operator(), seq, Some(original.version), patch.clone());
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&source, &lost);
    copy_closed(&source, &replay);

    // Schema 58 stored a raw patch inside the owners_build envelope.
    let store = SqliteStore::open(&source, marker).await.unwrap();
    let old = serde_json::json!({"owners_build":{"command":edit(8101)}});
    let entry: crate::raft::Prepared = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(&entry).unwrap(), old);
    let outcome = store.raft.client_write(entry).await.unwrap().data.unwrap();
    assert_eq!(outcome, Applied::Rejected(ErrorCode::InvalidRequest).into());
    let rejected = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    keep_only_the_log(&lost, &source);
    set_schema(&lost, before_gate::SCHEMA_VERSION);
    let store = SqliteStore::open(&lost, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, rejected);
    let changed = store.propose(edit(8102)).await.unwrap();
    let Outcome::V1(Applied::Resource(Resource::Permanent(updated))) = changed else {
        panic!("new edit was refused")
    };
    assert_eq!(updated.generation, original.generation + 1);
    let PermanentConfig::Service(service) = updated.spec.workload else {
        unreachable!()
    };
    assert_eq!(service.containers, containers);
    let accepted = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    // With only the initial rows and both entries, the result is identical.
    keep_only_the_log(&replay, &lost);
    let store = SqliteStore::open(&replay, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, accepted);
    store.shutdown().await.unwrap();
}
