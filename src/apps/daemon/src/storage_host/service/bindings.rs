//! Join the exact replica's verified storage holders to the container runner.
use super::{
    HostResult, ServiceVolumeAction, ServiceVolumeDriver, ServiceVolumeSlot, ServiceVolumeStep,
    StorageHost, VolumeFault, VolumeHold,
};
use canaveral_container::{MemberName, VolumeMount};
use canaveral_domain::{
    service_volume_destination_valid, ErrorCode, PermanentConfig, PermanentWork, QueryKind, Store,
    StoreError, View, VolumeAccess,
};
use std::collections::BTreeMap;
use uuid::Uuid;

impl<D: ServiceVolumeDriver> StorageHost<D> {
    /// Resolve members and guest paths only from this permit's committed spec.
    /// The executor retains every slot through a pending report or failed bind.
    pub(crate) async fn prepare_service_bindings(
        &mut self,
        store: &impl Store,
        work: PermanentWork,
        slots: &mut [ServiceVolumeSlot<D::Holder>],
        mount: &D::Mount,
        mut bind: impl FnMut(&D::Holder, &MemberName, &str) -> Result<VolumeMount, VolumeFault>,
    ) -> HostResult<ServiceVolumeStep<BTreeMap<Uuid, VolumeMount>>> {
        use ServiceVolumeStep::*;
        if work.node() != self.node {
            return Ok(Rejected(ErrorCode::VolumeReportAuthority));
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
        if !view.runnable || view.permit != Some(work.permit) {
            return Ok(Rejected(ErrorCode::PermanentReportStale));
        }
        if let VolumeAccess::Blocked(code) = view.volumes.access {
            return Ok(Rejected(code));
        }
        let PermanentConfig::Service(service) = &view.resource.spec.workload else {
            return Ok(Rejected(ErrorCode::InvalidRequest));
        };
        if slots.is_empty() || view.volumes.node != Some(self.node) {
            return Ok(Held(VolumeHold::Attachment));
        }

        // Check the whole set before the first mount. A duplicate slot cannot
        // stand in for another volume, even if it belongs to the same permit.
        let mut requested = BTreeMap::new();
        for member in &service.containers {
            // A valid service label may start with a digit. The container
            // engine cannot use that member name, even for an otherwise
            // valid committed service.
            let Ok(name) = MemberName::try_from(member.name.clone()) else {
                return Ok(Rejected(ErrorCode::InvalidRequest));
            };
            for volume in &member.volumes {
                let Some(path) = volume
                    .destination
                    .as_deref()
                    .filter(|p| service_volume_destination_valid(p))
                else {
                    return Ok(Held(VolumeHold::Attachment));
                };
                if requested.insert(volume.id, (name.clone(), path)).is_some() {
                    return Ok(Held(VolumeHold::Attachment));
                }
            }
        }
        let mut planned = Vec::new();
        for slot in slots {
            let Some((member, path)) = requested.remove(&slot.object.id) else {
                return Ok(Held(VolumeHold::Attachment));
            };
            if slot.work != work {
                return Ok(Rejected(ErrorCode::PermanentReportStale));
            }
            planned.push((slot, member, path));
        }
        if !requested.is_empty() {
            return Ok(Held(VolumeHold::Attachment));
        }

        // A pending writer may be waiting for its siblings' attach reports.
        // Advance the others, but never bind a subset of the replica.
        let mut ready = Vec::new();
        let count = planned.len();
        for (slot, member, path) in planned {
            let id = slot.object.id;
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
}
