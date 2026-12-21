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

pub struct LocalVolumeDriver {
    root: PathBuf,
    limits: Limits,
    engine: Option<LocalVolumes>,
}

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

/// The engine form of a committed floor. The engine issues `CopyFloor` and
/// offers no other constructor, so the committed values take its serialized
/// form.
fn copy_floor(floor: &VolumeEngineFloor) -> Result<Option<CopyFloor>, VolumeFault> {
    let Some(epoch) = floor.answered_epoch.filter(|_| !floor.deleted) else {
        return Ok(None);
    };
    serde_json::from_value(serde_json::json!({
        "volume": floor.volume_id,
        "copy": floor.copy_id,
        "generation": floor.generation,
        "epoch": epoch,
        "deleted": false,
    }))
    .map(Some)
    .map_err(|error| VolumeFault::Diverged(error.to_string()))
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
            // The root has no record of the copy: definite absence.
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
