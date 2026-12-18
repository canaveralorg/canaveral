use super::{FileStore, RecordError, Store};
use crate::{
    renewal::{Execution, LogId},
    ClockOrigin, Deadline, Instant, Timing,
};
use canaveral_vm::VmState;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::{fs::File, io, io::Read, path::PathBuf};
use uuid::Uuid;

/// A supervisor's original maintenance request for one exact execution.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceRequest {
    pub id: Uuid,
    pub execution: Execution,
    pub origin: ClockOrigin,
    pub sent: Instant,
}

/// Offer metadata supplied by the host daemon for a specific local request.
#[derive(Clone, Copy)]
pub struct VerifiedMaintenanceOffer {
    position: LogId,
    request: MaintenanceRequest,
    duration_ns: u64,
}

impl VerifiedMaintenanceOffer {
    /// The caller must authenticate the committed offer at this position and
    /// check that it names this host incarnation and the request challenge.
    pub fn from_verified(position: LogId, request: MaintenanceRequest, duration_ns: u64) -> Self {
        Self {
            position,
            request,
            duration_ns,
        }
    }
}

/// Evidence that the prospective deadline was durably prepared. The
/// supervisor's ordinary authority and watchdog continue on their own timer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedMaintenance {
    pub position: LogId,
    pub request: MaintenanceRequest,
    pub deadline: Deadline,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    request: MaintenanceRequest,
    prepared: Option<PreparedMaintenance>,
}

impl FileStore {
    /// Begin a maintenance request using the current supervisor's own origin
    /// and continuous-clock sample. A pending request can be replaced with a
    /// fresh challenge unless its durable preparation can still extend
    /// ordinary authority.
    pub fn begin_maintenance(
        &mut self,
        origin: ClockOrigin,
        now: Instant,
    ) -> Result<Option<MaintenanceRequest>, RecordError> {
        let Some((execution, ordinary)) = self.live_maintenance_execution(origin, now)? else {
            return Ok(None);
        };
        if self.maintenance_journal()?.is_some_and(|journal| {
            journal.request.execution == execution
                && journal.request.origin == origin
                && journal.prepared.is_some_and(|prepared| {
                    prepared.deadline.due > ordinary.due && now < prepared.deadline.due
                })
        }) {
            return Ok(None);
        }
        let mut bytes = [0; 16];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| io::Error::other("maintenance challenge unavailable"))?;
        let request = MaintenanceRequest {
            id: uuid::Builder::from_random_bytes(bytes).into_uuid(),
            execution,
            origin,
            sent: now,
        };
        self.write_maintenance(&Journal {
            request,
            prepared: None,
        })?;
        Ok(Some(request))
    }

    /// Persist the prospective deadline before returning acknowledgement
    /// evidence. Use the supervisor's clock and timing margins with the shared
    /// maintenance duration limit.
    pub fn prepare_maintenance(
        &mut self,
        offer: VerifiedMaintenanceOffer,
        origin: ClockOrigin,
        now: Instant,
        timing: Timing,
    ) -> Result<Option<PreparedMaintenance>, RecordError> {
        let Some((execution, ordinary)) = self.live_maintenance_execution(origin, now)? else {
            return Ok(None);
        };
        let Some(mut journal) = self.maintenance_journal()? else {
            return Ok(None);
        };
        if offer.request != journal.request
            || offer.request.execution != execution
            || offer.request.origin != origin
            || offer.request.sent > now
            || offer.position.index == 0
            || offer.position.term == 0
            || offer.position.leader.is_nil()
        {
            return Ok(None);
        }
        let Some(deadline) = timing
            .maintenance_deadline(offer.request.sent, offer.duration_ns)
            .filter(|deadline| deadline.due > ordinary.due)
        else {
            return Ok(None);
        };
        if let Some(prepared) = journal.prepared {
            if offer.position.index <= prepared.position.index {
                if prepared.position != offer.position || prepared.deadline != deadline {
                    return Ok(None);
                }
                // A failed previous write can leave a visible but unsynced name.
                File::open(self.directory()?)?.sync_all()?;
                return Ok(Some(prepared));
            }
            if offer.position.term < prepared.position.term {
                return Ok(None);
            }
        }
        let prepared = PreparedMaintenance {
            position: offer.position,
            request: offer.request,
            deadline,
        };
        journal.prepared = Some(prepared);
        self.write_maintenance(&journal)?;
        Ok(Some(prepared))
    }

    fn live_maintenance_execution(
        &self,
        origin: ClockOrigin,
        now: Instant,
    ) -> Result<Option<(Execution, Deadline)>, RecordError> {
        let record = self.load()?;
        let (Some(report), Some(request), Some(deadline)) =
            (record.last_report, record.request, record.deadline)
        else {
            return Ok(None);
        };
        if report.origin != origin
            || request.origin != origin
            || record.process_counter != origin.supervisor
            || !record.admitted
            || !record.caught_up
            || record.applied_revocation < record.required_revocation
            || report.placement != Some(record.placement)
            || report.authority != Some(deadline)
            || !matches!(report.inventory.state(), VmState::Running | VmState::Paused)
            || report.inventory.uncertain().is_some()
            || now < report.clock_floor
            || now >= deadline.due
        {
            return Ok(None);
        }
        let Some(arm) = report.inventory.armed() else {
            return Ok(None);
        };
        if arm.origin != Some(origin)
            || arm.epoch != record.placement.epoch
            || arm.deadline != deadline
        {
            return Ok(None);
        }
        Ok(report.inventory.generation().map(|generation| {
            (
                Execution {
                    target: record.target,
                    placement: record.placement,
                    generation,
                },
                deadline,
            )
        }))
    }

    fn maintenance_path(&self) -> PathBuf {
        let mut path = self.path.as_os_str().to_os_string();
        path.push(".maintenance");
        path.into()
    }

    fn write_maintenance(&self, journal: &Journal) -> Result<(), RecordError> {
        let bytes = serde_json::to_vec(journal).map_err(|_| RecordError::Malformed)?;
        self.write(&self.maintenance_path(), &bytes, true)
    }

    fn maintenance_journal(&self) -> Result<Option<Journal>, RecordError> {
        let file = match File::open(self.maintenance_path()) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes)?;
        if bytes.len() > 4096 {
            return Err(RecordError::Malformed);
        }
        let journal: Journal =
            serde_json::from_slice(&bytes).map_err(|_| RecordError::Malformed)?;
        if journal.prepared.is_some_and(|prepared| {
            prepared.request != journal.request
                || prepared.deadline.sent != journal.request.sent
                || !prepared.deadline.valid()
        }) {
            return Err(RecordError::Malformed);
        }
        Ok(Some(journal))
    }
}
