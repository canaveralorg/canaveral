use super::{FileStore, RecordError, Store};
use crate::{
    renewal::{Execution, LogId},
    ClockOrigin, Deadline, Instant, MaintenanceClockBound, Outcome, Timing,
};
use canaveral_vm::VmState;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, io, io::Read, path::PathBuf};
use uuid::Uuid;

const CHALLENGES_CONTEXT: &[u8] = b"canaveral/maintenance-challenges/v1\0";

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
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedMaintenanceOffer {
    position: LogId,
    host: Uuid,
    incarnation: u64,
    challenges: [u8; 32],
    request: MaintenanceRequest,
    duration_ns: u64,
}

impl VerifiedMaintenanceOffer {
    /// The caller must authenticate the committed offer at this position and
    /// pass the host entry that names this host: its node ID, incarnation and
    /// the exact challenge list. The list must be the offer's own, sorted,
    /// without nil or repeated IDs, and must name this request. Preparation
    /// and installation bind its digest, so an activation must name the same
    /// list. The caller separately checks that the list names exactly the
    /// requests of the host's protected executions.
    pub fn from_verified(
        position: LogId,
        host: Uuid,
        incarnation: u64,
        challenges: &[Uuid],
        request: MaintenanceRequest,
        duration_ns: u64,
    ) -> Option<Self> {
        (!challenges.is_empty()
            && challenges.iter().all(|id| !id.is_nil())
            && challenges.windows(2).all(|pair| pair[0] < pair[1])
            && challenges.binary_search(&request.id).is_ok())
        .then(|| Self {
            position,
            host,
            incarnation,
            challenges: challenge_digest(challenges),
            request,
            duration_ns,
        })
    }

    /// The supervisor request this offer answers.
    pub fn request(self) -> MaintenanceRequest {
        self.request
    }

    fn names(self, execution: Execution) -> bool {
        self.request.execution == execution
            && self.host == execution.target.host
            && self.incarnation == execution.placement.incarnation
            && self.position.index != 0
            && self.position.term != 0
            && !self.position.leader.is_nil()
    }
}

fn challenge_digest(challenges: &[Uuid]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(CHALLENGES_CONTEXT);
    for id in challenges {
        digest.update(id.as_bytes());
    }
    digest.finalize().into()
}

/// Evidence that the prospective deadline was durably prepared. The
/// supervisor's ordinary authority and watchdog continue on their own timer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedMaintenance {
    pub position: LogId,
    pub request: MaintenanceRequest,
    /// Digest of the offer's challenge list for this host.
    pub challenges: [u8; 32],
    pub deadline: Deadline,
}

/// A committed activation for one prepared offer. The caller must
/// authenticate the committed activation entry at `position`, check that it
/// names the offer at the offer's own position, and that it carries every
/// named host's preparation acknowledgement for that offer (D118).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedMaintenanceActivation {
    position: LogId,
    offer: VerifiedMaintenanceOffer,
}

impl VerifiedMaintenanceActivation {
    pub fn from_verified(position: LogId, offer: VerifiedMaintenanceOffer) -> Self {
        Self { position, offer }
    }

    /// The offer this activation names.
    pub fn offer(self) -> VerifiedMaintenanceOffer {
        self.offer
    }

    fn follows_offer(self) -> bool {
        let offer = self.offer.position;
        self.position.term >= offer.term
            && self.position.index > offer.index
            && !self.position.leader.is_nil()
    }
}

/// The maintenance deadline an activation installed, stored with the
/// authority record so that the deadline and its source change together.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledMaintenance {
    pub offer: LogId,
    pub activation: LogId,
    pub request: Uuid,
    pub challenges: [u8; 32],
    pub deadline: Deadline,
}

/// Store-checked authority to install one prepared maintenance deadline on
/// one live execution. Only the supervisor creates it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MaintenanceInstallation {
    pub(crate) execution: Execution,
    pub(crate) origin: ClockOrigin,
    pub(crate) installed: InstalledMaintenance,
}

/// The controller's ID for one solicitation of a fresh confirmation. It is
/// random, never nil, and the controller counts one reply for it. The
/// supervisor binds it into the confirmation it samples after receiving it,
/// so a confirmation sampled for an earlier solicitation cannot answer a
/// later one.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct SolicitationId(Uuid);

impl SolicitationId {
    /// `None` for the nil ID.
    pub const fn new(id: Uuid) -> Option<Self> {
        if id.is_nil() {
            None
        } else {
            Some(Self(id))
        }
    }

    pub const fn get(self) -> Uuid {
        self.0
    }
}

impl<'de> Deserialize<'de> for SolicitationId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(Uuid::deserialize(deserializer)?)
            .ok_or_else(|| D::Error::custom("nil solicitation ID"))
    }
}

/// The second confirmation: the durable record and the confirmed driver
/// arm both carry the installed deadline at the local sample `sampled`,
/// taken after the install call that carried `solicitation` arrived. The
/// controller counts it only as the reply to that solicitation and charges
/// the age from its own sample taken before issuing it, together with clock
/// uncertainty, before it relies on the deadline for a planned outage.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceConfirmation {
    pub execution: Execution,
    pub origin: ClockOrigin,
    pub installed: InstalledMaintenance,
    pub solicitation: SolicitationId,
    pub sampled: Instant,
}

/// Why the supervisor installed nothing. None of these changes authority,
/// the record or the driver arm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaintenanceRefusal {
    /// No maintenance clock-loss bound has been qualified for this host.
    NoQualifiedBound,
    /// The bound covers a shorter interval than the offer, or is below the
    /// ordinary bound, or leaves no usable deadline.
    BoundDoesNotCover,
    /// The activation does not follow its offer in the log.
    InvalidActivation,
    /// The offer names another host, incarnation or execution.
    WrongExecution,
    /// This execution has no durable preparation.
    NotPrepared,
    /// The durable preparation is for another offer, request, challenge list
    /// or deadline.
    WrongOffer,
    /// The execution is no longer live on this supervisor origin with its
    /// ordinary authority and armed watchdog intact.
    ExecutionNotLive,
    /// The supervisor state machine refused the installation.
    Supervisor(Outcome),
    /// The durable record does not show the installation and its confirmed
    /// arm.
    NotConfirmed,
    /// Durable state could not be read.
    Storage,
}

impl From<RecordError> for MaintenanceRefusal {
    fn from(_: RecordError) -> Self {
        Self::Storage
    }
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
    /// maintenance duration limit. Without a qualified maintenance clock
    /// bound that covers the offer, nothing is prepared.
    pub fn prepare_maintenance(
        &mut self,
        offer: VerifiedMaintenanceOffer,
        origin: ClockOrigin,
        now: Instant,
        timing: Timing,
        bound: Option<MaintenanceClockBound>,
    ) -> Result<Option<PreparedMaintenance>, RecordError> {
        let Some(bound) = bound else {
            return Ok(None);
        };
        let Some((execution, ordinary)) = self.live_maintenance_execution(origin, now)? else {
            return Ok(None);
        };
        let Some(mut journal) = self.maintenance_journal()? else {
            return Ok(None);
        };
        if offer.request != journal.request
            || !offer.names(execution)
            || offer.request.origin != origin
            || offer.request.sent > now
        {
            return Ok(None);
        }
        let Some(deadline) = timing
            .maintenance_deadline(offer.request.sent, offer.duration_ns, bound)
            .filter(|deadline| deadline.due > ordinary.due)
        else {
            return Ok(None);
        };
        if let Some(prepared) = journal.prepared {
            if offer.position.index <= prepared.position.index {
                if prepared.position != offer.position
                    || prepared.challenges != offer.challenges
                    || prepared.deadline != deadline
                {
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
            challenges: offer.challenges,
            deadline,
        };
        journal.prepared = Some(prepared);
        self.write_maintenance(&journal)?;
        Ok(Some(prepared))
    }

    /// Check an activation against the exact durable preparation and the
    /// live execution. A retry for the activation already installed returns
    /// the same installation, even after a later request replaced the
    /// preparation journal.
    pub(crate) fn maintenance_installation(
        &self,
        activation: VerifiedMaintenanceActivation,
        origin: ClockOrigin,
        now: Instant,
        timing: Timing,
        bound: Option<MaintenanceClockBound>,
    ) -> Result<MaintenanceInstallation, MaintenanceRefusal> {
        let bound = bound.ok_or(MaintenanceRefusal::NoQualifiedBound)?;
        let offer = activation.offer;
        if !activation.follows_offer() {
            return Err(MaintenanceRefusal::InvalidActivation);
        }
        let deadline = timing
            .maintenance_deadline(offer.request.sent, offer.duration_ns, bound)
            .ok_or(MaintenanceRefusal::BoundDoesNotCover)?;
        let (execution, _) = self
            .live_maintenance_execution(origin, now)?
            .ok_or(MaintenanceRefusal::ExecutionNotLive)?;
        if !offer.names(execution) || offer.request.origin != origin {
            return Err(MaintenanceRefusal::WrongExecution);
        }
        let installed = InstalledMaintenance {
            offer: offer.position,
            activation: activation.position,
            request: offer.request.id,
            challenges: offer.challenges,
            deadline,
        };
        let installation = MaintenanceInstallation {
            execution,
            origin,
            installed,
        };
        if self.load()?.maintenance == Some(installed) {
            return Ok(installation);
        }
        let prepared = self
            .maintenance_journal()?
            .and_then(|journal| journal.prepared)
            .ok_or(MaintenanceRefusal::NotPrepared)?;
        if prepared
            != (PreparedMaintenance {
                position: offer.position,
                request: offer.request,
                challenges: offer.challenges,
                deadline,
            })
        {
            return Err(MaintenanceRefusal::WrongOffer);
        }
        Ok(installation)
    }

    /// Read back the installation from the durable record, including the
    /// confirmed arm in its saved report, as the reply to `solicitation` at
    /// the sample `now` taken after it arrived.
    pub(crate) fn maintenance_confirmation(
        &self,
        installation: MaintenanceInstallation,
        solicitation: SolicitationId,
        now: Instant,
    ) -> Result<MaintenanceConfirmation, MaintenanceRefusal> {
        let MaintenanceInstallation {
            execution,
            origin,
            installed,
        } = installation;
        let record = self.load()?;
        if record.maintenance != Some(installed)
            || self.live_maintenance_execution(origin, now)?
                != Some((execution, installed.deadline))
        {
            return Err(MaintenanceRefusal::NotConfirmed);
        }
        Ok(MaintenanceConfirmation {
            execution,
            origin,
            installed,
            solicitation,
            sampled: now,
        })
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
