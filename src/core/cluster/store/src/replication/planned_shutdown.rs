//! The controller-side planned shutdown gate of D118 and phase 1 item 10.
//!
//! A planned shutdown of a control node may proceed only while the latest
//! applied activation names every active protected execution in the applied
//! lease inventory, each of those executions has confirmed its installed
//! maintenance deadline in reply to a solicitation from this controller, with
//! the solicitation's ID bound into the confirmation by the supervisor, and
//! each confirmation still leaves a conservative usable interval that covers
//! the stop tail and the whole planned outage. Nothing here persists, signs
//! or sends anything. A clearance is evidence for one decision at one
//! controller sample, not authority.
use super::{
    maintenance, CommittedMaintenanceActivation, CommittedMaintenanceOffer, LeaderCommandAuthority,
    LogPosition, RenewalInstant, Revision,
};
use crate::{
    database::{decode, raft_state, sql_error},
    raft::{self, Membership, MEMBERSHIP},
    records::Rows,
    SqliteStore, StoreMarker,
};
use canaveral_domain::{
    persistence::{installation_epoch, Record, RecordKey},
    LeaseBinding, NodeActor, ProtectedExecution, StorageResult, StoreError, Version,
};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The supervisor binds this context into the digest of an offer's challenge
/// list for one host. The two must stay identical.
const CHALLENGES_CONTEXT: &[u8] = b"canaveral/maintenance-challenges/v1\0";
const NOMINAL: u128 = 1_000_000;
/// Outstanding solicitations kept for one request. Issuing another drops the
/// oldest, whose late reply is then unsolicited.
const OUTSTANDING_PER_REQUEST: usize = 4;

/// The digest a supervisor binds for a host's sorted challenge list.
pub(crate) fn challenge_digest(challenges: &[Uuid]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(CHALLENGES_CONTEXT);
    for id in challenges {
        digest.update(id.as_bytes());
    }
    digest.finalize().into()
}

/// The applied maintenance state of this replica, read in one writer
/// transaction. Only the store creates it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppliedMaintenance {
    marker: StoreMarker,
    applied: Option<LogPosition>,
    membership: Option<Revision>,
    offer: Option<CommittedMaintenanceOffer>,
    activation: Option<CommittedMaintenanceActivation>,
    hosts_live: bool,
    /// Every live protected execution of the installation's epoch in the
    /// applied lease inventory, keyed by execution generation.
    /// Keep the admitted permit and binding with the execution so a
    /// supervisor listing cannot substitute a different slot.
    protected: BTreeMap<Uuid, (ProtectedExecution, Version, LeaseBinding)>,
    /// Hosts of permits that an admission could still bind: a reservation
    /// revision and no lease ledger. Sorted, with repeats removed.
    in_flight: Vec<NodeActor>,
}

impl AppliedMaintenance {
    /// The latest applied activation, which the gate requires.
    pub fn activation(&self) -> Option<&CommittedMaintenanceActivation> {
        self.activation.as_ref()
    }

    pub fn offer(&self) -> Option<&CommittedMaintenanceOffer> {
        self.offer.as_ref()
    }

    /// The live protected executions the offer must cover, by generation.
    pub fn protected_executions(&self) -> impl Iterator<Item = &ProtectedExecution> {
        self.protected.values().map(|(execution, ..)| execution)
    }

    /// The same current-epoch inventory, with each execution's committed
    /// permit ID and workload binding from the same ledger read. Includes
    /// non-VM bindings so callers can reject unsupported placements.
    pub fn protected_placements(
        &self,
    ) -> impl Iterator<Item = (ProtectedExecution, Version, LeaseBinding)> + '_ {
        self.protected.values().copied()
    }

    /// Hosts with a placement that may still be admitted as protected.
    pub fn in_flight_placements(&self) -> &[NodeActor] {
        &self.in_flight
    }
}

/// The supervisor's clock origin, mirrored from its `ClockOrigin`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SupervisorOrigin {
    pub boot: Uuid,
    pub supervisor: u64,
}

/// The supervisor's execution, mirrored from its `Execution`: target
/// installation, host and workload, placement epoch, incarnation and
/// generation, and the driver generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConfirmedExecution {
    pub installation: Uuid,
    pub host: Uuid,
    pub workload: Uuid,
    pub epoch: u64,
    pub incarnation: u64,
    pub placement_generation: u64,
    pub generation: Uuid,
}

/// The installed deadline on the host's clock, mirrored from the
/// supervisor's `Deadline`. `sent` is the original request sample.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostDeadline {
    pub sent: u64,
    pub duration_ns: u64,
    pub due: u64,
    pub initiate_by: u64,
    pub complete_by: u64,
}

impl HostDeadline {
    fn valid(self) -> bool {
        self.sent < self.due
            && self.due <= self.initiate_by
            && self.initiate_by < self.complete_by
            && self.due - self.sent <= self.duration_ns
    }
}

/// The ID of one `ConfirmationSolicitation`, mirrored from the supervisor's
/// `SolicitationId`. It is never nil. The controller draws it at random after
/// taking the solicitation's `issued` sample and counts one reply for it.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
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

    fn random() -> Self {
        // A version 4 UUID is never nil.
        Self(Uuid::new_v4())
    }
}

/// A supervisor's `MaintenanceConfirmation`, field for field: the
/// execution, its clock origin, the `InstalledMaintenance` (offer and
/// activation positions, request ID, challenge digest and deadline), the
/// solicitation the supervisor's install call carried and the host sample,
/// taken after that call arrived, at which the durable record and confirmed
/// arm both carried the deadline. The host daemon converts it unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstalledMaintenanceConfirmation {
    pub execution: ConfirmedExecution,
    pub origin: SupervisorOrigin,
    pub offer: LogPosition,
    pub activation: LogPosition,
    pub request: Uuid,
    pub challenges: [u8; 32],
    pub deadline: HostDeadline,
    pub solicitation: SolicitationId,
    pub sampled: u64,
}

impl InstalledMaintenanceConfirmation {
    /// Everything except the solicitation and the freshness sample. A
    /// supervisor that confirms the same installation again keeps all of it.
    fn same_installation(&self, other: &Self) -> bool {
        Self {
            solicitation: self.solicitation,
            sampled: 0,
            ..*self
        } == Self {
            solicitation: self.solicitation,
            sampled: 0,
            ..*other
        }
    }

    /// The confirmed execution is exactly this applied protected execution:
    /// installation, epoch, host incarnation, workload, placement and
    /// execution generations and supervisor clock origin.
    fn covers(&self, applied: &ProtectedExecution) -> bool {
        let execution = self.execution;
        execution.installation == applied.installation_id
            && execution.epoch == applied.epoch
            && execution.host == applied.node.node_id
            && execution.incarnation == applied.node.incarnation
            && execution.workload == applied.workload_id
            && execution.placement_generation == applied.generation
            && execution.generation == applied.execution_generation
            && self.origin.boot == applied.boot_origin
            && self.origin.supervisor == applied.supervisor_origin
    }
}

/// The controller's request for a fresh installation confirmation of one
/// named request. The host daemon passes `id` to the supervisor's install
/// call, which binds it into a confirmation sampled after the call arrived,
/// and returns the solicitation unchanged with that confirmation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConfirmationSolicitation {
    /// Random and used once.
    pub id: SolicitationId,
    pub authority: LeaderCommandAuthority,
    pub host: NodeActor,
    pub request: Uuid,
    pub offer: LogPosition,
    pub activation: LogPosition,
}

/// A solicited confirmation together with the host incarnation that sent it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AuthenticatedMaintenanceConfirmation {
    sender: NodeActor,
    solicitation: ConfirmationSolicitation,
    confirmation: InstalledMaintenanceConfirmation,
}

impl AuthenticatedMaintenanceConfirmation {
    /// The caller must have authenticated `sender` as this exact host
    /// incarnation of the local installation and epoch, from the channel the
    /// reply arrived on, and must pass the solicitation the reply echoed and
    /// the confirmation unchanged. The gate refuses a confirmation whose
    /// execution names another host or incarnation, and a solicitation it
    /// did not issue to that host.
    pub fn from_authenticated(
        sender: NodeActor,
        solicitation: ConfirmationSolicitation,
        confirmation: InstalledMaintenanceConfirmation,
    ) -> Self {
        Self {
            sender,
            solicitation,
            confirmation,
        }
    }
}

/// Why a solicitation or confirmation cannot count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaintenanceConfirmationError {
    /// The authenticated sender is not the host incarnation it names.
    OtherSender,
    /// The activation names no host with this node ID and incarnation.
    NotNamed,
    /// It confirms another offer or activation position.
    OtherActivation,
    /// Its request is not one of the host's challenges, or its digest is not
    /// that of the host's exact challenge list.
    Challenge,
    /// Its execution belongs to another installation or epoch.
    OtherInstallation,
    /// Its execution, with its placement and driver generations and clock
    /// origin, is not a live protected execution in the applied inventory
    /// the collection began with.
    NotProtected,
    /// The deadline is malformed or not for the offered duration.
    Deadline,
    /// It was sampled before its request or at or after its due time.
    NotLive,
    /// This collection has no outstanding solicitation with that ID for the
    /// sender: never issued, already answered, dropped or from another
    /// collection or leadership.
    Unsolicited,
    /// The echoed solicitation differs from the one issued, for example in
    /// its term, or names another request.
    SolicitationMismatch,
    /// The supervisor bound the confirmation to another solicitation than
    /// the one echoed: it answers an earlier one, as a cached or delayed
    /// reply would, or a later one. It is not a reply to this solicitation,
    /// which is used up.
    OtherSolicitation,
    /// The controller clock origin changed or went back between issuing the
    /// solicitation and the receipt.
    ClockBreak,
    /// A solicitation issued after an earlier reply from the host's boot was
    /// received returned a sample no later than that reply's. The host did
    /// not sample after the solicitation, so its requests stay blocked in
    /// this collection.
    Stale,
    /// A different installation, execution or host boot already confirmed
    /// for this host. Its requests stay blocked in this collection.
    Ambiguous,
}

/// Qualified bounds for the shutdown decision. Rates are parts per million
/// of real time. Canaveral ships no qualified value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlannedShutdownTiming {
    /// The host clock advances at most this fast, so it reaches its due time
    /// no earlier than its remaining host time divided by this rate.
    pub fast_host_ppm: u32,
    /// The controller clock advances at least this fast, so the real time
    /// since a solicitation was issued is at most its controller age divided
    /// by this rate.
    pub slow_controller_ppm: u32,
    /// Real time from a clearance until the control node has stopped. The
    /// outage is counted only after it. It must be positive.
    pub stop_tail_real_ns: u64,
}

impl PlannedShutdownTiming {
    fn valid(self) -> bool {
        u128::from(self.fast_host_ppm) >= NOMINAL
            && (1..=NOMINAL).contains(&u128::from(self.slow_controller_ppm))
            && self.stop_tail_real_ns > 0
    }
}

/// Why a planned shutdown cannot proceed now. Each blocks until the cause is
/// removed or a new collection re-establishes every confirmation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlannedShutdownBlock {
    /// No applied activation, or its offer is no longer the applied offer.
    NoActivation,
    /// The leadership differs from the one the collection began under, or
    /// from the store's identity.
    Leadership,
    /// The leader has not yet applied an entry of its own term.
    Barrier,
    /// The applied roster or the activation's roster differs from the
    /// leadership's.
    Roster,
    /// A later offer or activation replaced the collection's.
    Overwritten,
    /// A named host is no longer the active host incarnation, or a committed
    /// loss closed its authority.
    HostNotActive,
    /// A permit on this host may still be admitted as a protected execution
    /// that the offer does not name.
    InFlightPlacement(NodeActor),
    /// The offer does not name this host incarnation with one request for
    /// each of its live protected executions, names it without any, or a
    /// confirmation does not match one of them.
    Uncovered(NodeActor),
    /// The applied protected executions differ from those the collection
    /// began with.
    CoverageChanged,
    /// No qualified timing was supplied.
    NoQualifiedTiming,
    /// The timing bounds are outside their ranges, or the stop tail is zero.
    InvalidTiming,
    /// The planned outage is empty.
    InvalidOutage,
    /// A named request of this host has no confirmation.
    Missing(NodeActor),
    /// A named request of this host has conflicting or stale confirmations.
    Ambiguous(NodeActor),
    /// The controller clock origin changed or went back since the
    /// solicitation or receipt.
    ClockBreak(NodeActor),
    /// The usable interval no longer covers the stop tail and outage.
    Expired(NodeActor),
}

/// Every named confirmation covered the planned outage at one sample.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlannedShutdownClearance {
    pub activation: LogPosition,
    pub outage_real_ns: u64,
    /// The least usable real time left beyond the stop tail and outage.
    pub margin_real_ns: u64,
}

#[derive(Clone, Debug)]
enum Slot {
    Confirmed {
        confirmation: Box<InstalledMaintenanceConfirmation>,
        /// The controller sample taken before its solicitation was sent.
        issued: RenewalInstant,
        received: RenewalInstant,
    },
    Ambiguous,
}

#[derive(Clone, Copy, Debug)]
struct Outstanding {
    solicitation: ConfirmationSolicitation,
    issued: RenewalInstant,
    sequence: u64,
}

/// Installation confirmations collected in memory for the latest applied
/// activation under one leadership. Nothing is persisted: a new leader, a
/// restart or a new controller clock origin collects again.
#[derive(Clone, Debug)]
pub struct PlannedShutdownConfirmations {
    authority: LeaderCommandAuthority,
    applied: AppliedMaintenance,
    offer: CommittedMaintenanceOffer,
    activation: CommittedMaintenanceActivation,
    digests: BTreeMap<Uuid, [u8; 32]>,
    /// Keyed by host node ID and request ID.
    slots: BTreeMap<(Uuid, Uuid), Slot>,
    solicitations: BTreeMap<SolicitationId, Outstanding>,
    issued: u64,
}

/// The applied activation the leadership may rely on.
fn evidence(
    authority: LeaderCommandAuthority,
    applied: &AppliedMaintenance,
) -> Result<(&CommittedMaintenanceOffer, &CommittedMaintenanceActivation), PlannedShutdownBlock> {
    let leader = authority.leader;
    if !leader.valid()
        || leader.installation_id != applied.marker.installation_id
        || leader.epoch != applied.marker.epoch
        || leader.node_id != applied.marker.node_id
    {
        return Err(PlannedShutdownBlock::Leadership);
    }
    // An entry of the leader's own term applied locally commits and applies
    // every earlier entry, including an inherited activation.
    if !applied
        .applied
        .is_some_and(|at| at.term == authority.term && at.leader == leader.node_id)
    {
        return Err(PlannedShutdownBlock::Barrier);
    }
    if applied.membership != Some(authority.membership) {
        return Err(PlannedShutdownBlock::Roster);
    }
    let (Some(offer), Some(activation)) = (&applied.offer, &applied.activation) else {
        return Err(PlannedShutdownBlock::NoActivation);
    };
    if activation.offer != offer.position {
        return Err(PlannedShutdownBlock::NoActivation);
    }
    if activation.authority.membership != authority.membership
        || offer.authority.membership != authority.membership
    {
        return Err(PlannedShutdownBlock::Roster);
    }
    Ok((offer, activation))
}

/// The offer names exactly the hosts with live protected executions, each at
/// the executions' incarnation and with one request per execution, and no
/// placement can still add an execution it does not name.
fn coverage(
    applied: &AppliedMaintenance,
    offer: &CommittedMaintenanceOffer,
) -> Result<(), PlannedShutdownBlock> {
    use PlannedShutdownBlock as Block;
    if let Some(host) = applied.in_flight.first() {
        return Err(Block::InFlightPlacement(*host));
    }
    let mut hosts: BTreeMap<Uuid, (NodeActor, usize)> = BTreeMap::new();
    for execution in applied.protected_executions() {
        let (actor, count) = hosts
            .entry(execution.node.node_id)
            .or_insert((execution.node, 0));
        if *actor != execution.node {
            return Err(Block::Uncovered(execution.node));
        }
        *count += 1;
    }
    for requests in &offer.proposal.hosts {
        match hosts.remove(&requests.host.node_id) {
            Some((actor, count))
                if actor == requests.host && count == requests.challenges.len() => {}
            _ => return Err(Block::Uncovered(requests.host)),
        }
    }
    match hosts.into_values().next() {
        Some((actor, _)) => Err(Block::Uncovered(actor)),
        None => Ok(()),
    }
}

/// `later` is on the same controller clock origin as `earlier` and not
/// before it.
fn continuous(earlier: RenewalInstant, later: RenewalInstant) -> bool {
    later.origin == earlier.origin && later.elapsed_nanos >= earlier.elapsed_nanos
}

impl PlannedShutdownConfirmations {
    /// Begin a collection for the latest applied activation, under the
    /// leadership sampled with `leader_command_authority`. It refuses unless
    /// the activation's offer covers every live protected execution and no
    /// placement is still in flight.
    pub fn new(
        authority: LeaderCommandAuthority,
        applied: &AppliedMaintenance,
    ) -> Result<Self, PlannedShutdownBlock> {
        let (offer, activation) = evidence(authority, applied)?;
        coverage(applied, offer)?;
        Ok(Self {
            authority,
            applied: applied.clone(),
            digests: offer
                .proposal
                .hosts
                .iter()
                .map(|requests| {
                    (
                        requests.host.node_id,
                        challenge_digest(&requests.challenges),
                    )
                })
                .collect(),
            offer: offer.clone(),
            activation: activation.clone(),
            slots: BTreeMap::new(),
            solicitations: BTreeMap::new(),
            issued: 0,
        })
    }

    pub fn activation(&self) -> &CommittedMaintenanceActivation {
        &self.activation
    }

    /// Issue a solicitation for a fresh confirmation of `request` on `host`.
    /// Take `issued` from the controller clock before sending it: the age of
    /// every confirmation that answers it is charged from that sample. Only
    /// the latest few solicitations per request stay outstanding.
    pub fn solicit(
        &mut self,
        host: NodeActor,
        request: Uuid,
        issued: RenewalInstant,
    ) -> Result<ConfirmationSolicitation, MaintenanceConfirmationError> {
        use MaintenanceConfirmationError as Error;
        let requests = self
            .offer
            .proposal
            .hosts
            .iter()
            .find(|requests| requests.host == host)
            .ok_or(Error::NotNamed)?;
        if requests.challenges.binary_search(&request).is_err() {
            return Err(Error::Challenge);
        }
        let solicitation = ConfirmationSolicitation {
            id: SolicitationId::random(),
            authority: self.authority,
            host,
            request,
            offer: self.offer.position,
            activation: self.activation.position,
        };
        let same = |outstanding: &Outstanding| {
            outstanding.solicitation.host == host && outstanding.solicitation.request == request
        };
        while self.solicitations.values().filter(|o| same(o)).count() >= OUTSTANDING_PER_REQUEST {
            let oldest = self
                .solicitations
                .iter()
                .filter(|(_, outstanding)| same(outstanding))
                .min_by_key(|(_, outstanding)| outstanding.sequence)
                .map(|(id, _)| *id);
            if let Some(id) = oldest {
                self.solicitations.remove(&id);
            }
        }
        self.issued += 1;
        self.solicitations.insert(
            solicitation.id,
            Outstanding {
                solicitation,
                issued,
                sequence: self.issued,
            },
        );
        Ok(solicitation)
    }

    /// Count one solicited confirmation, received at the controller sample
    /// `received` taken when it arrived. `Ok(false)` reports a confirmation
    /// that adds nothing to the one already counted for its request.
    pub fn record(
        &mut self,
        confirmation: AuthenticatedMaintenanceConfirmation,
        received: RenewalInstant,
    ) -> Result<bool, MaintenanceConfirmationError> {
        use MaintenanceConfirmationError as Error;
        let AuthenticatedMaintenanceConfirmation {
            sender,
            solicitation: echoed,
            confirmation,
        } = confirmation;
        let execution = confirmation.execution;
        if sender.node_id != execution.host || sender.incarnation != execution.incarnation {
            return Err(Error::OtherSender);
        }
        let Some(requests) = self
            .offer
            .proposal
            .hosts
            .iter()
            .find(|requests| requests.host == sender)
        else {
            return Err(Error::NotNamed);
        };
        if confirmation.offer != self.offer.position
            || confirmation.activation != self.activation.position
        {
            return Err(Error::OtherActivation);
        }
        if requests
            .challenges
            .binary_search(&confirmation.request)
            .is_err()
            || self.digests.get(&sender.node_id) != Some(&confirmation.challenges)
        {
            return Err(Error::Challenge);
        }
        if execution.installation != self.applied.marker.installation_id
            || execution.epoch != self.applied.marker.epoch
        {
            return Err(Error::OtherInstallation);
        }
        if !self
            .applied
            .protected
            .get(&execution.generation)
            .is_some_and(|(applied, ..)| confirmation.covers(applied))
        {
            return Err(Error::NotProtected);
        }
        let deadline = confirmation.deadline;
        if !deadline.valid() || deadline.duration_ns != self.offer.proposal.duration_ns {
            return Err(Error::Deadline);
        }
        if confirmation.sampled < deadline.sent || confirmation.sampled >= deadline.due {
            return Err(Error::NotLive);
        }
        // Each solicitation is answered once, by the host it was issued to,
        // with a confirmation the supervisor sampled for it. Its ID did not
        // exist before `issued`, so that sample follows `issued`.
        let issued = match self.solicitations.get(&echoed.id) {
            Some(outstanding) if outstanding.solicitation.host == sender => {
                let outstanding = *outstanding;
                self.solicitations.remove(&echoed.id);
                if echoed != outstanding.solicitation || echoed.request != confirmation.request {
                    return Err(Error::SolicitationMismatch);
                }
                if confirmation.solicitation != echoed.id {
                    return Err(Error::OtherSolicitation);
                }
                outstanding.issued
            }
            _ => return Err(Error::Unsolicited),
        };
        if !continuous(issued, received) {
            return Err(Error::ClockBreak);
        }
        let request = (sender.node_id, confirmation.request);
        // A solicitation issued strictly after an earlier reply from this host
        // boot arrived must be answered with a later host sample. At one
        // controller sample the order is unknown, so it counts as overlap.
        let stale: Vec<(Uuid, Uuid)> = self
            .slots
            .iter()
            .filter_map(|(other, slot)| match slot {
                Slot::Confirmed {
                    confirmation: seen,
                    received: seen_at,
                    ..
                } if seen.execution.host == execution.host
                    && seen.origin.boot == confirmation.origin.boot
                    && seen_at.origin == issued.origin
                    && issued.elapsed_nanos > seen_at.elapsed_nanos
                    && confirmation.sampled <= seen.sampled =>
                {
                    Some(*other)
                }
                _ => None,
            })
            .collect();
        if !stale.is_empty() {
            for other in stale.into_iter().chain([request]) {
                self.slots.insert(other, Slot::Ambiguous);
            }
            return Err(Error::Stale);
        }
        match self.slots.get(&request) {
            Some(Slot::Ambiguous) => return Err(Error::Ambiguous),
            Some(Slot::Confirmed {
                confirmation: prior,
                issued: prior_issued,
                ..
            }) => {
                if !prior.same_installation(&confirmation) {
                    self.slots.insert(request, Slot::Ambiguous);
                    return Err(Error::Ambiguous);
                }
                // Replace the counted reply only with one that is both
                // solicited later and sampled later. Either alone is a valid
                // bound, so keeping the counted one is safe.
                let later = prior_issued.origin == issued.origin
                    && issued.elapsed_nanos > prior_issued.elapsed_nanos;
                if !later || confirmation.sampled <= prior.sampled {
                    return Ok(false);
                }
            }
            None => {}
        }
        // One execution confirms one request, and one host boot serves all of
        // that host's requests.
        let conflicts: Vec<(Uuid, Uuid)> = self
            .slots
            .iter()
            .filter_map(|(other, slot)| match slot {
                Slot::Confirmed {
                    confirmation: seen, ..
                } if *other != request
                    && (seen.execution.generation == execution.generation
                        || (seen.execution.host == execution.host
                            && seen.origin.boot != confirmation.origin.boot)) =>
                {
                    Some(*other)
                }
                _ => None,
            })
            .collect();
        if !conflicts.is_empty() {
            for other in conflicts.into_iter().chain([request]) {
                self.slots.insert(other, Slot::Ambiguous);
            }
            return Err(Error::Ambiguous);
        }
        self.slots.insert(
            request,
            Slot::Confirmed {
                confirmation: Box::new(confirmation),
                issued,
                received,
            },
        );
        Ok(true)
    }

    /// Decide whether a planned outage of `outage_real_ns` may begin at the
    /// controller sample `now`. Sample `authority` and read `applied` for
    /// this decision, then take `now`. `timing` must be qualified for these
    /// hosts and this controller. Any refusal blocks the shutdown.
    pub fn decide(
        &self,
        authority: LeaderCommandAuthority,
        applied: &AppliedMaintenance,
        timing: Option<PlannedShutdownTiming>,
        outage_real_ns: u64,
        now: RenewalInstant,
    ) -> Result<PlannedShutdownClearance, PlannedShutdownBlock> {
        use PlannedShutdownBlock as Block;
        if authority != self.authority || applied.marker != self.applied.marker {
            return Err(Block::Leadership);
        }
        let (offer, activation) = evidence(authority, applied)?;
        if *offer != self.offer || *activation != self.activation {
            return Err(Block::Overwritten);
        }
        if !applied.hosts_live {
            return Err(Block::HostNotActive);
        }
        coverage(applied, offer)?;
        if applied.protected != self.applied.protected {
            return Err(Block::CoverageChanged);
        }
        let timing = timing.ok_or(Block::NoQualifiedTiming)?;
        if !timing.valid() {
            return Err(Block::InvalidTiming);
        }
        if outage_real_ns == 0 {
            return Err(Block::InvalidOutage);
        }
        let mut margin = u128::MAX;
        let mut covered = BTreeSet::new();
        for requests in &offer.proposal.hosts {
            let host = requests.host;
            for request in &requests.challenges {
                let (confirmation, issued, received) =
                    match self.slots.get(&(host.node_id, *request)) {
                        None => return Err(Block::Missing(host)),
                        Some(Slot::Ambiguous) => return Err(Block::Ambiguous(host)),
                        Some(Slot::Confirmed {
                            confirmation,
                            issued,
                            received,
                        }) => (confirmation, *issued, *received),
                    };
                if !continuous(issued, received) || !continuous(received, now) {
                    return Err(Block::ClockBreak(host));
                }
                let generation = confirmation.execution.generation;
                if !applied
                    .protected
                    .get(&generation)
                    .is_some_and(|(execution, ..)| confirmation.covers(execution))
                    || !covered.insert(generation)
                {
                    return Err(Block::Uncovered(host));
                }
                let left = usable_real_ns(confirmation, issued, now, timing, outage_real_ns)
                    .ok_or(Block::Expired(host))?;
                margin = margin.min(left);
            }
        }
        // Every live protected execution confirmed exactly one request.
        if let Some(execution) = applied
            .protected_executions()
            .find(|execution| !covered.contains(&execution.execution_generation))
        {
            return Err(Block::Uncovered(execution.node));
        }
        Ok(PlannedShutdownClearance {
            activation: activation.position,
            outage_real_ns,
            // The margin is below the remaining host time, a u64.
            margin_real_ns: u64::try_from(margin).unwrap_or(u64::MAX),
        })
    }
}

/// The real time a confirmed deadline leaves beyond the stop tail and
/// outage, or `None` when nothing is left. The host reaches `due` no
/// earlier than `floor((due - sampled) / fast)` real time after its sample.
/// The sample followed the solicitation, which followed `issued`, so the
/// sample is at most `ceil((now - issued) / slow)` real time old. That age
/// already includes the delivery of the solicitation and of the reply.
fn usable_real_ns(
    confirmation: &InstalledMaintenanceConfirmation,
    issued: RenewalInstant,
    now: RenewalInstant,
    timing: PlannedShutdownTiming,
    outage_real_ns: u64,
) -> Option<u128> {
    // Widened to u128: each product is below 2^84 and the sum of three terms
    // below 2^86, so nothing here can overflow. The callers checked that
    // `sampled < due` and `issued <= now`.
    let remaining_host = u128::from(confirmation.deadline.due - confirmation.sampled);
    let remaining = remaining_host * NOMINAL / u128::from(timing.fast_host_ppm);
    let age_controller = u128::from(now.elapsed_nanos - issued.elapsed_nanos);
    let age = (age_controller * NOMINAL).div_ceil(u128::from(timing.slow_controller_ppm));
    let needed = age + u128::from(timing.stop_tail_real_ns) + u128::from(outage_real_ns);
    remaining.checked_sub(needed).filter(|left| *left > 0)
}

/// Hosts of permits an admission could still bind: a permit with a
/// reservation revision whose ID no lease ledger, live or retired, holds.
/// The admission check refuses a permit without a reservation revision.
fn in_flight_placements(
    tx: &Connection,
    admitted: &BTreeSet<Version>,
) -> StorageResult<Vec<NodeActor>> {
    // The pinned JSON key format puts every permanent permit key, and no
    // other key, in this byte range: the closing quote of the kind sorts
    // just before `#`.
    let mut statement = tx
        .prepare("SELECT key, data FROM records WHERE key >= ?1 AND key < ?2")
        .map_err(sql_error)?;
    let mut rows = statement
        .query([
            br#"{"kind":"permanent_permit""#.as_slice(),
            br#"{"kind":"permanent_permit#"#.as_slice(),
        ])
        .map_err(sql_error)?;
    let mut hosts = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        let key: RecordKey = decode(&row.get::<_, Vec<u8>>(0).map_err(sql_error)?)?;
        let record: Record = decode(&row.get::<_, Vec<u8>>(1).map_err(sql_error)?)?;
        let (RecordKey::PermanentPermit(..), Record::PermanentPermit(permit)) = (key, record)
        else {
            return Err(StoreError::Corrupt);
        };
        if permit.reservation_revision.is_some() && !admitted.contains(&permit.id) {
            hosts.push(permit.node);
        }
    }
    hosts.sort_unstable();
    hosts.dedup();
    Ok(hosts)
}

impl SqliteStore {
    /// Read the applied offer, the latest applied activation, the applied
    /// position and roster, whether every host the offer names is still its
    /// active host incarnation, the live protected executions and the
    /// placements still in flight, in one transaction. Grants no authority.
    pub async fn applied_maintenance(&self) -> StorageResult<AppliedMaintenance> {
        let marker = self.marker();
        self.database
            .run(move |handle| {
                let tx = handle.connection.transaction().map_err(sql_error)?;
                let membership: Option<Membership> = raft_state(&tx, MEMBERSHIP)?;
                let applied = raft::last_applied(&tx)?;
                let state = super::control_state(&tx)?;
                let rows = Rows::new(
                    &tx,
                    #[cfg(test)]
                    None,
                );
                let hosts_live = match &state.maintenance_offer {
                    Some(offer) => {
                        maintenance::hosts_eligible(&rows, &offer.proposal)?
                            && !maintenance::authority_closed(&rows, &offer.proposal)?
                    }
                    None => false,
                };
                let epoch = installation_epoch(&rows)?;
                let mut protected = BTreeMap::new();
                let mut admitted = BTreeSet::new();
                rows.visit_lease_inventory(|ledger| {
                    let admission = ledger.admission();
                    admitted.insert(admission.permit_id);
                    let execution = admission.execution;
                    if !ledger.retired()
                        && execution.epoch == epoch
                        && protected
                            .insert(
                                execution.execution_generation,
                                (execution, admission.permit_id, admission.binding),
                            )
                            .is_some()
                    {
                        return Err(StoreError::Corrupt);
                    }
                    Ok(true)
                })?;
                let in_flight = in_flight_placements(&tx, &admitted)?;
                Ok(AppliedMaintenance {
                    marker,
                    applied: applied.as_ref().map(LogPosition::from_log_id),
                    membership: membership
                        .and_then(|membership| membership.log_id().map(Revision::from_log_id)),
                    offer: state.maintenance_offer,
                    activation: state.maintenance_activations.last().cloned(),
                    hosts_live,
                    protected,
                    in_flight,
                })
            })
            .await
    }
}

#[cfg(test)]
impl AppliedMaintenance {
    pub(crate) fn for_test(
        marker: StoreMarker,
        applied: Option<LogPosition>,
        membership: Option<Revision>,
        offer: Option<CommittedMaintenanceOffer>,
        activation: Option<CommittedMaintenanceActivation>,
        hosts_live: bool,
    ) -> Self {
        Self {
            marker,
            applied,
            membership,
            offer,
            activation,
            hosts_live,
            protected: BTreeMap::new(),
            in_flight: Vec::new(),
        }
    }

    pub(crate) fn set_applied_for_test(&mut self, applied: LogPosition) {
        self.applied = Some(applied);
    }

    pub(crate) fn set_membership_for_test(&mut self, membership: Revision) {
        self.membership = Some(membership);
    }

    pub(crate) fn set_hosts_live_for_test(&mut self, hosts_live: bool) {
        self.hosts_live = hosts_live;
    }

    pub(crate) fn set_evidence_for_test(
        &mut self,
        offer: Option<CommittedMaintenanceOffer>,
        activation: Option<CommittedMaintenanceActivation>,
    ) {
        self.offer = offer;
        self.activation = activation;
    }

    pub(crate) fn set_protected_for_test(
        &mut self,
        protected: impl IntoIterator<Item = ProtectedExecution>,
    ) {
        self.protected = protected
            .into_iter()
            .enumerate()
            .map(|(index, execution)| {
                (
                    execution.execution_generation,
                    (execution, index as u64 + 1, LeaseBinding::Vm),
                )
            })
            .collect();
    }

    pub(crate) fn set_in_flight_for_test(&mut self, in_flight: Vec<NodeActor>) {
        self.in_flight = in_flight;
    }
}
