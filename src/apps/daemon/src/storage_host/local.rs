//! The real storage driver: one private `canaveral_volume` root per node.
//!
//! Floors come only from committed state: a copy's fixed engine generation
//! and its engine-confirmed `answeredEpoch`, and the volumes whose deletion
//! committed. Each answer that issues a floor is checked against the floor
//! the cluster commits from the report, so a report never names a state the
//! engine did not issue.

use super::{VolumeCall, VolumeDriver, VolumeEffect, VolumeFault};
use canaveral_domain::{VolumeEngineFloor, VolumeEngineState, VolumeEvent, VolumeRefusal};
use canaveral_volume::{
    ConsumerId, CopyFloor, CopyId, Error, Floors, Identity, Limits, LocalVolumes, Outcome, Refusal,
    Request, VolumeId, VolumeState,
};
use std::num::NonZeroU64;
use std::path::PathBuf;
use uuid::Uuid;

#[cfg(any(target_os = "linux", test))]
pub mod service;
#[cfg(target_os = "linux")]
pub(super) use service::{unpin, ServiceMount, ServiceVolume};

pub struct LocalVolumeDriver {
    root: PathBuf,
    limits: Limits,
    engine: Option<LocalVolumes>,
}

// Engine journal bounds and the domain's per-volume ceiling. The project
// quota and the node's committed ledger still decide every reservation.
pub(crate) const LIMITS: canaveral_volume::Limits = canaveral_volume::Limits {
    max_volumes: 4096,
    max_receipts: 32768,
    max_logical_bytes: 1 << 40,
};

impl LocalVolumeDriver {
    /// The engine opens at the first [`VolumeDriver::open`], with committed
    /// floors.
    pub fn new(root: PathBuf, limits: Limits) -> Self {
        Self {
            root,
            limits,
            engine: None,
        }
    }
}

fn diverged(what: impl std::fmt::Debug) -> VolumeFault {
    VolumeFault::Diverged(format!("{what:?}"))
}

fn fault(error: Error) -> VolumeFault {
    match error {
        Error::JournalBehind => VolumeFault::Behind,
        Error::Busy => VolumeFault::Busy,
        other => VolumeFault::Engine(other.to_string()),
    }
}

fn nonzero(value: u64) -> Result<NonZeroU64, VolumeFault> {
    NonZeroU64::new(value).ok_or_else(|| diverged("zero sequence"))
}

/// The engine form of a committed live floor: the copy's fixed engine
/// generation and the epoch the engine last confirmed. A copy the engine has
/// not answered yet has none, and a deleted volume is retired separately.
fn copy_floor(floor: &VolumeEngineFloor) -> Result<Option<CopyFloor>, VolumeFault> {
    let Some(epoch) = floor.answered_epoch.filter(|_| !floor.deleted) else {
        return Ok(None);
    };
    Ok(Some(CopyFloor::live(
        VolumeId::try_from(floor.volume_id).map_err(fault)?,
        CopyId::try_from(floor.copy_id).map_err(fault)?,
        nonzero(floor.generation)?,
        nonzero(epoch)?,
    )))
}

fn floors(committed: &[VolumeEngineFloor]) -> Result<Floors, VolumeFault> {
    let mut copies = Vec::new();
    for floor in committed {
        copies.extend(copy_floor(floor)?);
    }
    let deleted = committed
        .iter()
        .filter(|floor| floor.deleted)
        .map(|floor| VolumeId::try_from(floor.volume_id).map_err(fault))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Floors::committed(copies, deleted))
}

fn state(value: VolumeState) -> Option<VolumeEngineState> {
    Some(match value {
        VolumeState::Ready => VolumeEngineState::Ready,
        VolumeState::AttachedLive => VolumeEngineState::AttachedLive,
        VolumeState::AttachedUncertain => VolumeEngineState::AttachedUncertain,
        VolumeState::Missing => VolumeEngineState::Missing,
        VolumeState::Unowned => VolumeEngineState::Unowned,
        VolumeState::OwnershipMismatch => VolumeEngineState::OwnershipMismatch,
        VolumeState::Deleted => VolumeEngineState::Deleted,
        // A held copy has no report; the root needs an operator.
        VolumeState::JournalBehind => return None,
    })
}

/// A final engine refusal to report. Every other refusal means the root and
/// committed state disagree, so it is held without a report.
fn refusal(value: Refusal) -> Option<VolumeRefusal> {
    match value {
        Refusal::Missing => Some(VolumeRefusal::Missing),
        Refusal::Ownership => Some(VolumeRefusal::OwnershipMismatch),
        Refusal::InvalidSize
        | Refusal::Shrink
        | Refusal::Existing
        | Refusal::NotDetached
        | Refusal::Capacity => Some(VolumeRefusal::Rejected),
        Refusal::Stale
        | Refusal::JournalBehind
        | Refusal::Busy
        | Refusal::AttachmentRequired
        | Refusal::InvalidProof
        | Refusal::Interrupted
        | Refusal::OperationConflict
        | Refusal::OperationRetired
        | Refusal::InvalidCompaction => None,
    }
}

impl VolumeDriver for LocalVolumeDriver {
    fn open(&mut self, committed: &[VolumeEngineFloor]) -> Result<(), VolumeFault> {
        let floors = floors(committed)?;
        match &self.engine {
            Some(engine) => engine.recover(&floors).map(|_| ()).map_err(fault),
            None => {
                self.engine =
                    Some(LocalVolumes::open(&self.root, self.limits, &floors).map_err(fault)?);
                Ok(())
            }
        }
    }

    fn call(
        &mut self,
        call: VolumeCall,
        floor: VolumeEngineFloor,
    ) -> Result<VolumeEvent, VolumeFault> {
        let engine = self.engine.as_ref().ok_or(VolumeFault::Closed)?;
        let floors = floors(&[floor])?;
        let identity = Identity {
            volume: VolumeId::try_from(call.volume).map_err(fault)?,
            copy: CopyId::try_from(call.copy).map_err(fault)?,
            generation: nonzero(call.generation)?,
            epoch: nonzero(call.epoch)?,
            consumer: ConsumerId::try_from(call.consumer).map_err(fault)?,
        };
        let request = Request {
            operation: nonzero(call.operation_id)?,
            identity,
        };
        let outcome = match call.effect {
            VolumeEffect::Provision { size_bytes } => {
                engine.provision(request, size_bytes, &floors)
            }
            VolumeEffect::Grow { size_bytes } => engine.grow(request, size_bytes, &floors),
            VolumeEffect::Delete => engine.delete(request, &floors),
            VolumeEffect::Observe => engine.observe(request, &floors),
        }
        .map_err(fault)?;
        // The epoch the engine keeps: the provision's, or the last confirmed
        // one, which a detached operation leaves unchanged.
        let kept = floor.answered_epoch.unwrap_or(call.epoch);
        let issued = |issued: CopyFloor, epoch: u64, deleted: bool| {
            let expected = Uuid::from(issued.volume()) == call.volume
                && Uuid::from(issued.copy()) == call.copy
                && issued.generation().get() == call.generation
                && issued.epoch().get() == epoch
                && issued.deleted() == deleted;
            if expected {
                Ok(())
            } else {
                Err(diverged(issued))
            }
        };
        match (call.effect, outcome) {
            (VolumeEffect::Provision { size_bytes }, Outcome::Provisioned(usage, floor))
                if usage.logical == size_bytes =>
            {
                issued(floor, call.epoch, false)?;
                Ok(VolumeEvent::Provisioned { size_bytes })
            }
            (VolumeEffect::Grow { size_bytes }, Outcome::Grown(usage, floor))
                if usage.logical == size_bytes =>
            {
                issued(floor, kept, false)?;
                Ok(VolumeEvent::Grown { size_bytes })
            }
            // A refused first provision created no copy and issued no floor.
            // A bare Missing reply is insufficient, e.g. after losing a root.
            (VolumeEffect::Delete, Outcome::Refused(Refusal::Missing))
                if floor.answered_epoch.is_none()
                    && !floor.attach_authorized
                    && engine
                        .confirms_unprovisioned_delete(request, &floors)
                        .map_err(fault)? =>
            {
                Ok(VolumeEvent::Deleted)
            }
            (VolumeEffect::Delete, Outcome::Deleted(floor)) => {
                issued(floor, kept, true)?;
                Ok(VolumeEvent::Deleted)
            }
            (VolumeEffect::Observe, Outcome::Observed(observation)) => {
                if observation.identity.is_some_and(|seen| {
                    seen.volume != identity.volume || seen.copy != identity.copy
                }) {
                    return Err(diverged(observation));
                }
                let state = state(observation.state).ok_or(VolumeFault::Behind)?;
                Ok(VolumeEvent::Observed {
                    state,
                    size_bytes: observation.usage.map(|usage| usage.logical),
                })
            }
            // The root has no record of the copy and no entry with its name:
            // definite absence. An entry the engine did not create answers
            // `Observed` as unowned above.
            (VolumeEffect::Observe, Outcome::Refused(Refusal::Missing)) => {
                Ok(VolumeEvent::Observed {
                    state: VolumeEngineState::Missing,
                    size_bytes: None,
                })
            }
            (VolumeEffect::Observe, other) => Err(diverged(other)),
            (_, Outcome::Refused(reason)) => match refusal(reason) {
                Some(reason) => Ok(VolumeEvent::Refused { reason }),
                None => Err(diverged(reason)),
            },
            (_, other) => Err(diverged(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn committed(volume: u128, generation: u64, answered: Option<u64>) -> VolumeEngineFloor {
        VolumeEngineFloor {
            volume_id: Uuid::from_u128(volume),
            copy_id: Uuid::from_u128(volume + 100),
            generation,
            epoch: answered.unwrap_or(1) + 1,
            deleted: false,
            attach_authorized: false,
            answered_epoch: answered,
        }
    }

    fn live(volume: u128, generation: u64, epoch: u64) -> CopyFloor {
        CopyFloor::live(
            VolumeId::try_from(Uuid::from_u128(volume)).unwrap(),
            CopyId::try_from(Uuid::from_u128(volume + 100)).unwrap(),
            nonzero(generation).unwrap(),
            nonzero(epoch).unwrap(),
        )
    }

    #[test]
    fn a_floor_is_the_confirmed_epoch_and_never_the_committed_one() {
        // The committed epoch can run ahead of what the engine confirmed;
        // only the confirmed one is a floor the engine can meet.
        let ahead = committed(1, 3, Some(1));
        assert_eq!(ahead.epoch, 2);
        assert_eq!(copy_floor(&ahead), Ok(Some(live(1, 3, 1))));
        // A copy the engine has not answered yet has no floor.
        assert_eq!(copy_floor(&committed(1, 3, None)), Ok(None));
    }

    #[test]
    fn a_deleted_volume_is_retired_apart_from_the_live_floors() {
        let retired = VolumeEngineFloor {
            deleted: true,
            ..committed(2, 1, Some(1))
        };
        // A deleted floor never becomes a live copy floor, whatever epoch
        // the engine confirmed before the deletion.
        assert_eq!(copy_floor(&retired), Ok(None));
        let both = [committed(1, 3, Some(2)), retired, committed(3, 1, None)];
        assert_eq!(
            floors(&both),
            Ok(Floors::committed(
                [live(1, 3, 2)],
                [VolumeId::try_from(Uuid::from_u128(2)).unwrap()]
            ))
        );
        assert_eq!(floors(&[]), Ok(Floors::unplaced()));
    }

    #[test]
    fn an_impossible_committed_floor_is_not_replaced_by_a_default() {
        let nil = VolumeEngineFloor {
            volume_id: Uuid::nil(),
            ..committed(1, 1, Some(1))
        };
        assert!(matches!(copy_floor(&nil), Err(VolumeFault::Engine(_))));
        let no_copy = VolumeEngineFloor {
            copy_id: Uuid::nil(),
            ..committed(1, 1, Some(1))
        };
        assert!(matches!(copy_floor(&no_copy), Err(VolumeFault::Engine(_))));
        assert!(matches!(
            copy_floor(&committed(1, 0, Some(1))),
            Err(VolumeFault::Diverged(_))
        ));
        assert!(matches!(
            copy_floor(&committed(1, 1, Some(0))),
            Err(VolumeFault::Diverged(_))
        ));
        let retired = VolumeEngineFloor {
            deleted: true,
            ..nil
        };
        assert!(matches!(floors(&[retired]), Err(VolumeFault::Engine(_))));
    }
}
