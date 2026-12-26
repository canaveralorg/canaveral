use super::{HostResult, StorageHost, VolumeAuthority, VolumeDriver, VolumeFault, VolumeHold};
use canaveral_domain::{
    volume_engine_id, volume_object, Applied, Collection, ErrorCode, Mutation, NodeActor, Object,
    PermanentKind, PermanentWork, QueryKind, ServiceVolumeCopy, Store, StoreError, Version, View,
    VolumeAccess, VolumeCopy, VolumeDispatch, VolumeEngineFloor, VolumeEvent, VolumeExposure,
    VolumeOperation, VolumeReport, VolumeState,
};
use uuid::Uuid;

#[cfg(any(test, target_os = "linux"))]
mod bindings;
#[cfg(target_os = "linux")]
pub(super) mod enrolled;
#[cfg(any(test, target_os = "linux"))]
pub use bindings::{
    ServiceVolumeAdmission, ServiceVolumeRuns, ServiceVolumeScan, ServiceVolumeSet,
};

/// The executor's volume effects. Only the live holder can mount or release
/// a writer. Release must flush and unmount before giving up the disk lock.
pub trait ServiceVolumeDriver: VolumeDriver {
    type Holder;
    type Mount;

    fn acquire_writer(
        &self,
        node: NodeActor,
        work: PermanentWork,
        object: Object,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<Self::Holder, VolumeFault>;

    fn mount_writer(
        &self,
        holder: &mut Self::Holder,
        mount: &Self::Mount,
    ) -> Result<(), VolumeFault>;

    fn verify_mount(&self, holder: &Self::Holder) -> Result<(), VolumeFault>;

    fn release_writer(
        &self,
        node: NodeActor,
        holder: &mut Self::Holder,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<(), VolumeFault>;
}

/// One volume of an exact replica permit. Keep this with the executor's
/// live execution through report retries. Restart starts with an empty slot.
pub struct ServiceVolumeSlot<H> {
    work: PermanentWork,
    object: Object,
    // Discovery pins the store generation, distinct from the engine's
    // generation held by a live writer.
    expected: Option<ServiceVolumeCopy>,
    writer: Option<Writer<H>>,
}

struct Writer<H> {
    copy: (Uuid, Version, Version),
    holder: H,
    state: WriterState,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WriterState {
    Acquired,
    Mounted,
    Released,
}

impl<H> ServiceVolumeSlot<H> {
    pub fn new(work: PermanentWork, volume_id: Uuid) -> Option<Self> {
        let Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        } = work.object.collection
        else {
            return None;
        };
        Some(Self {
            work,
            object: volume_object(project, volume_id),
            expected: None,
            writer: None,
        })
    }
}

/// A prepare call needs the executor's verified mount configuration. A
/// release call still waits for the domain's committed stop evidence.
pub enum ServiceVolumeAction<'a, M> {
    Prepare(&'a M),
    Release,
}

#[derive(Debug, Eq, PartialEq)]
pub enum ServiceVolumeStep<T> {
    Pending,
    Ready(T),
    Released,
    Held(VolumeHold),
    Rejected(ErrorCode),
}

impl<D: ServiceVolumeDriver> StorageHost<D> {
    /// Advance an existing service grant by one dispatch and report. The
    /// scheduler grants the whole replica's required set separately. The
    /// executor can bind a holder only after the attached report commits.
    pub async fn service_volume<'a>(
        &mut self,
        store: &impl Store,
        slot: &'a mut ServiceVolumeSlot<D::Holder>,
        action: ServiceVolumeAction<'_, D::Mount>,
    ) -> HostResult<ServiceVolumeStep<&'a D::Holder>> {
        self.step_service_volume(store, slot, action, || Ok(()))
            .await
    }

    async fn step_service_volume<'a>(
        &mut self,
        store: &impl Store,
        slot: &'a mut ServiceVolumeSlot<D::Holder>,
        action: ServiceVolumeAction<'_, D::Mount>,
        before_release: impl FnOnce() -> Result<(), VolumeFault>,
    ) -> HostResult<ServiceVolumeStep<&'a D::Holder>> {
        use ServiceVolumeStep::*;
        if slot.work.node() != self.node {
            return Ok(Rejected(ErrorCode::VolumeReportAuthority));
        }
        let releasing = matches!(action, ServiceVolumeAction::Release);
        let object = slot.object;
        let (volume, copy) = match self.read(store, QueryKind::VolumeCopy { object }).await? {
            Ok(View::VolumeCopy {
                volume,
                copy: Some(copy),
            }) => (volume, copy),
            Ok(View::VolumeCopy { copy: None, .. }) | Err(ErrorCode::NotFound) => {
                return Ok(
                    if releasing
                        && slot
                            .writer
                            .as_ref()
                            .is_none_or(|writer| writer.state == WriterState::Released)
                    {
                        slot.writer = None;
                        Released
                    } else {
                        Held(VolumeHold::Attachment)
                    },
                );
            }
            Ok(_) => return Err(StoreError::Corrupt.into()),
            Err(code) => return Ok(Rejected(code)),
        };
        if copy.stale || copy.node != self.node {
            return Ok(Held(VolumeHold::Stale));
        }
        let identity = (copy.id, copy.engine_generation, copy.epoch);
        // A successor can take the same copy between our detach report and
        // its confirmation, including after a lost reply. Only retire a
        // locally released writer. Never dispatch against the newer grant.
        if releasing
            && slot.writer.as_ref().is_some_and(|writer| {
                let (id, generation, epoch) = writer.copy;
                writer.state == WriterState::Released
                    && copy.id == id
                    && copy.engine_generation == generation
                    && copy.epoch > epoch
                    && copy.attachment.is_none_or(|a| a.work != slot.work)
            })
        {
            slot.writer = None;
            return Ok(Released);
        }
        if slot
            .writer
            .as_ref()
            .is_some_and(|writer| writer.copy != identity)
        {
            return Ok(Held(VolumeHold::Stale));
        }
        let Some(attachment) = copy.attachment else {
            if releasing
                && slot
                    .writer
                    .as_ref()
                    .is_none_or(|writer| writer.state == WriterState::Released)
            {
                slot.writer = None;
                return Ok(Released);
            }
            return Ok(Held(VolumeHold::Attachment));
        };
        if attachment.work != slot.work {
            // An unused grant can close in Begin without a report. If
            // that reply was lost, a new owner proves this slot has no
            // remaining grant. Do not send a detach for the new owner.
            if releasing && slot.writer.is_none() {
                return Ok(Released);
            }
            return Ok(Rejected(ErrorCode::VolumeWriterBusy));
        }
        if slot.expected.is_some_and(|expected| {
            expected.object != object
                || expected.copy_id != copy.id
                || expected.generation != volume.generation
                || expected.epoch != copy.epoch
        }) {
            return Ok(Held(VolumeHold::Stale));
        }

        let attach = VolumeOperation::Attach {
            exposure: VolumeExposure::Path,
        };
        let operation = match &action {
            ServiceVolumeAction::Prepare(_) => {
                if attachment.held
                    || volume.state != VolumeState::Desired
                    || copy.observed_bytes != Some(volume.spec.size_bytes)
                {
                    return Ok(Held(VolumeHold::Attachment));
                }
                if attachment.attached && copy.dispatch.is_none() {
                    let Some(writer) = slot
                        .writer
                        .as_ref()
                        .filter(|writer| writer.state == WriterState::Mounted)
                    else {
                        return Ok(Held(VolumeHold::Attachment));
                    };
                    if let Err(fault) = self.driver.verify_mount(&writer.holder) {
                        return Ok(Held(VolumeHold::Fault(fault)));
                    }
                    let work = slot.work;
                    return Ok(
                        match self
                            .read(
                                store,
                                QueryKind::PermanentExecution {
                                    object: work.object,
                                    replica: work.replica,
                                },
                            )
                            .await?
                        {
                            Ok(View::PermanentExecution(view))
                                if view.runnable && view.permit == Some(work.permit) =>
                            {
                                match view.volumes.access {
                                    VolumeAccess::Ready => Ready(&writer.holder),
                                    VolumeAccess::RequiresAttachment => Pending,
                                    VolumeAccess::Blocked(_) => Held(VolumeHold::Attachment),
                                }
                            }
                            Ok(View::PermanentExecution(_)) => Held(VolumeHold::Attachment),
                            Err(code) => Rejected(code),
                            Ok(_) => return Err(StoreError::Corrupt.into()),
                        },
                    );
                }
                attach
            }
            ServiceVolumeAction::Release => {
                if let Some(dispatch) = copy
                    .dispatch
                    .filter(|dispatch| dispatch.operation == attach)
                {
                    if dispatch.consumer != Some(slot.work) {
                        return Ok(Held(VolumeHold::Attachment));
                    }
                    // Attachment never reached readiness. Close the pending
                    // attach as uncertain. The next Detach still needs stop.
                    return VolumeAuthority { node: self.node }
                        .report_service_volume(
                            store,
                            object,
                            &copy,
                            dispatch,
                            VolumeEvent::DetachUnknown,
                        )
                        .await;
                }
                if attachment.first_dispatch.is_some() && slot.writer.is_none() {
                    return Ok(Held(VolumeHold::Attachment));
                }
                VolumeOperation::Detach
            }
        };
        if copy
            .dispatch
            .is_some_and(|dispatch| dispatch.operation != operation)
        {
            return Ok(Held(VolumeHold::Attachment));
        }
        if !self.open && (attachment.first_dispatch.is_some() || !releasing) {
            let committed = match self.floors(store).await? {
                Ok(floors) => floors,
                Err(code) => return Ok(Rejected(code)),
            };
            if let Err(fault) = self.driver.open(&committed) {
                return Ok(Held(VolumeHold::Fault(fault)));
            }
            self.open = true;
        }

        // Even a replay asks the domain again. A cached Begin reply cannot
        // reauthorize an attach after the permit was withdrawn.
        let owner = VolumeAuthority { node: self.node };
        let job = match owner
            .begin_writer(
                store,
                slot.work,
                object,
                volume.generation,
                &copy,
                operation,
            )
            .await?
        {
            Ready(job) => job,
            Released if slot.writer.is_none() => return Ok(Released),
            Rejected(code) => return Ok(Rejected(code)),
            Held(hold) => return Ok(Held(hold)),
            _ => return Err(StoreError::Corrupt.into()),
        };
        let event = match slot.apply_writer(&self.driver, &job, action, before_release) {
            Ok(event) => event,
            Err(reason) => return Ok(Held(reason)),
        };
        owner
            .report_service_volume(
                store,
                object,
                &job.copy,
                job.copy.dispatch.ok_or(StoreError::Corrupt)?,
                event,
            )
            .await
    }
}

/// One operation committed for a specific writer. Only control obtains this
/// from the store. The host still needs its live handle to release a writer.
#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct WriterJob {
    pub(super) object: Object,
    pub(super) copy: VolumeCopy,
    pub(super) floor: VolumeEngineFloor,
}

impl VolumeAuthority {
    pub(super) async fn begin_writer(
        &self,
        store: &impl Store,
        work: PermanentWork,
        object: Object,
        generation: Version,
        copy: &VolumeCopy,
        operation: VolumeOperation,
    ) -> HostResult<ServiceVolumeStep<WriterJob>> {
        use ServiceVolumeStep::*;
        let identity = (copy.id, copy.engine_generation, copy.epoch);
        let Some(attachment) = copy.attachment.filter(|a| a.work == work) else {
            return Ok(Held(VolumeHold::Attachment));
        };
        let mutation = Mutation::BeginVolumeOperation {
            object,
            copy_id: copy.id,
            generation,
            epoch: copy.epoch,
            operation,
        };
        let dispatch = match self.propose(store, mutation, None, Uuid::new_v4()).await? {
            Applied::VolumeDispatch(dispatch)
                if dispatch.consumer == Some(work) && dispatch.operation == operation =>
            {
                dispatch
            }
            // The domain closes an unused grant directly. There was no
            // writer, detach dispatch or later report to wait for.
            Applied::Empty | Applied::Resource(_)
                if operation == VolumeOperation::Detach && attachment.first_dispatch.is_none() =>
            {
                return Ok(Released);
            }
            Applied::Rejected(code) => return Ok(Rejected(code)),
            _ => return Err(StoreError::Corrupt.into()),
        };
        let copy = match self.read(store, QueryKind::VolumeCopy { object }).await? {
            Ok(View::VolumeCopy {
                copy: Some(copy), ..
            }) if copy.node == self.node
                && !copy.stale
                && copy.dispatch == Some(dispatch)
                && (copy.id, copy.engine_generation, copy.epoch) == identity =>
            {
                copy
            }
            Ok(View::VolumeCopy { .. }) | Err(ErrorCode::NotFound) => {
                return Ok(Held(VolumeHold::Stale))
            }
            Ok(_) => return Err(StoreError::Corrupt.into()),
            Err(code) => return Ok(Rejected(code)),
        };
        let volume_id = volume_engine_id(object);
        let floor = match self
            .read(store, QueryKind::VolumeEngineFloor { volume_id })
            .await?
        {
            Ok(View::VolumeEngineFloor(Some(floor)))
                if floor.volume_id == volume_id
                    && !floor.deleted
                    && (floor.copy_id, floor.generation, floor.epoch) == identity =>
            {
                floor
            }
            Ok(View::VolumeEngineFloor(_)) => return Ok(Held(VolumeHold::Floor)),
            Ok(_) => return Err(StoreError::Corrupt.into()),
            Err(code) => return Ok(Rejected(code)),
        };
        Ok(Ready(WriterJob {
            object,
            copy: *copy,
            floor,
        }))
    }

    pub(super) async fn report_service_volume<T>(
        &self,
        store: &impl Store,
        object: Object,
        copy: &VolumeCopy,
        dispatch: VolumeDispatch,
        event: VolumeEvent,
    ) -> HostResult<ServiceVolumeStep<T>> {
        let report = VolumeReport {
            operation_id: dispatch.operation_id,
            copy_id: copy.id,
            generation: dispatch.generation,
            epoch: dispatch.epoch,
            sequence: copy
                .observed_sequence
                .checked_add(1)
                .ok_or(StoreError::Corrupt)?,
            consumer: dispatch.consumer,
            event,
        };
        match self
            .propose(store, Mutation::ReportVolume { object, report }, None, ())
            .await?
        {
            Applied::Resource(_) | Applied::Empty => Ok(ServiceVolumeStep::Pending),
            Applied::Rejected(code) => Ok(ServiceVolumeStep::Rejected(code)),
            _ => Err(StoreError::Corrupt.into()),
        }
    }
}

impl<H> ServiceVolumeSlot<H> {
    /// The local and enrolled paths share the writer state machine. A
    /// retry may repeat a report but cannot acquire another disk handle.
    pub(super) fn apply_writer<D: ServiceVolumeDriver<Holder = H>>(
        &mut self,
        driver: &D,
        job: &WriterJob,
        action: ServiceVolumeAction<'_, D::Mount>,
        before_release: impl FnOnce() -> Result<(), VolumeFault>,
    ) -> Result<VolumeEvent, VolumeHold> {
        let WriterJob {
            object,
            copy,
            floor,
        } = *job;
        let node = self.work.node();
        let identity = (copy.id, copy.engine_generation, copy.epoch);
        let dispatch = copy.dispatch.ok_or(VolumeHold::Attachment)?;
        if self.object != object
            || node != copy.node
            || copy.stale
            || dispatch.consumer != Some(self.work)
            || copy.attachment.is_none_or(|a| a.work != self.work)
            || floor.volume_id != volume_engine_id(object)
            || floor.deleted
            || (floor.copy_id, floor.generation, floor.epoch) != identity
            || self
                .writer
                .as_ref()
                .is_some_and(|writer| writer.copy != identity)
        {
            return Err(VolumeHold::Stale);
        }
        match action {
            ServiceVolumeAction::Prepare(mount) => {
                if !floor.attach_authorized
                    || !matches!(
                        dispatch.operation,
                        VolumeOperation::Attach {
                            exposure: VolumeExposure::Path
                        }
                    )
                {
                    return Err(VolumeHold::Floor);
                }
                if self.writer.is_none() {
                    let holder = driver
                        .acquire_writer(node, self.work, object, &copy, floor)
                        .map_err(VolumeHold::Fault)?;
                    self.writer = Some(Writer {
                        copy: identity,
                        holder,
                        state: WriterState::Acquired,
                    });
                }
                let writer = self.writer.as_mut().expect("acquired writer");
                match writer.state {
                    WriterState::Acquired => {
                        driver
                            .mount_writer(&mut writer.holder, mount)
                            .map_err(VolumeHold::Fault)?;
                        writer.state = WriterState::Mounted;
                    }
                    WriterState::Mounted => driver
                        .verify_mount(&writer.holder)
                        .map_err(VolumeHold::Fault)?,
                    WriterState::Released => return Err(VolumeHold::Attachment),
                }
                Ok(VolumeEvent::Attached)
            }
            ServiceVolumeAction::Release => {
                let (Some(writer), Some(proof_id)) = (self.writer.as_mut(), dispatch.proof_id)
                else {
                    return Err(VolumeHold::Attachment);
                };
                if dispatch.operation != VolumeOperation::Detach {
                    return Err(VolumeHold::Attachment);
                }
                if writer.state != WriterState::Released {
                    // Drop the exact execution's unused runtime pins only
                    // after control committed stop and a detach dispatch.
                    before_release().map_err(VolumeHold::Fault)?;
                    driver
                        .release_writer(node, &mut writer.holder, &copy, floor)
                        .map_err(VolumeHold::Fault)?;
                    writer.state = WriterState::Released;
                }
                Ok(VolumeEvent::Detached {
                    proof_id: Some(proof_id),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests;
