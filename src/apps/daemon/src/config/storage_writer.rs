//! Exercise writer grants and the storage host against one committed store.
//! Both service slots share the same simulated mount point.

use super::{apply, commit, Fake, FakeVolumes, Fixture, Root, BLOCK};
use crate::storage_host::{
    ServiceVolumeAction::{Prepare, Release},
    ServiceVolumeDriver, ServiceVolumeSlot,
    ServiceVolumeStep::{Pending, Ready, Rejected, Released},
    VolumeFault,
};
use canaveral_domain::*;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

impl ServiceVolumeDriver for FakeVolumes {
    type Holder = (PermanentWork, Option<Self::Mount>);
    type Mount = Arc<Mutex<Option<PermanentWork>>>;

    fn acquire_writer(
        &self,
        node: NodeActor,
        work: PermanentWork,
        object: Object,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<Self::Holder, VolumeFault> {
        assert_eq!(node, work.node());
        assert_eq!(floor.volume_id, volume_engine_id(object));
        assert_eq!(floor.copy_id, copy.id);
        assert!(floor.attach_authorized);
        let dispatch = copy.dispatch.unwrap();
        assert_eq!(dispatch.consumer, Some(work));
        assert_eq!(dispatch.engine_consumer, volume_consumer_id(work));
        Ok((work, None))
    }

    fn mount_writer(
        &self,
        (work, binding): &mut Self::Holder,
        mount: &Self::Mount,
    ) -> Result<(), VolumeFault> {
        assert!(binding.is_none());
        assert_eq!(mount.lock().unwrap().replace(*work), None);
        *binding = Some(Arc::clone(mount));
        Ok(())
    }

    fn verify_mount(&self, (work, binding): &Self::Holder) -> Result<(), VolumeFault> {
        assert_eq!(*binding.as_ref().unwrap().lock().unwrap(), Some(*work));
        Ok(())
    }

    fn release_writer(
        &self,
        _: NodeActor,
        (work, binding): &mut Self::Holder,
        copy: &VolumeCopy,
        _: VolumeEngineFloor,
    ) -> Result<(), VolumeFault> {
        let dispatch = copy.dispatch.unwrap();
        assert_eq!(dispatch.consumer, Some(*work));
        assert!(dispatch.proof_id.is_some());
        let mount = binding.take().unwrap();
        assert_eq!(mount.lock().unwrap().take(), Some(*work));
        Ok(())
    }
}

async fn internal(f: &Fixture, kind: QueryKind) -> View {
    f.store
        .read(Query {
            actor: Actor::Internal,
            at: 1,
            kind,
        })
        .await
        .unwrap()
        .unwrap()
        .value
}

async fn permit(f: &Fixture, id: u128) -> PermanentWork {
    let node = f.node;
    let object = Object {
        collection: Collection::Permanent {
            project: f.object.collection.project().unwrap(),
            resource_kind: PermanentKind::Service,
        },
        id: Uuid::from_u128(id),
    };
    let spec = serde_json::from_value(serde_json::json!({
        "schemaVersion": 1, "name": format!("service-{id}"),
        "workload": { "kind": "service", "config": {
            "replicas": 1, "architecture": "aarch64",
            "containers": [{
                "name": "main", "image": {"id": Uuid::from_u128(50)}, "ports": [],
                "resources": {"cpuMillicores": 10, "memoryBytes": 0, "diskBytes": BLOCK, "gpuMemoryBytes": 0},
                "restartPolicy": "always", "volumes": [{"id": f.object.id}], "secrets": []
            }]
        }}
    })).unwrap();
    commit(
        &f.store,
        f.owner,
        Mutation::CreatePermanent {
            object,
            spec,
            manager: PermanentManager::Direct,
        },
        None,
    )
    .await;
    let View::CapacityLedger(ledger) = internal(f, QueryKind::CapacityLedger { node }).await else {
        panic!("missing capacity ledger");
    };
    commit(
        &f.store,
        Actor::Node(node),
        Mutation::AssignPermanent {
            object,
            replica: 0,
            generation: 1,
            node,
            expected_revision: ledger.revision,
        },
        None,
    )
    .await;
    let Applied::PermanentPermit(permit) = commit(
        &f.store,
        Actor::Node(node),
        Mutation::PermitPermanentReport {
            object,
            replica: 0,
            generation: 1,
            node,
        },
        None,
    )
    .await
    else {
        panic!("missing service permit");
    };
    PermanentWork {
        object,
        replica: 0,
        permit,
    }
}

#[tokio::test]
async fn service_writer_changes_only_after_committed_stop_and_detach() {
    let f = Fixture::new().await;
    let View::Resource(Resource::Node(node)) = internal(
        &f,
        QueryKind::LocalNode {
            node_id: f.node.node_id,
        },
    )
    .await
    else {
        panic!("missing local node");
    };
    let mut roles = node.cluster.roles;
    roles.host.insert(HostRole::Container);
    let mut budgets = node.cluster.budgets;
    budgets.permanent.cpu_millicores = 100;
    budgets.permanent.disk_bytes = 2 * BLOCK;
    commit(
        &f.store,
        f.owner,
        Mutation::ConfigureNode {
            node: f.node,
            name: None,
            roles: Some(roles),
            tenancy: None,
            budgets: Some(budgets),
        },
        Some(node.version),
    )
    .await;
    let mut host = Fake(FakeVolumes::default()).host(f.node);
    f.provision(&mut host).await;
    let first = permit(&f, 30).await;
    let second = permit(&f, 31).await;
    let mut live = ServiceVolumeSlot::new(first, f.object.id).unwrap();
    let mut competing = ServiceVolumeSlot::new(second, f.object.id).unwrap();
    let mount = Arc::new(Mutex::new(None));
    let actor = Actor::Node(f.node);
    let grant = |work| {
        apply(
            &f.store,
            actor,
            Mutation::GrantVolumeAttachments { work },
            None,
        )
    };
    assert_eq!(grant(first).await, Applied::Empty);
    assert!(matches!(
        host.service_volume(&f.store, &mut live, Prepare(&mount))
            .await
            .unwrap(),
        Pending
    ));
    assert_eq!(
        grant(second).await,
        Applied::Rejected(ErrorCode::VolumeWriterBusy)
    );
    assert!(matches!(
        host.service_volume(&f.store, &mut competing, Prepare(&mount))
            .await
            .unwrap(),
        Rejected(ErrorCode::VolumeWriterBusy)
    ));
    let ready = host
        .service_volume(&f.store, &mut live, Prepare(&mount))
        .await
        .unwrap();
    assert!(matches!(ready, Ready((work, _)) if *work == first));
    assert!(matches!(
        host.service_volume(&f.store, &mut live, Release)
            .await
            .unwrap(),
        Rejected(ErrorCode::VolumeNotReady)
    ));
    assert_eq!(*mount.lock().unwrap(), Some(first));

    commit(
        &f.store,
        actor,
        Mutation::ReportPermanent {
            object: first.object,
            report: ReplicaReport {
                permit_id: first.permit.id,
                replica: first.replica,
                generation: first.generation(),
                sequence: 1,
                exits: 0,
                restarts: 0,
                state: ReplicaState::Stopped,
                stop_evidence: Some(StopEvidence::AbsenceConfirmed),
            },
        },
        None,
    )
    .await;
    assert_eq!(
        grant(second).await,
        Applied::Rejected(ErrorCode::VolumeWriterBusy)
    );
    assert!(matches!(
        host.service_volume(&f.store, &mut live, Release)
            .await
            .unwrap(),
        Pending
    ));
    assert!(matches!(
        host.service_volume(&f.store, &mut live, Release)
            .await
            .unwrap(),
        Released
    ));
    assert_eq!(*mount.lock().unwrap(), None);
    assert_eq!(grant(second).await, Applied::Empty);
    assert!(matches!(
        host.service_volume(&f.store, &mut competing, Prepare(&mount))
            .await
            .unwrap(),
        Pending
    ));
    let ready = host
        .service_volume(&f.store, &mut competing, Prepare(&mount))
        .await
        .unwrap();
    assert!(matches!(ready, Ready((work, _)) if *work == second));
    let stale = host
        .service_volume(&f.store, &mut live, Prepare(&mount))
        .await
        .unwrap();
    assert!(matches!(stale, Rejected(ErrorCode::VolumeWriterBusy)));
    assert_eq!(*mount.lock().unwrap(), Some(second));
}
