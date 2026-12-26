//! Control decides which service, grant and copy to advance. The worker
//! can only acknowledge that same outstanding operation on a fresh scan.
use super::{unavailable, Member, Reply, VolumeAuthority, WriterJob};
use crate::storage_host::ServiceVolumeStep;
use canaveral_domain::{
    volume_engine_id, volume_object, Applied, ErrorCode, Mutation, Object, PermanentWork,
    PlacementTime, QueryKind, RemoteVolumeWork, Store, Version, View, VolumeCopy, VolumeDispatch,
    VolumeEvent, VolumeExposure, VolumeOperation, VolumePlacement, VolumeState,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const DENIED: ErrorCode = ErrorCode::VolumeReportAuthority;
const HELD: ErrorCode = ErrorCode::VolumeNotReady;
const ATTACH: VolumeOperation = VolumeOperation::Attach {
    exposure: VolumeExposure::Path,
};

/// A receipt identifies an operation. Control supplies the report sequence,
/// consumer and event. A detach must echo the committed stop proof.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WriterReceipt {
    volume: Uuid,
    copy: Uuid,
    permit: Version,
    epoch: Version,
    generation: Version,
    operation: Version,
    proof: Option<Uuid>,
}

impl WriterReceipt {
    fn for_dispatch(
        object: Object,
        copy: &VolumeCopy,
        dispatch: VolumeDispatch,
    ) -> Result<Self, ErrorCode> {
        let work = dispatch.consumer.ok_or(DENIED)?;
        if dispatch.epoch != copy.epoch
            || dispatch.engine_generation != copy.engine_generation
            || copy.dispatch != Some(dispatch)
            || copy.attachment.is_none_or(|a| a.work != work)
            || !matches!(
                (dispatch.operation, dispatch.proof_id),
                (ATTACH, None) | (VolumeOperation::Detach, Some(_))
            )
        {
            return Err(DENIED);
        }
        Ok(Self {
            volume: volume_engine_id(object),
            copy: copy.id,
            permit: work.permit.id,
            epoch: dispatch.epoch,
            generation: dispatch.generation,
            operation: dispatch.operation_id,
            proof: dispatch.proof_id,
        })
    }
}

impl WriterJob {
    pub fn receipt(&self) -> Result<WriterReceipt, ErrorCode> {
        WriterReceipt::for_dispatch(self.object, &self.copy, self.copy.dispatch.ok_or(DENIED)?)
    }
}

impl Member<'_> {
    async fn local_copy(
        &self,
        store: &impl Store,
        object: Object,
    ) -> Result<(canaveral_domain::Volume, VolumeCopy), ErrorCode> {
        if object.collection.project().map(|p| p.organisation_id) != Some(self.organisation_id) {
            return Err(DENIED);
        }
        let owner = VolumeAuthority { node: self.host };
        let View::VolumeCopy {
            volume,
            copy: Some(copy),
        } = owner
            .read(store, QueryKind::VolumeCopy { object })
            .await
            .map_err(unavailable)??
        else {
            return Err(HELD);
        };
        if copy.stale
            || copy.node != self.host
            || volume.spec.placement
                != (VolumePlacement::Local {
                    node_id: self.host.node_id,
                })
        {
            return Err(HELD);
        }
        Ok((*volume, *copy))
    }

    async fn grant_local(&self, store: &impl Store, work: PermanentWork) -> Result<(), ErrorCode> {
        let owner = VolumeAuthority { node: self.host };
        let query = QueryKind::PermanentExecution {
            object: work.object,
            replica: work.replica,
        };
        let View::PermanentExecution(view) =
            owner.read(store, query).await.map_err(unavailable)??
        else {
            return Err(HELD);
        };
        if view.permit != Some(work.permit) || !view.runnable {
            return Err(HELD);
        }
        // A grant covers the whole replica. Never take a partial set or
        // strand a scheduled or replicated volume on this local-only path.
        for id in view.resource.spec.volume_ids() {
            self.local_copy(store, volume_object(view.resource.project, id))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn writer(
        &self,
        store: &impl Store,
        after: Option<Uuid>,
        receipt: Option<&WriterReceipt>,
        now: impl Fn() -> Result<PlacementTime, ErrorCode>,
        notify: impl Fn(),
    ) -> Result<Reply, ErrorCode> {
        let owner = VolumeAuthority { node: self.host };
        let query = QueryKind::RemoteVolumeWork {
            after,
            enrolment_key: self.enrolment_key.into(),
            controller: self.controller,
            time: now()?,
        };
        let View::RemoteVolumeWork { step, next_after } =
            owner.read(store, query).await.map_err(unavailable)??
        else {
            return Err(HELD);
        };
        let Some(step) = step else {
            return if receipt.is_some() {
                Err(DENIED)
            } else {
                Ok(Reply::Writer {
                    next_after,
                    job: None,
                })
            };
        };
        let outcome = self
            .advance_writer(store, *step, receipt, now, notify)
            .await;
        writer_page(next_after, receipt.is_some(), outcome)
    }

    async fn advance_writer(
        &self,
        store: &impl Store,
        step: RemoteVolumeWork,
        receipt: Option<&WriterReceipt>,
        now: impl Fn() -> Result<PlacementTime, ErrorCode>,
        notify: impl Fn(),
    ) -> Result<Option<Box<WriterJob>>, ErrorCode> {
        let owner = VolumeAuthority { node: self.host };
        let (work, copies, releasing) = match step {
            RemoteVolumeWork::Grant { work } => (work, None, false),
            RemoteVolumeWork::Prepare { work, copies } => (work, Some(copies), false),
            RemoteVolumeWork::Release { work, copies } => (work, Some(copies), true),
        };
        if work.node() != self.host
            || work.object.collection.project().map(|p| p.organisation_id)
                != Some(self.organisation_id)
        {
            return Err(DENIED);
        }
        let Some(copies) = copies else {
            if receipt.is_some() {
                return Err(DENIED);
            }
            self.grant_local(store, work).await?;
            self.admitted(store, now()?, None).await?;
            match owner
                .propose(
                    store,
                    Mutation::GrantVolumeAttachments { work },
                    None,
                    Uuid::new_v4(),
                )
                .await
                .map_err(unavailable)?
            {
                Applied::Empty => notify(),
                Applied::Rejected(code) => return Err(code),
                _ => return Err(HELD),
            }
            return Ok(None);
        };

        // Advance at most one copy of this committed set. Re-read it
        // even on acknowledgement. Nothing here accepts a worker path.
        for expected in copies {
            let object = expected.object;
            let (volume, copy) = self.local_copy(store, object).await?;
            let attachment = copy.attachment.filter(|a| a.work == work).ok_or(HELD)?;
            if (copy.id, volume.generation, copy.epoch)
                != (expected.copy_id, expected.generation, expected.epoch)
            {
                return Err(HELD);
            }
            if !releasing {
                if attachment.held
                    || volume.state != VolumeState::Desired
                    || copy.observed_bytes != Some(volume.spec.size_bytes)
                {
                    return Err(HELD);
                }
                if attachment.attached && copy.dispatch.is_none() {
                    continue;
                }
            }
            let operation = if releasing {
                VolumeOperation::Detach
            } else {
                ATTACH
            };
            self.admitted(store, now()?, None).await?;
            if let Some(dispatch) = copy.dispatch {
                if dispatch.consumer != Some(work) {
                    return Err(DENIED);
                }
                let event = if let Some(receipt) = receipt {
                    if dispatch.operation != operation
                        || WriterReceipt::for_dispatch(object, &copy, dispatch)? != *receipt
                    {
                        return Err(DENIED);
                    }
                    Some(if releasing {
                        VolumeEvent::Detached {
                            proof_id: dispatch.proof_id,
                        }
                    } else {
                        VolumeEvent::Attached
                    })
                } else if releasing && dispatch.operation == ATTACH {
                    // A stopped permit can still have an unanswered attach.
                    // Close it as uncertain. Never infer a successful unmount.
                    Some(VolumeEvent::DetachUnknown)
                } else {
                    None
                };
                if let Some(event) = event {
                    match owner
                        .report_service_volume::<()>(store, object, &copy, dispatch, event)
                        .await
                        .map_err(unavailable)?
                    {
                        ServiceVolumeStep::Pending => notify(),
                        ServiceVolumeStep::Rejected(code) => return Err(code),
                        _ => return Err(HELD),
                    }
                    return Ok(None);
                }
            }
            if receipt.is_some() {
                return Err(DENIED);
            }
            match owner
                .begin_writer(store, work, object, volume.generation, &copy, operation)
                .await
                .map_err(unavailable)?
            {
                ServiceVolumeStep::Released => {
                    notify();
                    return Ok(None);
                }
                ServiceVolumeStep::Ready(job) => {
                    self.admitted(store, now()?, None).await?;
                    return Ok(Some(Box::new(job)));
                }
                ServiceVolumeStep::Rejected(code) => return Err(code),
                _ => return Err(HELD),
            }
        }
        if receipt.is_some() {
            Err(DENIED)
        } else {
            Ok(None)
        }
    }
}

// The run index can contain a held or non-local volume ahead of another
// service's detach. Advance only a read cursor past that run. Never turn
// a rejected receipt, lost authority or a store error into an acknowledgement.
fn writer_page(
    next_after: Option<Uuid>,
    reporting: bool,
    outcome: Result<Option<Box<WriterJob>>, ErrorCode>,
) -> Result<Reply, ErrorCode> {
    match (reporting, outcome) {
        (false, Err(HELD | ErrorCode::VolumeWriterBusy)) => Ok(Reply::Writer {
            next_after,
            job: None,
        }),
        (_, Err(code)) => Err(code),
        (false, Ok(job)) => Ok(Reply::Writer { next_after, job }),
        (true, Ok(None)) => Ok(Reply::Reported),
        (true, Ok(Some(_))) => Err(DENIED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_writer_advances_only_the_read_cursor() {
        let next = Some(Uuid::new_v4());
        for code in [HELD, ErrorCode::VolumeWriterBusy] {
            assert!(matches!(
                writer_page(next, false, Err(code)),
                Ok(Reply::Writer { next_after, job: None }) if next_after == next
            ));
            assert!(matches!(writer_page(next, true, Err(code)), Err(err) if err == code));
        }
        for code in [DENIED, ErrorCode::Unavailable] {
            assert!(matches!(writer_page(next, false, Err(code)), Err(err) if err == code));
        }
    }
}
