mod filesystem;

use super::{diverged, fault, nonzero};
use crate::storage_host::VolumeFault;
use canaveral_domain::{
    volume_consumer_id, Collection, NodeActor, PermanentKind, PermanentWork, VolumeDispatch,
    VolumeEngineFloor, VolumeExposure, VolumeOperation,
};
use canaveral_volume::{
    AttachReply, Attachment, ConsumerId, CopyFloor, CopyId, Exposure, Floors, Identity,
    LocalVolumes, Outcome, Request, VolumeId,
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::unpin;
#[cfg(target_os = "linux")]
pub use linux::{ServiceMount, ServiceVolume};

/// Match a node-scoped committed floor and dispatch before handing a service
/// any disk capability. The operation must belong to this exact execution.
fn request(
    node: NodeActor,
    work: PermanentWork,
    dispatch: VolumeDispatch,
    floor: VolumeEngineFloor,
) -> Result<Request, VolumeFault> {
    if work.node() != node
        || !matches!(
            work.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Service,
                ..
            }
        )
        || dispatch.consumer != Some(work)
        || dispatch.engine_consumer != volume_consumer_id(work)
        || dispatch.engine_generation != floor.generation
        || dispatch.epoch != floor.epoch
        || floor.deleted
    {
        return Err(diverged("service volume dispatch identity"));
    }
    Ok(Request {
        operation: nonzero(dispatch.operation_id)?,
        identity: Identity {
            volume: VolumeId::try_from(floor.volume_id).map_err(fault)?,
            copy: CopyId::try_from(floor.copy_id).map_err(fault)?,
            generation: nonzero(floor.generation)?,
            epoch: nonzero(floor.epoch)?,
            consumer: ConsumerId::try_from(dispatch.engine_consumer).map_err(fault)?,
        },
    })
}

fn attach_request(
    node: NodeActor,
    work: PermanentWork,
    dispatch: VolumeDispatch,
    floor: VolumeEngineFloor,
) -> Result<Request, VolumeFault> {
    if dispatch.operation
        != (VolumeOperation::Attach {
            exposure: VolumeExposure::Path,
        })
        || !floor.attach_authorized
        || dispatch.proof_id.is_some()
    {
        return Err(diverged("service volume attach is not authorized"));
    }
    request(node, work, dispatch, floor)
}

fn acquire_writer(
    engine: &LocalVolumes,
    request: Request,
    floors: &Floors,
) -> Result<Attachment, VolumeFault> {
    let reply = engine
        .attach(request, Exposure::Path, floors)
        .map_err(fault)?;
    let (issued, attachment) = match reply {
        AttachReply {
            outcome: Outcome::Attached(issued),
            attachment: Some(attachment),
        } => (issued, attachment),
        AttachReply { outcome, .. } => return Err(diverged(outcome)),
    };
    let id = request.identity;
    if issued != CopyFloor::live(id.volume, id.copy, id.generation, id.epoch)
        || attachment.identity() != id
    {
        return Err(diverged("service volume writer identity"));
    }
    Ok(attachment)
}

fn detach_request(
    node: NodeActor,
    work: PermanentWork,
    dispatch: VolumeDispatch,
    floor: VolumeEngineFloor,
    holder: Identity,
) -> Result<(Request, canaveral_volume::StopAttestation), VolumeFault> {
    let request = request(node, work, dispatch, floor)?;
    if dispatch.operation != VolumeOperation::Detach || request.identity != holder {
        return Err(diverged("detach does not name this writer"));
    }
    let proof = dispatch
        .proof_id
        .ok_or_else(|| diverged("missing committed stop proof"))?;
    Ok((
        request,
        canaveral_volume::StopAttestation {
            proof: canaveral_volume::ProofId::try_from(proof).map_err(fault)?,
            stopped: holder,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_host::local::floors;
    use canaveral_domain::{Object, PermanentProtection, ProjectScope, ReportPermit};
    use canaveral_volume::Limits;
    use std::{num::NonZeroU64, os::unix::fs::PermissionsExt};
    use uuid::Uuid;

    fn fixture() -> (NodeActor, PermanentWork, VolumeDispatch, VolumeEngineFloor) {
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 2,
        };
        let work = PermanentWork {
            object: Object {
                id: Uuid::from_u128(3),
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(4),
                        project_id: Uuid::from_u128(5),
                    },
                    resource_kind: PermanentKind::Service,
                },
            },
            replica: 0,
            permit: ReportPermit {
                id: 8,
                node,
                generation: 1,
                reservation_revision: Some(2),
                protection: PermanentProtection::Local,
            },
        };
        let floor = VolumeEngineFloor {
            volume_id: Uuid::from_u128(6),
            copy_id: Uuid::from_u128(7),
            generation: 1,
            epoch: 2,
            deleted: false,
            attach_authorized: true,
            answered_epoch: Some(1),
        };
        let dispatch = VolumeDispatch {
            engine_generation: floor.generation,
            engine_consumer: volume_consumer_id(work),
            operation_id: 2,
            generation: 1,
            epoch: floor.epoch,
            consumer: Some(work),
            operation: VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            },
            proof_id: None,
            size_bytes: None,
        };
        (node, work, dispatch, floor)
    }

    #[test]
    fn writer_is_fenced_by_node_incarnation_permit_and_committed_epoch() {
        let (node, work, dispatch, floor) = fixture();
        assert!(attach_request(node, work, dispatch, floor).is_ok());
        let newer_node = NodeActor {
            incarnation: node.incarnation + 1,
            ..node
        };
        assert!(attach_request(newer_node, work, dispatch, floor).is_err());
        let next_permit = ReportPermit {
            id: work.permit.id + 1,
            ..work.permit
        };
        let next_work = PermanentWork {
            permit: next_permit,
            ..work
        };
        assert!(attach_request(node, next_work, dispatch, floor).is_err());
        let newer_floor = VolumeEngineFloor {
            epoch: floor.epoch + 1,
            ..floor
        };
        assert!(attach_request(node, work, dispatch, newer_floor).is_err());
        let no_dispatch = VolumeEngineFloor {
            attach_authorized: false,
            ..floor
        };
        assert!(attach_request(node, work, dispatch, no_dispatch).is_err());
    }

    #[test]
    fn stale_cleanup_cannot_unmount_a_new_writer() {
        let (node, work, mut dispatch, floor) = fixture();
        let writer = attach_request(node, work, dispatch, floor)
            .unwrap()
            .identity;
        dispatch.operation = VolumeOperation::Detach;
        dispatch.operation_id += 1;
        assert!(detach_request(node, work, dispatch, floor, writer).is_err());
        dispatch.proof_id = Some(Uuid::from_u128(10));
        assert!(detach_request(node, work, dispatch, floor, writer).is_ok());
        let next_writer = Identity {
            epoch: writer.epoch.checked_add(1).unwrap(),
            ..writer
        };
        assert!(detach_request(node, work, dispatch, floor, next_writer).is_err());
    }

    #[test]
    fn a_replayed_attach_cannot_mint_a_second_writer_handle() {
        #[cfg(target_os = "linux")]
        let directory = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        #[cfg(target_os = "macos")]
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let engine = LocalVolumes::open(
            &directory.path().canonicalize().unwrap(),
            Limits {
                max_volumes: 1,
                max_receipts: 16,
                max_logical_bytes: 4096,
            },
            &Floors::unplaced(),
        )
        .unwrap();
        let (node, work, dispatch, floor) = fixture();
        let attach = attach_request(node, work, dispatch, floor).unwrap();
        let provision = Request {
            operation: NonZeroU64::MIN,
            identity: Identity {
                epoch: NonZeroU64::MIN,
                ..attach.identity
            },
        };
        assert!(matches!(
            engine
                .provision(provision, 4096, &Floors::unplaced())
                .unwrap(),
            Outcome::Provisioned(..)
        ));
        let floors = floors(&[floor]).unwrap();
        let writer = acquire_writer(&engine, attach, &floors).unwrap();
        assert_eq!(writer.identity(), attach.identity);
        assert!(writer.disk().is_some());
        assert!(acquire_writer(&engine, attach, &floors).is_err());
        let next = Request {
            operation: attach.operation.checked_add(1).unwrap(),
            identity: Identity {
                epoch: attach.identity.epoch.checked_add(1).unwrap(),
                ..attach.identity
            },
        };
        assert!(acquire_writer(&engine, next, &floors).is_err());
    }
}
