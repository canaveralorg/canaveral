//! Bounded storage discovery for a service executor. The live mounts belong
//! to the permit, even between the last attach report and launch dispatch.
use super::super::WriterState;
use super::{
    HostResult, Phase, ServiceVolumeDriver, ServiceVolumeSet, ServiceVolumeSlot, ServiceVolumeStep,
    StorageHost, VolumeFault, VolumeHold,
};
use canaveral_domain::{
    Applied, ErrorCode, Mutation, NodeActor, PermanentWork, PlacementTime, QueryKind,
    RemoteDispatch, RemoteVolumeWork, ServiceVolumeCopy, Store, StoreError, Version, View,
};
use std::collections::{btree_map::Entry, BTreeMap, VecDeque};
use uuid::Uuid;

pub struct ServiceVolumeAdmission {
    pub enrolment_key: String,
    pub controller: NodeActor,
    pub time: PlacementTime,
}

#[derive(Debug, Eq, PartialEq)]
pub enum ServiceVolumeScan {
    End,
    Skipped,
    Rejected(ErrorCode),
    Visited {
        work: PermanentWork,
        step: ServiceVolumeStep<()>,
    },
}

/// Kept by one executor. Never rebuild a live writer from an attachment
/// report. A newly started executor can still cancel unused grants.
pub struct ServiceVolumeRuns<H> {
    after: Option<Uuid>,
    sets: BTreeMap<Version, ServiceVolumeSet<H>>,
    confirming: VecDeque<Version>,
}

impl<H> Default for ServiceVolumeRuns<H> {
    fn default() -> Self {
        Self {
            after: None,
            sets: BTreeMap::new(),
            confirming: VecDeque::new(),
        }
    }
}

impl<H> ServiceVolumeRuns<H> {
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }

    /// The launch path still verifies every holder against the committed
    /// execution in prepare_service_bindings. Discovery never binds a pin.
    pub fn for_dispatch(&mut self, dispatch: &RemoteDispatch) -> Option<&mut ServiceVolumeSet<H>> {
        let set = self.sets.get_mut(&dispatch.work.permit.id)?;
        (set.work == dispatch.work
            && set.phase == Phase::Validated
            && !set.slots.is_empty()
            && set.slots.iter().all(|slot| {
                slot.writer
                    .as_ref()
                    .is_some_and(|writer| writer.state == WriterState::Mounted)
            }))
        .then_some(set)
    }
}

impl<H> ServiceVolumeSet<H> {
    fn discovered(work: PermanentWork, copies: &[ServiceVolumeCopy]) -> Result<Self, StoreError> {
        let mut slots = Vec::with_capacity(copies.len());
        for &copy in copies {
            let mut slot =
                ServiceVolumeSlot::new(work, copy.object.id).ok_or(StoreError::Corrupt)?;
            if slot.object != copy.object {
                return Err(StoreError::Corrupt);
            }
            slot.expected = Some(copy);
            slots.push(slot);
        }
        Ok(Self::new(work, slots))
    }
}

impl<D: ServiceVolumeDriver> StorageHost<D> {
    /// A detach can commit even if the caller loses its answer. The next
    /// discovery page may have no entry for the old permit at all. Confirm
    /// only locally released or unused slots, without requesting any effect.
    async fn confirm_release(
        &self,
        store: &impl Store,
        runs: &mut ServiceVolumeRuns<D::Holder>,
    ) -> HostResult<()> {
        let Some(&id) = runs.confirming.front() else {
            return Ok(());
        };
        let set = runs.sets.get_mut(&id).ok_or(StoreError::Corrupt)?;
        let mut retry = false;
        let mut i = 0;
        while i < set.slots.len() {
            let slot = &set.slots[i];
            if slot
                .writer
                .as_ref()
                .is_some_and(|w| w.state != WriterState::Released)
            {
                i += 1;
                continue;
            }
            let gone = match self
                .read(
                    store,
                    QueryKind::VolumeCopy {
                        object: slot.object,
                    },
                )
                .await?
            {
                Ok(View::VolumeCopy { copy, .. }) => {
                    copy.is_none_or(|copy| copy.attachment.is_none_or(|a| a.work != slot.work))
                }
                Err(ErrorCode::NotFound) => true,
                Ok(_) => return Err(StoreError::Corrupt.into()),
                Err(_) => false,
            };
            if gone {
                set.slots.remove(i);
            } else {
                // A timed-out detach can still commit after this read.
                // Keep confirming until this permit no longer owns the slot.
                retry = true;
                i += 1;
            }
        }
        // Rotate unconfirmed releases behind the other permits.
        runs.confirming.pop_front();
        if retry {
            runs.confirming.push_back(id);
        } else if set.slots.is_empty() {
            runs.sets.remove(&id);
        }
        Ok(())
    }

    /// Examine one entry. Use fresh admission for every page, including
    /// retries. Only the separate launch path can turn holders into mounts.
    pub(crate) async fn scan_service_volumes(
        &mut self,
        store: &impl Store,
        runs: &mut ServiceVolumeRuns<D::Holder>,
        admission: ServiceVolumeAdmission,
        mount: &D::Mount,
        unpin: impl FnMut(PermanentWork) -> Result<(), VolumeFault>,
    ) -> HostResult<ServiceVolumeScan> {
        use ServiceVolumeScan::{End, Rejected, Skipped, Visited};
        let query = QueryKind::RemoteVolumeWork {
            after: runs.after,
            enrolment_key: admission.enrolment_key,
            controller: admission.controller,
            time: admission.time,
        };
        let (step, next_after) = match self.read(store, query).await? {
            Ok(View::RemoteVolumeWork { step, next_after }) => (step, next_after),
            Err(code) => return Ok(Rejected(code)),
            Ok(_) => return Err(StoreError::Corrupt.into()),
        };
        self.confirm_release(store, runs).await?;
        runs.after = next_after;
        let Some(step) = step else {
            return Ok(if next_after.is_some() { Skipped } else { End });
        };
        let (work, copies, releasing) = match *step {
            RemoteVolumeWork::Grant { work } => {
                if work.node() != self.node {
                    return Ok(Rejected(ErrorCode::VolumeReportAuthority));
                }
                let mutation = Mutation::GrantVolumeAttachments { work };
                let step = match self.propose(store, mutation, None, Uuid::new_v4()).await? {
                    Applied::Empty => ServiceVolumeStep::Pending,
                    Applied::Rejected(code) => ServiceVolumeStep::Rejected(code),
                    _ => return Err(StoreError::Corrupt.into()),
                };
                return Ok(Visited { work, step });
            }
            RemoteVolumeWork::Prepare { work, copies } => (work, copies, false),
            RemoteVolumeWork::Release { work, copies } => (work, copies, true),
        };
        if work.node() != self.node {
            return Ok(Rejected(ErrorCode::VolumeReportAuthority));
        }
        let id = work.permit.id;
        let set = match runs.sets.entry(id) {
            Entry::Vacant(entry) => entry.insert(ServiceVolumeSet::discovered(work, &copies)?),
            Entry::Occupied(entry) => entry.into_mut(),
        };
        if set.work != work
            || !set
                .slots
                .iter()
                .map(|slot| slot.expected)
                .eq(copies.into_iter().map(Some))
        {
            return Ok(Visited {
                work,
                step: ServiceVolumeStep::Held(VolumeHold::Stale),
            });
        }
        let step = if releasing {
            // Set before the first effect so cancellation and lost replies
            // take the same read-only confirmation path.
            if !runs.confirming.contains(&id) {
                runs.confirming.push_back(id);
            }
            let step = self.release_service_bindings(store, set, unpin).await?;
            if set.slots.is_empty() {
                runs.sets.remove(&id);
                runs.confirming.retain(|pending| *pending != id);
            }
            step
        } else {
            match self
                .prepare_service_bindings(store, set, mount, |_, _, _| Ok(()))
                .await?
            {
                ServiceVolumeStep::Ready(_) | ServiceVolumeStep::Pending => {
                    ServiceVolumeStep::Pending
                }
                ServiceVolumeStep::Held(reason) => ServiceVolumeStep::Held(reason),
                ServiceVolumeStep::Rejected(code) => ServiceVolumeStep::Rejected(code),
                ServiceVolumeStep::Released => return Err(StoreError::Corrupt.into()),
            }
        };
        Ok(Visited { work, step })
    }
}
