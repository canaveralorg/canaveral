//! Versioned VM session inventory on the installed supervisor socket.
use super::super::read_frame_detailed;
use super::{write_frame, FRAME_LIMIT};
use crate::{local_cli::Failure, private_file};
use canaveral_domain::{
    Fingerprint, LeaseAdmission, PermanentWork, ProtectedExecution, StopEvidence, VmSpec,
};
use canaveral_supervisor::{renewal::Heartbeat, Deadline, Instant, Request};

use canaverald::compute::spec::vm_launch_digest;
use canaverald::control_renewal::RosterHandoff;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    io::Read,
    path::{Path, PathBuf},
};
use tokio::net::UnixStream;
use uuid::Uuid;

#[cfg(any(target_os = "linux", test))]
mod client;
#[cfg(any(target_os = "linux", test))]
pub(in crate::node_enrolment) mod coordinator;
pub(in crate::node_enrolment) mod maintenance;
#[cfg(any(target_os = "linux", test))]
pub(in crate::node_enrolment) use client::Client;

const VERSION: u16 = 2;
const PAGE_SIZE: usize = 64;
pub(super) const EXCHANGE: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct Slot {
    installation: Uuid,
    epoch: u64,
    permit: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct Key {
    pub(in crate::node_enrolment) installation: Uuid,
    pub(in crate::node_enrolment) epoch: u64,
    pub(in crate::node_enrolment) work: PermanentWork,
}

impl Key {
    pub(in crate::node_enrolment) fn slot(self) -> Slot {
        Slot {
            installation: self.installation,
            epoch: self.epoch,
            permit: self.work.permit.id,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct Exact {
    pub(in crate::node_enrolment) key: Key,
    pub(in crate::node_enrolment) execution: ProtectedExecution,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::node_enrolment) enum State {
    Prepared,
    Uncertain,
    Running,
    NeverStarted,
    Stopped,
    Retired,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct Entry {
    pub(in crate::node_enrolment) exact: Exact,
    spec: VmSpec,
    launch: Fingerprint,
    pub(in crate::node_enrolment) heartbeat: Heartbeat,
    state: State,
}

impl Entry {
    fn valid(&self) -> bool {
        let Exact { key, execution } = self.exact;
        let run = self.heartbeat.execution;
        let origin = self.heartbeat.request.origin;
        use canaveral_domain::{
            permanent_assignment, Collection, PermanentKind, PermanentProtection,
        };
        matches!(
            key.work.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Vm,
                ..
            }
        ) && self.launch == vm_launch_digest(&self.spec)
            && key.work.replica == 0
            && key.work.permit.protection == PermanentProtection::FailoverProtected
            && key.work.permit.reservation_revision.is_some()
            && key.work.permit.id != 0
            && !key.installation.is_nil()
            && key.epoch != 0
            && !execution.execution_generation.is_nil()
            && !origin.boot.is_nil()
            && origin.supervisor != 0
            && self.heartbeat.request.challenge != 0
            && execution
                == (ProtectedExecution {
                    installation_id: key.installation,
                    workload_id: permanent_assignment(key.work.object, key.work.replica),
                    node: key.work.node(),
                    generation: key.work.generation(),
                    execution_generation: run.generation,
                    epoch: key.epoch,
                    boot_origin: origin.boot,
                    supervisor_origin: origin.supervisor,
                })
            && run.target.installation == execution.installation_id
            && run.target.host == execution.node.node_id
            && run.target.workload == execution.workload_id
            && run.placement.epoch == execution.epoch
            && run.placement.incarnation == execution.node.incarnation
            && run.placement.generation == execution.generation
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct SessionView {
    pub(in crate::node_enrolment) exact: Exact,
    pub(in crate::node_enrolment) state: State,
    pub(in crate::node_enrolment) stop_evidence: Option<StopEvidence>,
}

impl From<&Entry> for SessionView {
    fn from(entry: &Entry) -> Self {
        Self {
            exact: entry.exact,
            state: entry.state,
            stop_evidence: match entry.state {
                State::Stopped => Some(StopEvidence::ExitConfirmed),
                State::NeverStarted => Some(StopEvidence::AbsenceConfirmed),
                _ => None,
            },
        }
    }
}

/// The Linux root service accepts the worker only after proving its whole
/// execution slice empty and before allowing any new scope creation.
pub(super) struct FencedSlice(());

impl FencedSlice {
    // Only the installed root broker handshake may supply this proof.
    #[cfg(target_os = "linux")]
    pub(super) fn from_startup_broker(_: super::linux::StartupFence) -> Self {
        Self(())
    }

    #[cfg(test)]
    fn fixture() -> Self {
        Self(())
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct RetiredEntry {
    slot: Slot,
    exact_digest: Fingerprint,
}

impl RetiredEntry {
    fn new(exact: Exact) -> io::Result<Self> {
        let bytes = serde_json::to_vec(&exact).map_err(io::Error::other)?;
        Ok(Self {
            slot: exact.key.slot(),
            exact_digest: Fingerprint::of(&bytes),
        })
    }

    fn matches(self, exact: Exact) -> bool {
        Self::new(exact).is_ok_and(|candidate| candidate == self)
    }
}

pub(super) struct Journal {
    root: PathBuf,
    entries: BTreeMap<Slot, Entry>,
    pending: BTreeMap<Slot, Entry>,
    retired: BTreeMap<Slot, RetiredEntry>,
}

impl Journal {
    pub(super) fn recover(root: &Path, proof: FencedSlice) -> io::Result<Self> {
        Self::recover_with(root, proof, |path, entry| Self::save(path, entry, true))
    }

    fn recover_with(
        root: &Path,
        _proof: FencedSlice,
        mut persist: impl FnMut(&Path, &Entry) -> io::Result<()>,
    ) -> io::Result<Self> {
        private_file::private_state_dir(root)?;
        // Make the directory durable before any file in it is acknowledged.
        fs::File::open(root.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()?;
        let mut entries = BTreeMap::new();
        let mut retired = BTreeMap::new();
        for file in fs::read_dir(root)? {
            let file = file?;
            if file.path().extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let path = file.path();
            let bytes = Self::read(&path)?;
            if let Ok(entry) = serde_json::from_slice::<RetiredEntry>(&bytes) {
                if path != Self::path(root, entry.slot)
                    || entry.slot.installation.is_nil()
                    || entry.slot.epoch == 0
                    || entry.slot.permit == 0
                {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                retired.insert(entry.slot, entry);
                continue;
            }
            let mut entry: Entry = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
            let slot = entry.exact.key.slot();
            if path != Self::path(root, slot) || !entry.valid() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if entry.state == State::Retired {
                let receipt = RetiredEntry::new(entry.exact)?;
                Self::save(&path, &receipt, true)?;
                retired.insert(slot, receipt);
                continue;
            }
            let terminal = match entry.state {
                State::Prepared => State::NeverStarted,
                State::Running | State::Uncertain => State::Stopped,
                State::Stopped | State::NeverStarted | State::Retired => entry.state,
            };
            if terminal != entry.state {
                entry.state = terminal;
                persist(&path, &entry)?;
            }
            entries.insert(slot, entry);
        }
        Ok(Self {
            root: root.into(),
            entries,
            pending: BTreeMap::new(),
            retired,
        })
    }

    fn path(root: &Path, slot: Slot) -> PathBuf {
        root.join(format!(
            "{}-{}-{}.json",
            slot.installation, slot.epoch, slot.permit
        ))
    }

    fn read(path: &Path) -> io::Result<Vec<u8>> {
        let mut reader = private_file::open_owned_credential(path)?.take((FRAME_LIMIT + 1) as u64);
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        if bytes.len() > FRAME_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }

    fn generation_in_use(&self, generation: Uuid) -> bool {
        self.entries
            .values()
            .chain(self.pending.values())
            .any(|entry| entry.exact.execution.execution_generation == generation)
    }

    fn settle_prepare(&mut self, slot: Slot) -> io::Result<()> {
        let Some(entry) = self.pending.get(&slot) else {
            return Ok(());
        };
        let path = Self::path(&self.root, slot);
        match Self::read(&path) {
            Ok(bytes) if serde_json::from_slice::<Entry>(&bytes).as_ref().ok() == Some(entry) => {
                fs::File::open(&self.root)?.sync_all()?;
            }
            Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Self::save(&path, entry, false)?;
            }
            Err(error) => return Err(error),
        }
        let entry = self
            .pending
            .remove(&slot)
            .ok_or(io::ErrorKind::InvalidData)?;
        self.entries.insert(slot, entry);
        Ok(())
    }

    fn save(path: &Path, entry: &impl Serialize, replace: bool) -> io::Result<()> {
        let bytes = serde_json::to_vec(entry).map_err(io::Error::other)?;
        if bytes.len() > FRAME_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        private_file::write_durable(path, &bytes, replace)
    }

    fn list(&self, after: Option<Slot>) -> Reply {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut matching = self
            .entries
            .range((after.map_or(Unbounded, Excluded), Unbounded));
        let sessions: Vec<_> = matching
            .by_ref()
            .take(PAGE_SIZE)
            .map(|(_, entry)| SessionView::from(entry))
            .collect();
        let next = matching
            .next()
            .and_then(|_| sessions.last())
            .map(|view| view.exact.key.slot());
        Reply::Sessions { sessions, next }
    }

    fn observe(&self, exact: Exact) -> Reply {
        if self
            .retired
            .get(&exact.key.slot())
            .is_some_and(|receipt| receipt.matches(exact))
        {
            return Reply::Observation(SessionView {
                exact,
                state: State::Retired,
                stop_evidence: None,
            });
        }
        match self
            .entries
            .get(&exact.key.slot())
            .filter(|entry| entry.exact == exact)
        {
            Some(entry) => Reply::Observation(entry.into()),
            None => Reply::Refused(Refusal::InvalidRequest),
        }
    }

    fn prepare(
        &mut self,
        key: Key,
        spec: VmSpec,
        reserve: impl FnOnce() -> Option<(ProtectedExecution, Heartbeat)>,
    ) -> io::Result<Reply> {
        let slot = key.slot();
        self.settle_prepare(slot)?;
        if self.retired.contains_key(&slot) {
            return Ok(Reply::Refused(Refusal::Conflict));
        }
        let launch = vm_launch_digest(&spec);
        if let Some(entry) = self.entries.get(&slot) {
            return Ok(if entry.exact.key == key && entry.launch == launch {
                Reply::Prepared {
                    session: entry.into(),
                    launch,
                    heartbeat: (entry.state == State::Prepared).then(|| Box::new(entry.heartbeat)),
                }
            } else {
                Reply::Refused(Refusal::Conflict)
            });
        }
        let Some((execution, heartbeat)) = reserve() else {
            return Ok(Reply::Uncertain);
        };
        let entry = Entry {
            exact: Exact { key, execution },
            spec,
            launch,
            heartbeat,
            state: State::Prepared,
        };
        if !entry.valid() || self.generation_in_use(execution.execution_generation) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if let Err(error) = Self::save(&Self::path(&self.root, slot), &entry, false) {
            self.pending.insert(slot, entry);
            return Err(error);
        }
        let reply = Reply::Prepared {
            session: (&entry).into(),
            launch,
            heartbeat: Some(Box::new(heartbeat)),
        };
        self.entries.insert(slot, entry);
        Ok(reply)
    }
    fn present(&self, slot: Slot) -> Option<&Entry> {
        self.entries.get(&slot).or_else(|| self.pending.get(&slot))
    }

    fn find(&self, exact: Exact) -> Option<&Entry> {
        self.entries
            .get(&exact.key.slot())
            .filter(|entry| entry.exact == exact)
    }

    fn state(&mut self, exact: Exact, state: State) -> io::Result<SessionView> {
        let mut entry = self.find(exact).cloned().ok_or(io::ErrorKind::NotFound)?;
        entry.state = state;
        let slot = exact.key.slot();
        Self::save(&Self::path(&self.root, slot), &entry, true)?;
        let view = (&entry).into();
        self.entries.insert(slot, entry);
        Ok(view)
    }

    fn retire(&mut self, exact: Exact, evidence: &Retirement) -> io::Result<Reply> {
        let slot = exact.key.slot();
        if !evidence.matches(exact) {
            return Ok(Reply::Refused(Refusal::InvalidRequest));
        }
        if self
            .retired
            .get(&slot)
            .is_some_and(|receipt| receipt.matches(exact))
        {
            return Ok(Reply::Retired(exact));
        }
        let Some(entry) = self.find(exact) else {
            return Ok(Reply::Refused(Refusal::InvalidRequest));
        };
        if !matches!(entry.state, State::Stopped | State::NeverStarted) {
            return Ok(Reply::Uncertain);
        }
        let receipt = RetiredEntry::new(exact)?;
        Self::save(&Self::path(&self.root, slot), &receipt, true)?;
        self.entries.remove(&slot);
        self.retired.insert(slot, receipt);
        Ok(Reply::Retired(exact))
    }

    fn inventory(&mut self, operation: Operation) -> Result<Reply, Failure> {
        Ok(match operation {
            Operation::List { after } => self.list(after),
            Operation::Observe { exact } => self.observe(exact),
            Operation::Stop { exact } => match self.observe(exact) {
                Reply::Observation(view) if view.stop_evidence.is_none() => Reply::Uncertain,
                terminal => terminal,
            },
            Operation::Prepare { key, spec, .. } => self
                .prepare(key, spec, || None)
                .map_err(|_| Failure::Network)?,
            Operation::Start { .. } => Reply::Refused(Refusal::InvalidGrant),
            Operation::Retire { exact, evidence } => self
                .retire(exact, &evidence)
                .map_err(|_| Failure::Network)?,
            _ => Reply::Uncertain,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Frame {
    Hello(Hello),
    V2(Box<Versioned>),
    Legacy(super::Request),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    versions: Vec<u16>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Versioned {
    version: u16,
    request: Uuid,
    operation: Operation,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::node_enrolment) enum Operation {
    Prepare {
        key: Key,
        spec: VmSpec,
        #[serde(default)]
        replacement: Option<Uuid>,
    },
    List {
        after: Option<Slot>,
    },
    Observe {
        exact: Exact,
    },
    Start {
        exact: Exact,
        admission: Box<LeaseAdmission>,
        mesh: MeshReadBack,
        launch: Fingerprint,
        signed: super::SignedRenewal,
    },
    Stop {
        exact: Exact,
    },
    Record {
        exact: Exact,
        retry: Option<u64>,
    },
    Deliver {
        exact: Exact,
        signed: super::SignedRenewal,
    },
    Continue {
        exact: Exact,
        evidence: Box<ContinuationEvidence>,
    },
    Activate {
        exact: Option<Exact>,
        handoff: Box<RosterHandoff>,
    },
    Retire {
        exact: Exact,
        evidence: Box<Retirement>,
    },
    /// Collect the supervisor's maintenance request for the exact running
    /// execution. It carries no authority.
    MaintenanceRequest {
        exact: Exact,
    },
    /// Durably prepare a committed offer's deadline. The watchdog keeps the
    /// ordinary deadline.
    PrepareMaintenance {
        exact: Exact,
        offer: Box<maintenance::Offer>,
    },
    /// Install a committed activation as the reply to one controller
    /// solicitation and confirm it from the durable record and the armed
    /// watchdog, sampled after the call arrived.
    InstallMaintenance {
        exact: Exact,
        activation: Box<maintenance::Activation>,
        solicitation: maintenance::Solicitation,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct ContinuationEvidence {
    pub(in crate::node_enrolment) heartbeat: canaveral_supervisor::renewal::Heartbeat,
    pub(in crate::node_enrolment) attestations: Vec<canaveral_supervisor::promise::Signed>,
    pub(in crate::node_enrolment) replies: Vec<canaveral_supervisor::promise::Signed>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct MeshReadBack {
    pub(in crate::node_enrolment) installation: Uuid,
    pub(in crate::node_enrolment) epoch: u64,
    pub(in crate::node_enrolment) host: canaveral_domain::NodeActor,
    pub(in crate::node_enrolment) challenge: Request,
    pub(in crate::node_enrolment) boot: Uuid,
    pub(in crate::node_enrolment) sampled: Instant,
    pub(in crate::node_enrolment) open_until: Instant,
    pub(in crate::node_enrolment) gate_open: bool,
    pub(in crate::node_enrolment) replicated: bool,
    pub(in crate::node_enrolment) revision: u64,
}

#[cfg(any(target_os = "linux", test))]
impl MeshReadBack {
    fn current(self, execution: Exact, challenge: Request, now: Instant, required: u64) -> bool {
        self.installation == execution.key.installation
            && self.epoch == execution.key.epoch
            && self.host == execution.execution.node
            && self.challenge == challenge
            && self.boot == challenge.origin.boot
            && self.boot == execution.execution.boot_origin
            && self.sampled >= challenge.sent
            && self.sampled <= now
            && self.gate_open
            && self.replicated
            && now < self.open_until
            && required != 0
            && self.revision >= required
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::node_enrolment) enum Retirement {
    Terminal {
        execution: ProtectedExecution,
        permit: u64,
        position: canaveral_domain::LeasePosition,
    },
    Withdrawal {
        key: Key,
        position: canaveral_domain::LeasePosition,
    },
    Revocation {
        installation: Uuid,
        epoch: u64,
        host: canaveral_domain::NodeActor,
        position: canaveral_domain::LeasePosition,
    },
}

impl Retirement {
    fn matches(&self, exact: Exact) -> bool {
        match *self {
            Self::Terminal {
                execution,
                permit,
                position,
            } => {
                position.is_valid()
                    && execution == exact.execution
                    && permit == exact.key.work.permit.id
            }
            Self::Withdrawal { key, position } => position.is_valid() && key == exact.key,
            Self::Revocation {
                installation,
                epoch,
                host,
                position,
            } => {
                position.is_valid()
                    && installation == exact.key.installation
                    && epoch == exact.key.epoch
                    && host == exact.execution.node
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Response {
    version: u16,
    request: Option<Uuid>,
    reply: Reply,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
pub(in crate::node_enrolment) enum Reply {
    Hello,
    Refused(Refusal),
    Prepared {
        session: SessionView,
        launch: Fingerprint,
        heartbeat: Option<Box<Heartbeat>>,
    },
    Sessions {
        sessions: Vec<SessionView>,
        next: Option<Slot>,
    },
    Observation(SessionView),
    Live {
        session: SessionView,
        deadline: Option<Deadline>,
    },
    Heartbeat(Box<Heartbeat>),
    Delivered,
    Activated,
    Retired(Exact),
    MaintenanceRequested(canaveral_supervisor::MaintenanceRequest),
    MaintenancePrepared(Box<canaveral_supervisor::PreparedMaintenance>),
    /// The solicitation the call carried, unchanged, and the confirmation the
    /// supervisor read back, bound to its ID.
    MaintenanceConfirmed {
        solicitation: maintenance::Solicitation,
        confirmation: Box<canaveral_supervisor::MaintenanceConfirmation>,
    },
    /// Nothing was prepared or installed.
    MaintenanceDeclined(maintenance::Decline),
    // No terminal effect is known. The client must Observe or List.
    Uncertain,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::node_enrolment) enum Refusal {
    UnsupportedVersion,
    InvalidRequest,
    Conflict,
    InvalidGrant,
    ImageMissing,
    ImageMismatch,
}

#[cfg(test)]
async fn answer(
    connection: UnixStream,
    daemon_uid: u32,
    journal: &mut Journal,
) -> Result<(), Failure> {
    exchange_operation(connection, daemon_uid, async |operation| {
        journal.inventory(operation)
    })
    .await
}

async fn exchange_operation(
    mut connection: UnixStream,
    daemon_uid: u32,
    handle: impl AsyncFnOnce(Operation) -> Result<Reply, Failure>,
) -> Result<(), Failure> {
    tokio::time::timeout(EXCHANGE, async {
        if connection.peer_cred().map_err(|_| Failure::Network)?.uid() != daemon_uid {
            return Err(Failure::Network);
        }
        let frame: Frame = read_frame_detailed(&mut connection, FRAME_LIMIT)
            .await
            .map_err(|_| Failure::Network)?;
        let (request, reply) = match frame {
            Frame::Legacy(request) => {
                return super::legacy_without_session(&mut connection, request).await;
            }
            Frame::Hello(Hello { versions }) if versions.contains(&VERSION) => (None, Reply::Hello),
            Frame::Hello(_) => (None, Reply::Refused(Refusal::UnsupportedVersion)),
            Frame::V2(call) if call.version != VERSION => (
                Some(call.request),
                Reply::Refused(Refusal::UnsupportedVersion),
            ),
            Frame::V2(call) if call.request.is_nil() => {
                (Some(call.request), Reply::Refused(Refusal::InvalidRequest))
            }
            Frame::V2(call) => {
                let Versioned {
                    request, operation, ..
                } = *call;
                let reply = handle(operation).await?;
                (Some(request), reply)
            }
        };
        write_frame(
            &mut connection,
            &Response {
                version: VERSION,
                request,
                reply,
            },
            FRAME_LIMIT,
        )
        .await
    })
    .await
    .map_err(|_| Failure::Network)?
}

#[cfg(any(target_os = "linux", test))]
pub(in crate::node_enrolment) mod live;

#[cfg(test)]
pub(in crate::node_enrolment) mod tests;
