//! Keep the executor's live writers across independent control exchanges.
//! The launch path receives attachment identities, never a worker-supplied path.
use super::{
    bindings::destinations, ServiceVolumeAction, ServiceVolumeSlot, WriterJob, WriterState,
};
use crate::storage_host::{
    local::{unpin, LocalVolumeDriver, ServiceMount, ServiceVolume},
    member::WriterReceipt,
    VolumeFault,
};
use canaveral_container::{Runtime, VerifiedTool};
use canaveral_domain::{
    volume_engine_id, volume_object, ErrorCode, NodeActor, PermanentWork, ServiceSpec,
    VolumeOperation,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

const HELD: ErrorCode = ErrorCode::VolumeNotReady;

pub struct ServiceWriters {
    host: NodeActor,
    mount: ServiceMount,
    slots: Mutex<BTreeMap<Uuid, ServiceVolumeSlot<ServiceVolume>>>,
}

impl ServiceWriters {
    pub fn new(
        host: NodeActor,
        disks: &Path,
        root: PathBuf,
        mkfs: VerifiedTool,
    ) -> Result<Self, ErrorCode> {
        // Both must be separate, pre-existing private roots. The mount
        // path and formatter are checked again at the actual effect.
        if disks.canonicalize().map_err(|_| HELD)? != disks
            || root.starts_with(disks)
            || disks.starts_with(&root)
        {
            return Err(HELD);
        }
        ServiceMount::checked_root(&root).map_err(|_| HELD)?;
        Ok(Self {
            host,
            mount: ServiceMount { root, mkfs },
            slots: Mutex::default(),
        })
    }

    pub(crate) fn apply(
        &self,
        driver: &LocalVolumeDriver,
        runtime: &Mutex<Runtime>,
        job: &WriterJob,
    ) -> Result<WriterReceipt, ErrorCode> {
        let receipt = job.receipt()?;
        let dispatch = job.copy.dispatch.ok_or(HELD)?;
        let work = dispatch.consumer.ok_or(HELD)?;
        let mut slots = self.slots.lock().map_err(|_| HELD)?;
        let key = volume_engine_id(job.object);
        let fresh = ServiceVolumeSlot::new(work, job.object.id).ok_or(HELD)?;
        if work.node() != self.host || job.copy.node != self.host || fresh.object != job.object {
            return Err(ErrorCode::VolumeReportAuthority);
        }
        let before_release = || {
            let mut runtime = runtime.lock().map_err(|_| VolumeFault::Closed)?;
            unpin(&mut runtime, work)
        };
        let releasing = dispatch.operation == VolumeOperation::Detach;
        let slot = if releasing {
            let Some(slot) = slots.get_mut(&key) else {
                driver
                    .recover_service_writer(self.host, job, before_release)
                    .map_err(|_| HELD)?;
                return Ok(receipt);
            };
            slot
        } else {
            // A lost detach acknowledgement can leave a closed slot.
            // Only a new grant may retire it. Never replace a live holder.
            if slots.get(&key).is_some_and(|s| {
                s.work != work
                    && s.writer
                        .as_ref()
                        .is_none_or(|w| w.state == WriterState::Released)
            }) {
                slots.remove(&key);
            }
            slots.entry(key).or_insert(fresh)
        };
        if slot.work != work {
            return Err(ErrorCode::VolumeWriterBusy);
        }
        let action = if releasing {
            ServiceVolumeAction::Release
        } else {
            ServiceVolumeAction::Prepare(&self.mount)
        };
        slot.apply_writer(driver, job, action, before_release)
            .map_err(|_| HELD)?;
        Ok(receipt)
    }

    pub(crate) fn reported(&self, job: &WriterJob) -> Result<(), ErrorCode> {
        let mut slots = self.slots.lock().map_err(|_| HELD)?;
        let key = volume_engine_id(job.object);
        if slots.get(&key).is_some_and(|s| {
            job.copy.dispatch.and_then(|d| d.consumer) == Some(s.work)
                && s.writer.as_ref().is_some_and(|w| {
                    w.state == WriterState::Released
                        && w.copy == (job.copy.id, job.copy.engine_generation, job.copy.epoch)
                })
        }) {
            slots.remove(&key);
        }
        Ok(())
    }

    /// Run only for an authorized launch intent. Validate the entire set
    /// before pinning any member. The runtime checks the pins again on create.
    pub fn bind(
        &self,
        runtime: &Mutex<Runtime>,
        work: PermanentWork,
        service: &ServiceSpec,
    ) -> Result<(), ErrorCode> {
        let project = work.object.collection.project().ok_or(HELD)?;
        let requested = destinations::<()>(service).map_err(|_| HELD)?;
        let slots = self.slots.lock().map_err(|_| HELD)?;
        if self.host != work.node()
            || requested.is_empty()
            || slots.values().filter(|s| s.work == work).count() != requested.len()
        {
            return Err(HELD);
        }
        let mut ready = Vec::new();
        for (id, (member, path)) in requested {
            let object = volume_object(project, id);
            let slot = slots
                .get(&volume_engine_id(object))
                .filter(|s| s.work == work && s.object == object)
                .ok_or(HELD)?;
            let writer = slot
                .writer
                .as_ref()
                .filter(|w| w.state == WriterState::Mounted)
                .ok_or(HELD)?;
            ready.push((&writer.holder, member, path));
        }
        // Both bind and release take the slots lock before the runtime.
        let mut runtime = runtime.lock().map_err(|_| HELD)?;
        for (holder, member, path) in ready {
            holder.bind(&mut runtime, &member, path).map_err(|_| HELD)?;
        }
        Ok(())
    }
}
