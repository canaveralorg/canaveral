//! Real control transport and private volume engine. The parent test
//! supplies synthetic host inventories and a placement probe.
use super::*;
use crate::remote_placement::{boot_time, submit};
use canaverald::member_volumes::{MemberDisk, Reply, Request};
use std::os::unix::fs::PermissionsExt;

pub(super) async fn run(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    target: NodeActor,
    (object, mut spec, images): (Object, PermanentSpec, ServiceImages),
    rpc: impl AsyncFn(usize, Uuid, Request) -> Result<Reply, ErrorCode>,
) {
    let project = object.collection.project().unwrap();
    let tenant = project.organisation_id;
    let pin = volume_object(project, Uuid::new_v4());
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    service.containers[0].volumes.push(ServiceVolumeRef {
        id: pin.id,
        destination: Some("/data".into()),
    });
    for mutation in [
        Mutation::CreateVolume {
            object: pin,
            spec: VolumeSpec {
                size_bytes: 8192,
                placement: VolumePlacement::Local {
                    node_id: target.node_id,
                },
            },
        },
        Mutation::CreatePermanent {
            object,
            spec: Box::new(spec),
            manager: PermanentManager::Direct,
        },
    ] {
        let reply = propose(
            store,
            None,
            operator,
            mutation,
            operation(b"local pin fixture"),
        )
        .await
        .unwrap();
        assert!(matches!(reply, Applied::Resource(_)), "{reply:?}");
    }
    submit(
        store,
        false,
        controller,
        RemotePlacement::ResolveImages {
            object,
            generation: 1,
            images: Some(images),
        },
        None,
    )
    .await
    .unwrap();
    let read = async |kind| {
        store
            .read(Query {
                actor: Actor::Node(controller),
                at: 0,
                kind,
            })
            .await
            .unwrap()
            .unwrap()
            .value
    };
    let placement = async || {
        let View::ServicePlacement { decision, .. } = read(QueryKind::ServicePlacement {
            object,
            replica: 0,
            time: boot_time().unwrap(),
        })
        .await
        else {
            panic!("expected service placement")
        };
        decision
    };
    assert!(matches!(
        placement().await,
        PlacementDecision::Blocked {
            reason: ErrorCode::VolumeNotReady,
            ..
        }
    ));

    // The other equally capable peer cannot acquire this pin, and neither
    // worker can select a tenant different from its enrolled configuration.
    assert!(rpc(1, Uuid::new_v4(), Request::Floors { after: None })
        .await
        .is_err());
    for _ in 0..3 {
        assert!(matches!(
            rpc(0, tenant, Request::Next { after: None }).await.unwrap(),
            Reply::Next {
                work: None,
                next_after: None
            }
        ));
    }
    assert!(matches!(
        read(QueryKind::VolumeCopy { object: pin }).await,
        View::VolumeCopy { copy: None, .. }
    ));

    #[cfg(target_os = "linux")]
    let directory = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
    #[cfg(not(target_os = "linux"))]
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut disk = MemberDisk::new(root.clone());
    let send = async |request| rpc(1, tenant, request).await;
    disk.step(&send).await.unwrap(); // open against the entire floor snapshot
    disk.step(&send).await.unwrap(); // descend into the project
    let mut dropped = None;
    let result = disk
        .step(async |request| {
            if let Request::Report { .. } = request {
                dropped = Some(request);
                return Err(ErrorCode::Unavailable);
            }
            send(request).await
        })
        .await;
    assert_eq!(result, Err(ErrorCode::Unavailable));
    let lost = dropped.expect("engine completed before the transport cut");
    let View::VolumeCopy {
        copy: Some(copy), ..
    } = read(QueryKind::VolumeCopy { object: pin }).await
    else {
        panic!("missing committed dispatch")
    };
    assert_eq!(copy.node, target);
    assert!(!copy.provisioned);
    assert!(copy.dispatch.is_some());
    assert!(matches!(
        placement().await,
        PlacementDecision::Blocked { .. }
    ));
    // A reply from the other peer, or a stale operation from this one,
    // cannot confirm a copy.
    assert!(rpc(0, tenant, lost.clone()).await.is_err());
    let mut stale = lost.clone();
    if let Request::Report { call, .. } = &mut stale {
        call.epoch += 1;
    }
    assert!(send(stale).await.is_err());
    // A held report does not starve other copies in this pass.
    disk.step(async |request| {
        assert!(matches!(request, Request::Next { after } if after == Some(volume_engine_id(pin))));
        send(request).await
    })
    .await
    .unwrap();
    drop(disk);
    let mut disk = MemberDisk::new(root);
    disk.step(&send).await.unwrap();
    let mut replayed = false;
    disk.step(async |request| {
        if let Request::Report { .. } = request {
            assert_eq!(
                serde_json::to_value(&request).unwrap(),
                serde_json::to_value(&lost).unwrap()
            );
            replayed = true;
        }
        send(request).await
    })
    .await
    .unwrap();
    assert!(replayed);
    assert!(send(lost).await.is_err()); // no longer outstanding
    let View::VolumeCopy {
        copy: Some(ready), ..
    } = read(QueryKind::VolumeCopy { object: pin }).await
    else {
        panic!("lost allocation")
    };
    assert_eq!(ready.id, copy.id);
    assert_eq!(ready.observed_bytes, Some(8192));
    assert!(ready.dispatch.is_none() && ready.attachment.is_none());
    let decision = placement().await;
    assert!(
        matches!(decision, PlacementDecision::Place { node, .. } if node == target),
        "{decision:?}"
    );
    drop(disk);
    // The same enrolled host cannot replace a confirmed disk by an empty
    // directory. Recovery must check the controller's full floor snapshot.
    let empty = tempfile::tempdir_in(directory.path().parent().unwrap()).unwrap();
    let path = empty.path().canonicalize().unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut replacement = MemberDisk::new(path);
    assert_eq!(
        replacement.step(&send).await,
        Err(ErrorCode::VolumeNotReady)
    );
}
