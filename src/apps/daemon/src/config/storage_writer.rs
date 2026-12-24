//! Exercise writer grants and the storage host against one committed store.
//! Each volume has one simulated mount shared by all competing slots.

use super::{apply, commit, Fake, FakeVolumes, Fixture, Root, BLOCK};
use crate::storage_host::{
    ServiceVolumeAction::{Prepare, Release},
    ServiceVolumeDriver, ServiceVolumeSlot,
    ServiceVolumeStep::{Held, Pending, Ready, Rejected, Released},
    VolumeFault, VolumeHold,
};
use canaveral_container::{launch, AttachmentId, MemberName, VolumeMount};
use canaveral_domain::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

type Mounts = Arc<Mutex<BTreeMap<Uuid, PermanentWork>>>;

impl ServiceVolumeDriver for FakeVolumes {
    type Holder = (PermanentWork, Uuid, Option<Mounts>);
    type Mount = Mounts;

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
        Ok((work, object.id, None))
    }

    fn mount_writer(
        &self,
        (work, id, binding): &mut Self::Holder,
        mount: &Self::Mount,
    ) -> Result<(), VolumeFault> {
        assert!(binding.is_none());
        assert_eq!(mount.lock().unwrap().insert(*id, *work), None);
        *binding = Some(Arc::clone(mount));
        Ok(())
    }

    fn verify_mount(&self, (work, id, binding): &Self::Holder) -> Result<(), VolumeFault> {
        if binding.as_ref().unwrap().lock().unwrap().get(id) == Some(work) {
            Ok(())
        } else {
            Err(VolumeFault::Behind)
        }
    }

    fn release_writer(
        &self,
        _: NodeActor,
        (work, id, binding): &mut Self::Holder,
        copy: &VolumeCopy,
        _: VolumeEngineFloor,
    ) -> Result<(), VolumeFault> {
        let dispatch = copy.dispatch.unwrap();
        assert_eq!(dispatch.consumer, Some(*work));
        assert!(dispatch.proof_id.is_some());
        let mount = binding.take().unwrap();
        assert_eq!(mount.lock().unwrap().remove(id), Some(*work));
        Ok(())
    }
}

async fn read(f: &Fixture, actor: Actor, kind: QueryKind) -> View {
    f.store
        .read(Query { actor, at: 1, kind })
        .await
        .unwrap()
        .unwrap()
        .value
}

async fn permit(f: &Fixture, id: u128, member: &str, volumes: serde_json::Value) -> PermanentWork {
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
                "name": member, "image": {"id": Uuid::from_u128(50)}, "ports": [],
                "resources": {"cpuMillicores": 10, "memoryBytes": 0, "diskBytes": BLOCK, "gpuMemoryBytes": 0},
                "restartPolicy": "always", "volumes": volumes, "secrets": []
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
    let View::CapacityLedger(ledger) =
        read(f, Actor::Internal, QueryKind::CapacityLedger { node }).await
    else {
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

async fn service_host() -> Fixture {
    let f = Fixture::new().await;
    let View::Resource(Resource::Node(node)) = read(
        &f,
        Actor::Internal,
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
    f
}

async fn stop(f: &Fixture, work: PermanentWork) {
    commit(
        &f.store,
        Actor::Node(f.node),
        Mutation::ReportPermanent {
            object: work.object,
            report: ReplicaReport {
                permit_id: work.permit.id,
                replica: work.replica,
                generation: work.generation(),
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
}

#[tokio::test]
async fn service_writer_changes_only_after_committed_stop_and_detach() {
    writer_handoff(false).await;
}

#[tokio::test]
async fn a_delayed_release_confirmation_leaves_the_replacement_writer_alone() {
    writer_handoff(true).await;
}

async fn writer_handoff(delayed: bool) {
    let f = service_host().await;
    let mut host = Fake(FakeVolumes::default()).host(f.node);
    f.provision(&mut host).await;
    let volumes = serde_json::json!([{"id": f.object.id}]);
    let first = permit(&f, 30, "main", volumes.clone()).await;
    let second = permit(&f, 31, "main", volumes).await;
    let mut live = ServiceVolumeSlot::new(first, f.object.id).unwrap();
    let mut competing = ServiceVolumeSlot::new(second, f.object.id).unwrap();
    let mount = Mounts::default();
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
    assert!(matches!(ready, Ready((work, _, _)) if *work == first));
    assert!(matches!(
        host.service_volume(&f.store, &mut live, Release)
            .await
            .unwrap(),
        Rejected(ErrorCode::VolumeNotReady)
    ));
    assert_eq!(mount.lock().unwrap().get(&f.object.id), Some(&first));

    stop(&f, first).await;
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
    if !delayed {
        assert!(matches!(
            host.service_volume(&f.store, &mut live, Release)
                .await
                .unwrap(),
            Released
        ));
    }
    assert!(mount.lock().unwrap().is_empty());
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
    assert!(matches!(ready, Ready((work, _, _)) if *work == second));
    if delayed {
        // The replacement acquired a new epoch before the old executor
        // returned to observe its committed detach.
        assert!(matches!(
            host.service_volume(&f.store, &mut live, Release)
                .await
                .unwrap(),
            Released
        ));
    }
    let stale = host
        .service_volume(&f.store, &mut live, Prepare(&mount))
        .await
        .unwrap();
    assert!(matches!(stale, Rejected(ErrorCode::VolumeWriterBusy)));
    assert_eq!(mount.lock().unwrap().get(&f.object.id), Some(&second));
}

fn never_bind(
    _: &<FakeVolumes as ServiceVolumeDriver>::Holder,
    _: &MemberName,
    _: &str,
) -> Result<VolumeMount, VolumeFault> {
    panic!("cannot bind a partial or unverified set")
}

#[tokio::test]
async fn service_volume_set_checks_guest_paths_and_member_names_before_mounting() {
    for (name, destination) in [("main", None), ("1main", Some("/data"))] {
        let f = service_host().await;
        let mut host = Fake(FakeVolumes::default()).host(f.node);
        f.provision(&mut host).await;
        let mut volume = serde_json::json!({"id": f.object.id});
        if let Some(path) = destination {
            volume["destination"] = path.into();
        }
        let work = permit(&f, 30, name, serde_json::json!([volume])).await;
        commit(
            &f.store,
            Actor::Node(f.node),
            Mutation::GrantVolumeAttachments { work },
            None,
        )
        .await;
        let mut slots = [ServiceVolumeSlot::new(work, f.object.id).unwrap()];
        let mounts = Mounts::default();
        let result = host
            .prepare_service_bindings(&f.store, work, &mut slots, &mounts, never_bind)
            .await
            .unwrap();
        if destination.is_none() {
            assert!(matches!(result, Held(VolumeHold::Attachment)));
        } else {
            assert!(matches!(result, Rejected(ErrorCode::InvalidRequest)));
        }
        assert!(mounts.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn service_volume_set_binds_only_verified_writers_for_the_committed_permit() {
    let f = service_host().await;
    let mut host = Fake(FakeVolumes::default()).host(f.node);
    f.provision(&mut host).await;
    let data = f.object.id;
    let cache = Uuid::from_u128(21);
    let object = volume_object(f.object.collection.project().unwrap(), cache);
    commit(
        &f.store,
        f.owner,
        Mutation::CreateVolume {
            object,
            spec: VolumeSpec {
                size_bytes: 2 * BLOCK,
                placement: VolumePlacement::Scheduled,
            },
        },
        None,
    )
    .await;
    assert!(matches!(
        host.allocate(&f.store, object).await.unwrap(),
        super::StorageStep::Allocated { .. }
    ));
    assert!(matches!(
        host.step(&f.store, object).await.unwrap(),
        super::StorageStep::Reported {
            event: VolumeEvent::Provisioned { .. },
            ..
        }
    ));
    let work = permit(
        &f,
        30,
        "main",
        serde_json::json!([
            {"id": data, "destination": "/data"}, {"id": cache, "destination": "/cache"}
        ]),
    )
    .await;
    commit(
        &f.store,
        Actor::Node(f.node),
        Mutation::GrantVolumeAttachments { work },
        None,
    )
    .await;
    let slot = |work, id| ServiceVolumeSlot::new(work, id).unwrap();
    let mounts = Mounts::default();
    let mut slots = [slot(work, cache), slot(work, data)];

    // Neither a missing slot nor a repeated one authorizes even the first mount.
    for mut incomplete in [
        vec![slot(work, data)],
        vec![slot(work, cache), slot(work, cache)],
    ] {
        assert!(matches!(
            host.prepare_service_bindings(&f.store, work, &mut incomplete, &mounts, never_bind)
                .await
                .unwrap(),
            Held(VolumeHold::Attachment)
        ));
    }
    let mut stale = work;
    stale.permit.id += 1;
    let mut mixed = [slot(work, data), slot(stale, cache)];
    assert!(matches!(
        host.prepare_service_bindings(&f.store, work, &mut mixed, &mounts, never_bind)
            .await
            .unwrap(),
        Rejected(ErrorCode::PermanentReportStale)
    ));
    assert!(mounts.lock().unwrap().is_empty());

    // One writer's report already committed. Waiting for the entire replica
    // on that first slot must not starve the second writer.
    assert!(matches!(
        host.service_volume(&f.store, &mut slots[0], Prepare(&mounts))
            .await
            .unwrap(),
        Pending
    ));
    assert!(matches!(
        host.prepare_service_bindings(&f.store, work, &mut slots, &mounts, never_bind)
            .await
            .unwrap(),
        Pending
    ));
    assert_eq!(
        *mounts.lock().unwrap(),
        BTreeMap::from([(data, work), (cache, work)])
    );
    assert_eq!(mounts.lock().unwrap().remove(&data), Some(work));
    assert!(matches!(
        host.prepare_service_bindings(&f.store, work, &mut slots, &mounts, never_bind)
            .await
            .unwrap(),
        Held(VolumeHold::Fault(VolumeFault::Behind))
    ));
    mounts.lock().unwrap().insert(data, work);

    // Committed reports alone never reconstruct the lost live holders.
    let mut empty = [slot(work, cache), slot(work, data)];
    assert!(matches!(
        host.prepare_service_bindings(&f.store, work, &mut empty, &mounts, never_bind)
            .await
            .unwrap(),
        Held(VolumeHold::Attachment)
    ));

    let bind = |(owner, id, _): &<FakeVolumes as ServiceVolumeDriver>::Holder,
                member: &MemberName,
                path: &str| {
        assert_eq!(*owner, work);
        assert_eq!(member.as_str(), "main");
        Ok(VolumeMount {
            attachment: AttachmentId((*id).try_into().unwrap()),
            destination: path.into(),
            read_only: false,
        })
    };
    // Failing on the second directory returns no usable subset. The next
    // attempt must reuse the live writers, never mount either one twice.
    let mut attempted = Vec::new();
    let failed = host
        .prepare_service_bindings(
            &f.store,
            work,
            &mut slots,
            &mounts,
            |holder, member, path| {
                attempted.push(holder.1);
                if holder.1 == data {
                    return Err(VolumeFault::Busy);
                }
                bind(holder, member, path)
            },
        )
        .await
        .unwrap();
    assert!(matches!(failed, Held(VolumeHold::Fault(VolumeFault::Busy))));
    assert_eq!(attempted, [cache, data]);

    let Ready(bindings) = host
        .prepare_service_bindings(&f.store, work, &mut slots, &mounts, bind)
        .await
        .unwrap()
    else {
        panic!("both writers should be ready");
    };
    for (id, path) in [(data, "/data"), (cache, "/cache")] {
        assert_eq!(
            bindings[&id].attachment,
            AttachmentId(id.try_into().unwrap())
        );
        assert_eq!(bindings[&id].destination, path);
    }
    let View::PermanentExecution(view) = read(
        &f,
        Actor::Node(f.node),
        QueryKind::PermanentExecution {
            object: work.object,
            replica: work.replica,
        },
    )
    .await
    else {
        panic!("missing service execution");
    };
    let PermanentConfig::Service(service) = &view.resource.spec.workload else {
        panic!("missing service")
    };
    let swapped = BTreeMap::from([
        (data, bindings[&cache].clone()),
        (cache, bindings[&data].clone()),
    ]);
    assert!(matches!(
        launch::replica_spec_with_volumes(service, &BTreeMap::new(), 64, swapped),
        Err(launch::LaunchRefusal::AttachedInputs)
    ));
    // The correct bindings pass the runner's input gate. No image is
    // pulled or executed by this fixture.
    assert!(matches!(
        launch::replica_spec_with_volumes(service, &BTreeMap::new(), 64, bindings),
        Err(launch::LaunchRefusal::ImageMissing(id)) if id == service.containers[0].image.id
    ));

    stop(&f, work).await;
    assert!(matches!(
        host.prepare_service_bindings(&f.store, work, &mut slots, &mounts, never_bind)
            .await
            .unwrap(),
        Rejected(ErrorCode::PermanentReportStale)
    ));
    for slot in &mut slots {
        assert!(matches!(
            host.service_volume(&f.store, slot, Release).await.unwrap(),
            Pending
        ));
        assert!(matches!(
            host.service_volume(&f.store, slot, Release).await.unwrap(),
            Released
        ));
    }
    assert!(mounts.lock().unwrap().is_empty());
}
