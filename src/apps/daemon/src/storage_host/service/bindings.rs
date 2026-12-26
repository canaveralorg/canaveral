//! Join the exact replica's verified storage holders to the container runner.
use super::{
    HostResult, ServiceVolumeAction, ServiceVolumeDriver, ServiceVolumeSlot, ServiceVolumeStep,
    StorageHost, VolumeFault, VolumeHold,
};
use canaveral_container::MemberName;
use canaveral_domain::{
    service_volume_destination_valid, volume_object, ErrorCode, Object, PermanentConfig,
    PermanentWork, QueryKind, ReportPermit, Store, StoreError, View, VolumeAccess,
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

mod discovery;
pub use discovery::{ServiceVolumeAdmission, ServiceVolumeRuns, ServiceVolumeScan};

/// One replica's slots, retained by its executor from the first prepare
/// through confirmed release. The service spec may change while it stops.
pub struct ServiceVolumeSet<H> {
    work: PermanentWork,
    slots: Vec<ServiceVolumeSlot<H>>,
    phase: Phase,
}

#[derive(PartialEq)]
enum Phase {
    Unchecked,
    Validated,
    Unpinned,
}

impl<H> ServiceVolumeSet<H> {
    pub fn new(work: PermanentWork, slots: Vec<ServiceVolumeSlot<H>>) -> Self {
        Self {
            work,
            slots,
            phase: Phase::Unchecked,
        }
    }

    fn check_slots<T>(
        &self,
        permit: Option<ReportPermit>,
        expected: impl IntoIterator<Item = Object>,
    ) -> Result<(), ServiceVolumeStep<T>> {
        if permit != Some(self.work.permit) || self.slots.iter().any(|slot| slot.work != self.work)
        {
            return Err(ServiceVolumeStep::Rejected(ErrorCode::PermanentReportStale));
        }
        let mut objects: BTreeSet<_> = expected.into_iter().collect();
        if self.slots.is_empty()
            || !self.slots.iter().all(|slot| objects.remove(&slot.object))
            || !objects.is_empty()
        {
            return Err(ServiceVolumeStep::Held(VolumeHold::Attachment));
        }
        Ok(())
    }
}

type Destinations<'a> = BTreeMap<Uuid, (MemberName, &'a str)>;

pub(super) fn destinations<T>(
    service: &canaveral_domain::ServiceSpec,
) -> Result<Destinations<'_>, ServiceVolumeStep<T>> {
    use ServiceVolumeStep::{Held, Rejected};
    let mut requested = BTreeMap::new();
    for member in &service.containers {
        // A valid service label may start with a digit. The container
        // engine cannot use that member name, even for an otherwise
        // valid committed service.
        let Ok(name) = MemberName::try_from(member.name.clone()) else {
            return Err(Rejected(ErrorCode::InvalidRequest));
        };
        for volume in &member.volumes {
            let Some(path) = volume
                .destination
                .as_deref()
                .filter(|p| service_volume_destination_valid(p))
            else {
                return Err(Held(VolumeHold::Attachment));
            };
            if requested.insert(volume.id, (name.clone(), path)).is_some() {
                return Err(Held(VolumeHold::Attachment));
            }
        }
    }
    Ok(requested)
}

impl<D: ServiceVolumeDriver> StorageHost<D> {
    /// Resolve members and guest paths only from this permit's committed spec.
    /// The executor retains every slot through a pending report or failed bind.
    pub(crate) async fn prepare_service_bindings<T>(
        &mut self,
        store: &impl Store,
        set: &mut ServiceVolumeSet<D::Holder>,
        mount: &D::Mount,
        mut bind: impl FnMut(&D::Holder, &MemberName, &str) -> Result<T, VolumeFault>,
    ) -> HostResult<ServiceVolumeStep<BTreeMap<Uuid, T>>> {
        use ServiceVolumeStep::*;
        let work = set.work;
        if work.node() != self.node {
            return Ok(Rejected(ErrorCode::VolumeReportAuthority));
        }
        if set.phase == Phase::Unpinned {
            return Ok(Rejected(ErrorCode::PermanentReportStale));
        }
        let query = QueryKind::PermanentExecution {
            object: work.object,
            replica: work.replica,
        };
        let view = match self.read(store, query).await? {
            Ok(View::PermanentExecution(view)) => view,
            Ok(_) => return Err(StoreError::Corrupt.into()),
            Err(code) => return Ok(Rejected(code)),
        };
        if !view.runnable || view.resource.generation != work.generation() {
            return Ok(Rejected(ErrorCode::PermanentReportStale));
        }
        let requested = view
            .resource
            .spec
            .volume_ids()
            .into_iter()
            .map(|id| volume_object(view.resource.project, id));
        if let Err(step) = set.check_slots(view.permit, requested) {
            return Ok(step);
        }
        if let VolumeAccess::Blocked(code) = view.volumes.access {
            return Ok(Rejected(code));
        }
        let PermanentConfig::Service(service) = &view.resource.spec.workload else {
            return Ok(Rejected(ErrorCode::InvalidRequest));
        };
        if view.volumes.node != Some(self.node) {
            return Ok(Held(VolumeHold::Attachment));
        }

        // Establish the exact set before checking launch inputs. Even a
        // legacy grant with no guest path needs cleanup after a stop.
        set.phase = Phase::Validated;

        let mut requested = match destinations(service) {
            Ok(requested) => requested,
            Err(step) => return Ok(step),
        };

        // A pending writer may be waiting for its siblings' attach reports.
        // Advance the others, but never bind a subset of the replica.
        let mut ready = Vec::new();
        let count = set.slots.len();
        for slot in &mut set.slots {
            let id = slot.object.id;
            let (member, path) = requested.remove(&id).ok_or(StoreError::Corrupt)?;
            match self
                .service_volume(store, slot, ServiceVolumeAction::Prepare(mount))
                .await?
            {
                Ready(holder) => ready.push((id, holder, member, path)),
                Pending => continue,
                Held(reason) => return Ok(Held(reason)),
                Rejected(code) => return Ok(Rejected(code)),
                Released => return Err(StoreError::Corrupt.into()),
            }
        }
        if ready.len() != count {
            return Ok(Pending);
        }
        let mut bindings = BTreeMap::new();
        for (id, holder, member, path) in ready {
            match bind(holder, &member, path) {
                Ok(binding) => {
                    bindings.insert(id, binding);
                }
                Err(fault) => return Ok(Held(VolumeHold::Fault(fault))),
            }
        }
        Ok(Ready(bindings))
    }

    /// Drive only this permit's remaining slots. A busy mount or lost
    /// report keeps its holder for retry. A finished slot stays finished
    /// even if another replica has already acquired that volume.
    pub(crate) async fn release_service_bindings(
        &mut self,
        store: &impl Store,
        set: &mut ServiceVolumeSet<D::Holder>,
        mut unpin: impl FnMut(PermanentWork) -> Result<(), VolumeFault>,
    ) -> HostResult<ServiceVolumeStep<()>> {
        use ServiceVolumeStep::*;
        let work = set.work;
        if work.node() != self.node {
            return Ok(Rejected(ErrorCode::VolumeReportAuthority));
        }
        if set.phase == Phase::Unchecked {
            // An edit can stop the permit before the first prepare.
            // Check the grants it still holds, even if the new spec names
            // different volumes. Each slot still needs detach authority.
            let query = QueryKind::PermanentExecution {
                object: work.object,
                replica: work.replica,
            };
            let view = match self.read(store, query).await? {
                Ok(View::PermanentExecution(view)) => view,
                Ok(_) => return Err(StoreError::Corrupt.into()),
                Err(code) => return Ok(Rejected(code)),
            };
            if let Err(step) = set.check_slots(view.permit, view.granted_volumes) {
                return Ok(step);
            }
            if view.runnable {
                return Ok(Rejected(ErrorCode::VolumeWriterBusy));
            }
            set.phase = Phase::Validated;
        }

        let mut index = 0;
        while index < set.slots.len() {
            let slot = &mut set.slots[index];
            let step = self
                .step_service_volume(store, slot, ServiceVolumeAction::Release, || {
                    if set.phase == Phase::Validated {
                        unpin(work)?;
                        set.phase = Phase::Unpinned;
                    }
                    Ok(())
                })
                .await?;
            match step {
                Released => {
                    set.slots.remove(index);
                }
                Pending => index += 1,
                Held(reason) => return Ok(Held(reason)),
                Rejected(code) => return Ok(Rejected(code)),
                Ready(_) => return Err(StoreError::Corrupt.into()),
            }
        }
        Ok(if set.slots.is_empty() {
            Released
        } else {
            Pending
        })
    }
}
