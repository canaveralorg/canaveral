//! Exercise writer grants and the storage host against one committed store.
//! Each volume has one simulated mount shared by all competing slots.

use super::{apply, commit, Fake, FakeVolumes, Fixture, Root, BLOCK};
use crate::storage_host::{
    ServiceVolumeAction::{Prepare, Release},
    ServiceVolumeDriver, ServiceVolumeSet, ServiceVolumeSlot,
    ServiceVolumeStep::{Held, Pending, Ready, Rejected, Released},
    VolumeFault, VolumeHold,
};
use canaveral_container::{launch, AttachmentId, MemberName, VolumeMount};
use canaveral_domain::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[path = "storage_volume_discovery.rs"]
mod discovery;

#[derive(Default)]
pub struct SimulatedMounts {
    writers: Mutex<BTreeMap<Uuid, PermanentWork>>,
    busy: Mutex<Option<Uuid>>,
}

type Mounts = Arc<SimulatedMounts>;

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
        assert_eq!(mount.writers.lock().unwrap().insert(*id, *work), None);
        *binding = Some(Arc::clone(mount));
        Ok(())
    }

    fn verify_mount(&self, (work, id, binding): &Self::Holder) -> Result<(), VolumeFault> {
        if binding.as_ref().unwrap().writers.lock().unwrap().get(id) == Some(work) {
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
        if *binding.as_ref().unwrap().busy.lock().unwrap() == Some(*id) {
            return Err(VolumeFault::Busy);
        }
        let mount = binding.take().unwrap();
        assert_eq!(mount.writers.lock().unwrap().remove(id), Some(*work));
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
    let object = create_service(f, id, member, volumes).await;
    local_permit(f, object).await
}

async fn create_service(f: &Fixture, id: u128, member: &str, volumes: serde_json::Value) -> Object {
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
    object
}

async fn local_permit(f: &Fixture, object: Object) -> PermanentWork {
    let node = f.node;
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
    assert_eq!(
        mount.writers.lock().unwrap().get(&f.object.id),
        Some(&first)
    );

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
    assert!(mount.writers.lock().unwrap().is_empty());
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
    assert_eq!(
        mount.writers.lock().unwrap().get(&f.object.id),
        Some(&second)
    );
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
        let mut set = ServiceVolumeSet::new(
            work,
            vec![ServiceVolumeSlot::new(work, f.object.id).unwrap()],
        );
        let mounts = Mounts::default();
        let result = host
            .prepare_service_bindings(&f.store, &mut set, &mounts, never_bind)
            .await
            .unwrap();
        if destination.is_none() {
            assert!(matches!(result, Held(VolumeHold::Attachment)));
        } else {
            assert!(matches!(result, Rejected(ErrorCode::InvalidRequest)));
        }
        // A grant can predate validation of the launch inputs. The domain
        // requires the permit to end even when no writer was dispatched.
        let never_bound = |_| panic!("no directory was pinned");
        assert!(matches!(
            host.release_service_bindings(&f.store, &mut set, never_bound)
                .await
                .unwrap(),
            Rejected(ErrorCode::VolumeWriterBusy)
        ));
        stop(&f, work).await;
        assert!(matches!(
            host.release_service_bindings(&f.store, &mut set, never_bound)
                .await
                .unwrap(),
            Released
        ));
        let View::VolumeCopy {
            copy: Some(copy), ..
        } = read(
            &f,
            Actor::Node(f.node),
            QueryKind::VolumeCopy { object: f.object },
        )
        .await
        else {
            panic!("missing unmounted copy");
        };
        assert!(copy.attachment.is_none());
        assert!(mounts.writers.lock().unwrap().is_empty());
    }
}

async fn two_volumes(
    member: &str,
) -> (
    Fixture,
    super::StorageHost<FakeVolumes>,
    PermanentWork,
    Uuid,
) {
    let (f, host, object, cache) = provision_pair(member).await;
    let work = local_permit(&f, object).await;
    commit(
        &f.store,
        Actor::Node(f.node),
        Mutation::GrantVolumeAttachments { work },
        None,
    )
    .await;
    (f, host, work, cache)
}

async fn provision_pair(member: &str) -> (Fixture, super::StorageHost<FakeVolumes>, Object, Uuid) {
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
    let service = create_service(
        &f,
        30,
        member,
        serde_json::json!([
            {"id": data, "destination": "/data"}, {"id": cache, "destination": "/cache"}
        ]),
    )
    .await;
    (f, host, service, cache)
}

#[tokio::test]
async fn service_volume_set_binds_only_verified_writers_for_the_committed_permit() {
    let (f, mut host, work, cache) = two_volumes("main").await;
    let data = f.object.id;
    let slot = |work, id| ServiceVolumeSlot::new(work, id).unwrap();
    let mounts = Mounts::default();

    // Neither a missing slot nor a repeated one authorizes even the first mount.
    for slots in [
        vec![slot(work, data)],
        vec![slot(work, cache), slot(work, cache)],
    ] {
        let mut incomplete = ServiceVolumeSet::new(work, slots);
        assert!(matches!(
            host.prepare_service_bindings(&f.store, &mut incomplete, &mounts, never_bind)
                .await
                .unwrap(),
            Held(VolumeHold::Attachment)
        ));
        assert!(matches!(
            host.release_service_bindings(&f.store, &mut incomplete, |_| panic!("unchecked set"))
                .await
                .unwrap(),
            Held(VolumeHold::Attachment)
        ));
    }
    let mut stale = work;
    stale.permit.id += 1;
    let mut mixed = ServiceVolumeSet::new(work, vec![slot(work, data), slot(stale, cache)]);
    assert!(matches!(
        host.prepare_service_bindings(&f.store, &mut mixed, &mounts, never_bind)
            .await
            .unwrap(),
        Rejected(ErrorCode::PermanentReportStale)
    ));
    assert!(mounts.writers.lock().unwrap().is_empty());

    // One writer's report already committed. Waiting for the entire replica
    // on that first slot must not starve the second writer.
    let mut first = slot(work, cache);
    assert!(matches!(
        host.service_volume(&f.store, &mut first, Prepare(&mounts))
            .await
            .unwrap(),
        Pending
    ));
    let mut set = ServiceVolumeSet::new(work, vec![first, slot(work, data)]);
    assert!(matches!(
        host.prepare_service_bindings(&f.store, &mut set, &mounts, never_bind)
            .await
            .unwrap(),
        Pending
    ));
    assert_eq!(
        *mounts.writers.lock().unwrap(),
        BTreeMap::from([(data, work), (cache, work)])
    );
    assert_eq!(mounts.writers.lock().unwrap().remove(&data), Some(work));
    assert!(matches!(
        host.prepare_service_bindings(&f.store, &mut set, &mounts, never_bind)
            .await
            .unwrap(),
        Held(VolumeHold::Fault(VolumeFault::Behind))
    ));
    mounts.writers.lock().unwrap().insert(data, work);

    // Committed reports alone never reconstruct the lost live holders.
    let mut empty = ServiceVolumeSet::new(work, vec![slot(work, cache), slot(work, data)]);
    assert!(matches!(
        host.prepare_service_bindings(&f.store, &mut empty, &mounts, never_bind)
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
        .prepare_service_bindings(&f.store, &mut set, &mounts, |holder, member, path| {
            attempted.push(holder.1);
            if holder.1 == data {
                return Err(VolumeFault::Busy);
            }
            bind(holder, member, path)
        })
        .await
        .unwrap();
    assert!(matches!(failed, Held(VolumeHold::Fault(VolumeFault::Busy))));
    assert_eq!(attempted, [cache, data]);

    let Ready(bindings) = host
        .prepare_service_bindings(&f.store, &mut set, &mounts, bind)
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
        host.prepare_service_bindings(&f.store, &mut set, &mounts, never_bind)
            .await
            .unwrap(),
        Rejected(ErrorCode::PermanentReportStale)
    ));
    // A replacement executor with the right IDs but no live holders
    // cannot clear another executor's directory pins or writer locks.
    let mut restarted = ServiceVolumeSet::new(work, vec![slot(work, cache), slot(work, data)]);
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut restarted, |_| panic!(
            "no holders on restart"
        ))
        .await
        .unwrap(),
        Held(VolumeHold::Attachment)
    ));
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut empty, |_| panic!("lost holders"))
            .await
            .unwrap(),
        Held(VolumeHold::Attachment)
    ));
    assert_eq!(mounts.writers.lock().unwrap().len(), 2);
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, |owner| {
            assert_eq!(owner, work);
            Ok(())
        })
        .await
        .unwrap(),
        Pending
    ));
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, |_| panic!("already unpinned"))
            .await
            .unwrap(),
        Released
    ));
    assert!(mounts.writers.lock().unwrap().is_empty());
}

#[tokio::test]
async fn service_volume_release_keeps_busy_writers_and_skips_a_new_owner_on_retry() {
    let (f, mut host, work, cache) = two_volumes("main").await;
    let data = f.object.id;
    let mounts = Mounts::default();
    let mut set = ServiceVolumeSet::new(
        work,
        vec![
            ServiceVolumeSlot::new(work, cache).unwrap(),
            ServiceVolumeSlot::new(work, data).unwrap(),
        ],
    );
    assert!(matches!(
        host.prepare_service_bindings(&f.store, &mut set, &mounts, never_bind)
            .await
            .unwrap(),
        Pending
    ));
    // Both mounts exist, but binding the second directory failed. Cleanup
    // must reclaim the first pin, even though no replica was returned.
    let mut pins = Vec::new();
    assert!(matches!(
        host.prepare_service_bindings(&f.store, &mut set, &mounts, |holder, _, path| {
            if holder.1 == data {
                return Err(VolumeFault::Busy);
            }
            pins.push(holder.1);
            Ok(VolumeMount {
                attachment: AttachmentId(holder.1.try_into().unwrap()),
                destination: path.into(),
                read_only: false,
            })
        })
        .await
        .unwrap(),
        Held(VolumeHold::Fault(VolumeFault::Busy))
    ));
    assert_eq!(pins, [cache]);
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, |_| panic!("no stop proof"))
            .await
            .unwrap(),
        Rejected(ErrorCode::VolumeNotReady)
    ));
    stop(&f, work).await;
    // The runtime has not yet confirmed destruction. Leave both writers
    // intact, even though the domain now authorizes detach.
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, |owner| {
            assert_eq!(owner, work);
            Err(VolumeFault::Busy)
        })
        .await
        .unwrap(),
        Held(VolumeHold::Fault(VolumeFault::Busy))
    ));
    assert_eq!(mounts.writers.lock().unwrap().len(), 2);

    *mounts.busy.lock().unwrap() = Some(data);
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, |owner| {
            assert_eq!(owner, work);
            assert_eq!(mounts.writers.lock().unwrap().len(), 2);
            assert_eq!(pins.pop(), Some(cache));
            Ok(())
        })
        .await
        .unwrap(),
        Held(VolumeHold::Fault(VolumeFault::Busy))
    ));
    assert!(pins.is_empty());
    assert_eq!(
        *mounts.writers.lock().unwrap(),
        BTreeMap::from([(data, work)])
    );
    let replacement = permit(
        &f,
        31,
        "main",
        serde_json::json!([
            {"id": cache, "destination": "/cache"}
        ]),
    )
    .await;
    commit(
        &f.store,
        Actor::Node(f.node),
        Mutation::GrantVolumeAttachments { work: replacement },
        None,
    )
    .await;
    let mut next = ServiceVolumeSlot::new(replacement, cache).unwrap();
    assert!(matches!(
        host.service_volume(&f.store, &mut next, Prepare(&mounts))
            .await
            .unwrap(),
        Pending
    ));
    let never_unpin = |_| panic!("already unpinned");
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, never_unpin)
            .await
            .unwrap(),
        Held(VolumeHold::Fault(VolumeFault::Busy))
    ));
    *mounts.busy.lock().unwrap() = None;
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, never_unpin)
            .await
            .unwrap(),
        Pending
    ));
    for _ in 0..2 {
        assert!(matches!(
            host.release_service_bindings(&f.store, &mut set, never_unpin)
                .await
                .unwrap(),
            Released
        ));
    }
    assert_eq!(
        *mounts.writers.lock().unwrap(),
        BTreeMap::from([(cache, replacement)])
    );
    assert!(matches!(
        host.service_volume(&f.store, &mut next, Prepare(&mounts)).await.unwrap(),
        Ready((owner, _, _)) if *owner == replacement
    ));
}

async fn owner_of(f: &Fixture, id: Uuid) -> Option<PermanentWork> {
    let object = volume_object(f.object.collection.project().unwrap(), id);
    let View::VolumeCopy {
        copy: Some(copy), ..
    } = read(f, Actor::Node(f.node), QueryKind::VolumeCopy { object }).await
    else {
        panic!("missing copy");
    };
    copy.attachment.map(|attachment| attachment.work)
}

#[tokio::test]
async fn stop_before_prepare_closes_only_the_complete_unused_set() {
    let (f, mut host, work, cache) = two_volumes("main").await;
    let data = f.object.id;
    let slot = |id| ServiceVolumeSlot::new(work, id).unwrap();
    let never_unpin = |_| panic!("no mounts");
    let mut set = ServiceVolumeSet::new(work, vec![slot(cache), slot(data)]);
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, never_unpin)
            .await
            .unwrap(),
        Rejected(ErrorCode::VolumeWriterBusy)
    ));
    stop(&f, work).await;
    let mut stale = work;
    stale.permit.id += 1;
    let mut mixed = ServiceVolumeSet::new(
        work,
        vec![slot(cache), ServiceVolumeSlot::new(stale, data).unwrap()],
    );
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut mixed, never_unpin)
            .await
            .unwrap(),
        Rejected(ErrorCode::PermanentReportStale)
    ));
    for slots in [vec![slot(data)], vec![slot(cache), slot(cache)]] {
        let mut partial = ServiceVolumeSet::new(work, slots);
        assert!(matches!(
            host.release_service_bindings(&f.store, &mut partial, never_unpin)
                .await
                .unwrap(),
            Held(VolumeHold::Attachment)
        ));
    }
    assert_eq!(owner_of(&f, cache).await, Some(work));
    assert_eq!(owner_of(&f, data).await, Some(work));
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, never_unpin)
            .await
            .unwrap(),
        Released
    ));
    assert_eq!(owner_of(&f, cache).await, None);
    assert_eq!(owner_of(&f, data).await, None);
}

#[tokio::test]
async fn an_edit_before_prepare_releases_the_original_grants() {
    let (f, mut host, work, cache) = two_volumes("main").await;
    let data = f.object.id;
    let slot = |id| ServiceVolumeSlot::new(work, id).unwrap();
    let never_unpin = |_| panic!("no mounts");
    let query = QueryKind::PermanentExecution {
        object: work.object,
        replica: work.replica,
    };
    let View::PermanentExecution(view) = read(&f, Actor::Node(f.node), query).await else {
        panic!("missing service");
    };
    let PermanentConfig::Service(mut service) = view.resource.spec.workload else {
        panic!("wrong workload");
    };
    // The edit retires the old generation without replacing its permit.
    // Its new spec no longer names one of the two unused grants.
    service.containers[0].volumes.retain(|v| v.id == data);
    commit(
        &f.store,
        f.owner,
        Mutation::EditPermanent {
            object: work.object,
            patch: serde_json::json!({"workload":{"config":{"containers":service.containers}}}),
            manager: PermanentManager::Direct,
        },
        Some(view.resource.version),
    )
    .await;
    stop(&f, work).await;

    // A restarted executor must not validate the new spec as the old set.
    let mut partial = ServiceVolumeSet::new(work, vec![slot(data)]);
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut partial, never_unpin)
            .await
            .unwrap(),
        Held(VolumeHold::Attachment)
    ));
    assert_eq!(owner_of(&f, data).await, Some(work));
    assert_eq!(owner_of(&f, cache).await, Some(work));
    let mut original = ServiceVolumeSet::new(work, vec![slot(data), slot(cache)]);
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut original, never_unpin)
            .await
            .unwrap(),
        Released
    ));
    assert_eq!(owner_of(&f, data).await, None);
    assert_eq!(owner_of(&f, cache).await, None);
}

struct LostCancellation<'a>(&'a MemoryStore);

impl Store for LostCancellation<'_> {
    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        assert!(matches!(
            &command,
            Command::V2(CommandV2 {
                mutation: Mutation::BeginVolumeOperation {
                    operation: VolumeOperation::Detach,
                    ..
                },
                ..
            })
        ));
        let result = self.0.propose(command).await?;
        assert!(matches!(
            result,
            Outcome::V1(Applied::Resource(_) | Applied::Empty)
        ));
        Err(StoreError::Unavailable)
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        self.0.read(query).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.0.changes(scope, cursor).await
    }
}

#[tokio::test]
async fn a_lost_unused_grant_reply_and_regrant_do_not_block_the_next_volume() {
    let (f, mut host, work, cache) = two_volumes("1main").await;
    let data = f.object.id;
    let mut set = ServiceVolumeSet::new(
        work,
        vec![
            ServiceVolumeSlot::new(work, cache).unwrap(),
            ServiceVolumeSlot::new(work, data).unwrap(),
        ],
    );
    let never_unpin = |_| panic!("no mounts");
    // The member cannot launch. Both committed grants are still unused.
    assert!(matches!(
        host.prepare_service_bindings(&f.store, &mut set, &Mounts::default(), never_bind)
            .await
            .unwrap(),
        Rejected(ErrorCode::InvalidRequest)
    ));
    stop(&f, work).await;
    assert!(matches!(
        host.release_service_bindings(&LostCancellation(&f.store), &mut set, never_unpin)
            .await,
        Err(super::StorageHostError::Store(StoreError::Unavailable))
    ));
    assert_eq!(owner_of(&f, cache).await, None);
    assert_eq!(owner_of(&f, data).await, Some(work));
    let replacement = permit(
        &f,
        31,
        "main",
        serde_json::json!([
            {"id": cache, "destination": "/cache"}
        ]),
    )
    .await;
    commit(
        &f.store,
        Actor::Node(f.node),
        Mutation::GrantVolumeAttachments { work: replacement },
        None,
    )
    .await;
    assert!(matches!(
        host.release_service_bindings(&f.store, &mut set, never_unpin)
            .await
            .unwrap(),
        Released
    ));
    assert_eq!(owner_of(&f, cache).await, Some(replacement));
    assert_eq!(owner_of(&f, data).await, None);
}
