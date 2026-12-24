//! Exercise the real discovery and dispatch gates without starting a runtime.
use super::{commit, owner_of, provision_pair, read, stop, Fixture, LostCancellation, Mounts};
use crate::storage_host::{
    ServiceVolumeAdmission, ServiceVolumeRuns,
    ServiceVolumeScan::{self, End, Skipped, Visited},
    ServiceVolumeStep::{Held, Pending, Ready, Released},
    StorageHostError, VolumeFault, VolumeHold,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use canaveral_container::{launch, AttachmentId, VolumeMount};
use canaveral_domain::*;
use std::{collections::BTreeMap, sync::Mutex};
use uuid::Uuid;

const HOST_KEY: &str = "volume-fixture-host";
const SAMPLE: PlacementTime = PlacementTime {
    boot: Uuid::from_u128(123),
    elapsed_nanos: 10,
};

async fn remote(f: &Fixture, action: RemotePlacement) -> Applied {
    commit(
        &f.store,
        Actor::Internal,
        Mutation::RemotePlacement {
            controller: f.node,
            time: SAMPLE,
            action: Box::new(action),
        },
        None,
    )
    .await
}

async fn admit(f: &Fixture, object: Object) -> PermanentWork {
    let actor = Actor::Node(f.node);
    let ca = PublicControlCa::from_base64(include_str!(
        "../../../../core/domain/tests/fixtures/control-ca-1.b64"
    ))
    .unwrap();
    let Applied::Resource(Resource::Node(local)) = commit(
        &f.store,
        actor,
        Mutation::PublishControlCa {
            node: f.node,
            ca,
            enrolment_public_key: Some(HOST_KEY.into()),
        },
        None,
    )
    .await
    else {
        panic!("missing local identity")
    };
    let mut identity = local.cluster.identity;
    identity.mesh_public_key = STANDARD.encode([1; 32]);
    identity.endpoints = vec!["wg://192.0.2.1:51820".into()];
    let Applied::Resource(Resource::Node(local)) = commit(
        &f.store,
        actor,
        Mutation::RotateNodeIdentity {
            node: f.node,
            identity,
        },
        Some(local.version),
    )
    .await
    else {
        panic!("missing updated identity")
    };
    let manifest = RegistryBlob {
        digest: format!("sha256:{}", "a1".repeat(32)),
        size: 642,
        media_type: "application/vnd.oci.image.manifest.v1+json".into(),
    };
    let image = RegistryImageDescriptor {
        name: RegistryRepository {
            registry: "registry.example".into(),
            repository: "fixture/volume".into(),
        },
        root: manifest.clone(),
        manifest,
        platform: RegistryPlatform::Arm64,
    };
    remote(
        f,
        RemotePlacement::ResolveImages {
            object,
            generation: 1,
            images: Some([(Uuid::from_u128(50), image)].into()),
        },
    )
    .await;
    let View::Clock(clock) = read(f, Actor::Internal, QueryKind::Clock).await else {
        unreachable!()
    };
    remote(
        f,
        RemotePlacement::AttestMesh {
            node: f.node,
            identity_revision: local.cluster.identity.revision,
            observed: SAMPLE,
            expires_at: clock + 5,
        },
    )
    .await;
    let placement = read(
        f,
        actor,
        QueryKind::ServicePlacement {
            object,
            replica: 0,
            time: SAMPLE,
        },
    )
    .await;
    let View::ServicePlacement {
        decision:
            PlacementDecision::Place {
                node,
                expected_revision,
                ..
            },
        ..
    } = placement
    else {
        panic!("no placement {placement:?}")
    };
    assert_eq!(node, f.node);
    remote(
        f,
        RemotePlacement::Reserve {
            object,
            replica: 0,
            generation: 1,
            node,
            ledger_revision: expected_revision,
        },
    )
    .await;
    let Applied::PermanentPermit(permit) = remote(
        f,
        RemotePlacement::Offer {
            object,
            replica: 0,
            generation: 1,
            node,
        },
    )
    .await
    else {
        panic!("missing service permit")
    };
    PermanentWork {
        object,
        replica: 0,
        permit,
    }
}

async fn dispatch(f: &Fixture) -> Option<RemoteDispatch> {
    let View::RemoteDispatch { dispatch, .. } = read(
        f,
        Actor::Node(f.node),
        QueryKind::RemoteDispatch {
            after: None,
            enrolment_key: HOST_KEY.into(),
            controller: f.node,
            time: SAMPLE,
        },
    )
    .await
    else {
        unreachable!()
    };
    dispatch.map(|d| *d)
}

// With a delay, the caller times out before commit. Otherwise lose the
// acknowledgement after commit, when the work has left the discovery page.
struct LoseReport<'a> {
    store: &'a MemoryStore,
    object: Uuid,
    delay: Option<&'a Mutex<Option<Command>>>,
}
impl Store for LoseReport<'_> {
    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        let lose = matches!(&command, Command::V2(CommandV2 {
            mutation: Mutation::ReportVolume { object, .. }, ..
        }) if object.id == self.object);
        if lose {
            if let Some(delay) = self.delay {
                assert!(delay.lock().unwrap().replace(command).is_none());
                return Err(StoreError::Unavailable);
            }
        }
        let result = self.store.propose(command).await?;
        if lose {
            assert!(matches!(
                result,
                Outcome::V1(Applied::Resource(_) | Applied::Empty)
            ));
            return Err(StoreError::Unavailable);
        }
        Ok(result)
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        let result = self.store.read(query).await?;
        // A refusal to read back the final detach proves nothing. The
        // executor must retain the confirmation until a later scan.
        if matches!(&result, Ok(Versioned { value: View::VolumeCopy {
            volume, copy: Some(copy)
        }, .. }) if volume.id == self.object && copy.attachment.is_none())
        {
            return Ok(Err(ErrorCode::VolumeReportAuthority));
        }
        Ok(result)
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.store.changes(scope, cursor).await
    }
}

#[tokio::test]
async fn discovery_keeps_live_writers_through_launch_and_lost_final_reports() {
    let (f, mut host, object, cache) = provision_pair("main").await;
    let work = admit(&f, object).await;
    let admission = || ServiceVolumeAdmission {
        enrolment_key: HOST_KEY.into(),
        controller: f.node,
        time: SAMPLE,
    };
    let data = f.object.id;
    let last = data.max(cache);
    let mut runs = ServiceVolumeRuns::default();
    let mounts = Mounts::default();
    let no_release = |_| panic!("no stop proof");
    let stale = ServiceVolumeAdmission {
        enrolment_key: "wrong".into(),
        ..admission()
    };
    assert_eq!(
        host.scan_service_volumes(&f.store, &mut runs, stale, &mounts, no_release)
            .await
            .unwrap(),
        ServiceVolumeScan::Rejected(ErrorCode::PermanentReportAuthority)
    );
    assert_eq!(
        host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, no_release)
            .await
            .unwrap(),
        Visited {
            work,
            step: Pending
        }
    );
    assert!(dispatch(&f).await.is_none());
    assert!(mounts.writers.lock().unwrap().is_empty());
    assert_eq!(
        host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, no_release)
            .await
            .unwrap(),
        End
    );
    let lost = LoseReport {
        store: &f.store,
        object: last,
        delay: None,
    };
    assert!(matches!(
        host.scan_service_volumes(&lost, &mut runs, admission(), &mounts, no_release)
            .await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    assert_eq!(
        *mounts.writers.lock().unwrap(),
        BTreeMap::from([(data, work), (cache, work)])
    );
    for expected in [End, Skipped, End] {
        assert_eq!(
            host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, no_release)
                .await
                .unwrap(),
            expected
        );
    }
    let offer = dispatch(&f)
        .await
        .expect("attached service should be offered");
    assert_eq!(offer.work, work);
    let mut stale = offer.clone();
    stale.work.permit.id += 1;
    assert!(runs.for_dispatch(&stale).is_none());
    let set = runs.for_dispatch(&offer).unwrap();
    let Ready(bindings) = host
        .prepare_service_bindings(&f.store, set, &mounts, |holder, member, path| {
            assert_eq!(holder.0, work);
            assert_eq!(member.as_str(), "main");
            Ok(VolumeMount {
                attachment: AttachmentId(holder.1.try_into().unwrap()),
                destination: path.into(),
                read_only: false,
            })
        })
        .await
        .unwrap()
    else {
        panic!("no bindings")
    };
    assert_eq!(bindings[&data].destination, "/data");
    assert_eq!(bindings[&cache].destination, "/cache");
    let PermanentConfig::Service(service) = &offer.spec.workload else {
        unreachable!()
    };
    assert!(
        matches!(launch::replica_spec_with_volumes(service,&BTreeMap::new(),64,bindings),
        Err(launch::LaunchRefusal::ImageMissing(id)) if id == service.containers[0].image.id)
    );
    stop(&f, work).await;
    *mounts.busy.lock().unwrap() = Some(last);
    let mut unpinned = Vec::new();
    assert_eq!(
        host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, |work| {
            unpinned.push(work);
            Ok(())
        })
        .await
        .unwrap(),
        Visited {
            work,
            step: Held(VolumeHold::Fault(VolumeFault::Busy))
        }
    );
    assert_eq!(unpinned, [work]);
    assert!(runs.for_dispatch(&offer).is_none());
    assert_eq!(
        *mounts.writers.lock().unwrap(),
        BTreeMap::from([(last, work)])
    );
    *mounts.busy.lock().unwrap() = None;
    let already_unpinned = |_| panic!("duplicate unpin");
    assert_eq!(
        host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, already_unpinned)
            .await
            .unwrap(),
        End
    );
    assert!(matches!(
        host.scan_service_volumes(&lost, &mut runs, admission(), &mounts, already_unpinned)
            .await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    assert!(!runs.is_empty());
    assert!(mounts.writers.lock().unwrap().is_empty());
    assert_eq!(
        host.scan_service_volumes(&lost, &mut runs, admission(), &mounts, already_unpinned)
            .await
            .unwrap(),
        End
    );
    assert!(!runs.is_empty());
    host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, already_unpinned)
        .await
        .unwrap();
    assert!(runs.is_empty());
}

#[tokio::test]
async fn discovery_releases_the_next_writer_after_a_late_detach_commit() {
    let (f, mut host, object, cache) = provision_pair("main").await;
    let work = admit(&f, object).await;
    let admission = || ServiceVolumeAdmission {
        enrolment_key: HOST_KEY.into(),
        controller: f.node,
        time: SAMPLE,
    };
    let mut runs = ServiceVolumeRuns::default();
    let mounts = Mounts::default();
    let no_release = |_| panic!("no stop proof");
    for expected in [
        Visited {
            work,
            step: Pending,
        },
        End,
        Visited {
            work,
            step: Pending,
        },
        End,
    ] {
        assert_eq!(
            host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, no_release)
                .await
                .unwrap(),
            expected
        );
    }
    let offer = dispatch(&f).await.unwrap();
    assert!(runs.for_dispatch(&offer).is_some());
    stop(&f, work).await;
    let first = f.object.id.min(cache);
    let last = f.object.id.max(cache);
    let pending = Mutex::new(None);
    let delayed = LoseReport {
        store: &f.store,
        object: first,
        delay: Some(&pending),
    };
    let mut unpinned = Vec::new();
    assert!(matches!(
        host.scan_service_volumes(&delayed, &mut runs, admission(), &mounts, |work| {
            unpinned.push(work);
            Ok(())
        })
        .await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    assert_eq!(unpinned, [work]);
    let already_unpinned = |_| panic!("duplicate unpin");
    // The first confirmation sees the old attachment. Its queued detach
    // commits only after that read, before the next release page.
    assert_eq!(
        host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, already_unpinned)
            .await
            .unwrap(),
        End
    );
    assert_eq!(owner_of(&f, first).await, Some(work));
    assert_eq!(
        *mounts.writers.lock().unwrap(),
        BTreeMap::from([(last, work)])
    );
    let command = pending.into_inner().unwrap().unwrap();
    assert!(matches!(
        f.store.propose(command).await.unwrap(),
        Outcome::V1(Applied::Resource(_) | Applied::Empty)
    ));
    assert_eq!(owner_of(&f, first).await, None);
    assert_eq!(owner_of(&f, last).await, Some(work));
    assert_eq!(
        host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, already_unpinned)
            .await
            .unwrap(),
        Visited {
            work,
            step: Pending
        }
    );
    assert_eq!(owner_of(&f, last).await, None);
    assert!(mounts.writers.lock().unwrap().is_empty());
    host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, already_unpinned)
        .await
        .unwrap();
    assert!(runs.is_empty());
}

#[tokio::test]
async fn discovery_resumes_only_remaining_unused_grants_after_a_lost_cancellation() {
    let (f, mut host, object, cache) = provision_pair("main").await;
    let work = admit(&f, object).await;
    let admission = || ServiceVolumeAdmission {
        enrolment_key: HOST_KEY.into(),
        controller: f.node,
        time: SAMPLE,
    };
    let mounts = Mounts::default();
    let no_release = |_| panic!("never mounted");
    let mut runs = ServiceVolumeRuns::default();
    assert_eq!(
        host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, no_release)
            .await
            .unwrap(),
        Visited {
            work,
            step: Pending
        }
    );
    stop(&f, work).await;
    // A restart lost the cursor and any local state before prepare.
    let mut runs = ServiceVolumeRuns::default();
    assert!(matches!(
        host.scan_service_volumes(
            &LostCancellation(&f.store),
            &mut runs,
            admission(),
            &mounts,
            no_release
        )
        .await,
        Err(StorageHostError::Store(StoreError::Unavailable))
    ));
    assert!(matches!(
        (owner_of(&f, cache).await, owner_of(&f, f.object.id).await),
        (None, Some(remaining)) | (Some(remaining), None) if remaining == work
    ));
    for expected in [
        End,
        Visited {
            work,
            step: Released,
        },
    ] {
        assert_eq!(
            host.scan_service_volumes(&f.store, &mut runs, admission(), &mounts, no_release)
                .await
                .unwrap(),
            expected
        );
    }
    assert_eq!(owner_of(&f, f.object.id).await, None);
    assert_eq!(owner_of(&f, cache).await, None);
    assert!(mounts.writers.lock().unwrap().is_empty());
    assert!(runs.is_empty());
}
