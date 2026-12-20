//! The controller-side planned shutdown gate of D118 and phase 1 item 10.
//!
//! A planned shutdown of a control node may proceed only while every
//! protected execution that the latest applied activation names has
//! confirmed its installed maintenance deadline, and each confirmation still
//! leaves a conservative usable interval that covers the whole planned
//! outage. Nothing here persists, signs or sends anything. A clearance is
//! evidence for one decision at one controller sample, not authority.
use super::{
    maintenance, CommittedMaintenanceActivation, CommittedMaintenanceOffer, LeaderCommandAuthority,
    LogPosition, RenewalInstant, Revision,
};
use crate::{
    database::{raft_state, sql_error},
    raft::{self, Membership, MEMBERSHIP},
    records::Rows,
    SqliteStore, StoreMarker,
};
use canaveral_domain::{NodeActor, StorageResult};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

/// The supervisor binds this context into the digest of an offer's challenge
/// list for one host. The two must stay identical.
const CHALLENGES_CONTEXT: &[u8] = b"canaveral/maintenance-challenges/v1\0";
const NOMINAL: u128 = 1_000_000;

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
}

impl AppliedMaintenance {
    /// The latest applied activation, which the gate requires.
    pub fn activation(&self) -> Option<&CommittedMaintenanceActivation> {
        self.activation.as_ref()
    }

    pub fn offer(&self) -> Option<&CommittedMaintenanceOffer> {
        self.offer.as_ref()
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

/// A supervisor's `MaintenanceConfirmation`, field for field: the
/// execution, its clock origin, the `InstalledMaintenance` (offer and
/// activation positions, request ID, challenge digest and deadline) and the
/// host sample at which the durable record and confirmed arm both carried
/// the deadline. The host daemon converts it unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstalledMaintenanceConfirmation {
    pub execution: ConfirmedExecution,
    pub origin: SupervisorOrigin,
    pub offer: LogPosition,
    pub activation: LogPosition,
    pub request: Uuid,
    pub challenges: [u8; 32],
    pub deadline: HostDeadline,
    pub sampled: u64,
}

impl InstalledMaintenanceConfirmation {
    /// Everything except the freshness sample. A supervisor that confirms the
    /// same installation again keeps all of it.
    fn same_installation(&self, other: &Self) -> bool {
        Self {
            sampled: 0,
            ..*self
        } == Self {
            sampled: 0,
            ..*other
        }
    }
}

/// A confirmation together with the host incarnation that sent it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AuthenticatedMaintenanceConfirmation {
    sender: NodeActor,
    confirmation: InstalledMaintenanceConfirmation,
}

impl AuthenticatedMaintenanceConfirmation {
    /// The caller must have authenticated `sender` as this exact host
    /// incarnation of the local installation and epoch, from the channel the
    /// confirmation arrived on, and must pass it unchanged. The gate refuses
    /// a confirmation whose execution names another host or incarnation.
    pub fn from_authenticated(
        sender: NodeActor,
        confirmation: InstalledMaintenanceConfirmation,
    ) -> Self {
        Self {
            sender,
            confirmation,
        }
    }
}

/// Why a confirmation cannot count.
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
    /// The deadline is malformed or not for the offered duration.
    Deadline,
    /// It was sampled before its request or at or after its due time.
    NotLive,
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
    /// The controller clock advances at least this fast, so the real age of
    /// a receipt is at most its controller age divided by this rate.
    pub slow_controller_ppm: u32,
    /// Real time from a confirmation's host sample to its controller receipt.
    pub delivery_real_ns: u64,
    /// Real time from a clearance until the control node has stopped. The
    /// outage is counted only after it.
    pub stop_tail_real_ns: u64,
}

impl PlannedShutdownTiming {
    fn valid(self) -> bool {
        u128::from(self.fast_host_ppm) >= NOMINAL
            && (1..=NOMINAL).contains(&u128::from(self.slow_controller_ppm))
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
    /// No qualified timing was supplied.
    NoQualifiedTiming,
    /// The timing bounds are outside their ranges.
    InvalidTiming,
    /// The planned outage is empty.
    InvalidOutage,
    /// A named request of this host has no confirmation.
    Missing(NodeActor),
    /// A named request of this host has conflicting confirmations.
    Ambiguous(NodeActor),
    /// The controller clock origin changed or went back since the receipt.
    ClockBreak(NodeActor),
    /// The usable interval no longer covers the outage.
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
        received: RenewalInstant,
    },
    Ambiguous,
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

impl PlannedShutdownConfirmations {
    /// Begin a collection for the latest applied activation, under the
    /// leadership sampled with `leader_command_authority`.
    pub fn new(
        authority: LeaderCommandAuthority,
        applied: &AppliedMaintenance,
    ) -> Result<Self, PlannedShutdownBlock> {
        let (offer, activation) = evidence(authority, applied)?;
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
        })
    }

    pub fn activation(&self) -> &CommittedMaintenanceActivation {
        &self.activation
    }

    /// Count one confirmation, received at the controller sample `received`
    /// taken when it arrived. `Ok(false)` reports a repeat or an older sample
    /// of an installation already counted.
    pub fn record(
        &mut self,
        confirmation: AuthenticatedMaintenanceConfirmation,
        received: RenewalInstant,
    ) -> Result<bool, MaintenanceConfirmationError> {
        use MaintenanceConfirmationError as Error;
        let AuthenticatedMaintenanceConfirmation {
            sender,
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
        let deadline = confirmation.deadline;
        if !deadline.valid() || deadline.duration_ns != self.offer.proposal.duration_ns {
            return Err(Error::Deadline);
        }
        if confirmation.sampled < deadline.sent || confirmation.sampled >= deadline.due {
            return Err(Error::NotLive);
        }
        let request = (sender.node_id, confirmation.request);
        match self.slots.get(&request) {
            Some(Slot::Ambiguous) => return Err(Error::Ambiguous),
            Some(Slot::Confirmed {
                confirmation: prior,
                ..
            }) => {
                if !prior.same_installation(&confirmation) {
                    self.slots.insert(request, Slot::Ambiguous);
                    return Err(Error::Ambiguous);
                }
                // Keep the freshest sample and, for one sample, its first
                // receipt, which charges the most age.
                if confirmation.sampled <= prior.sampled {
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
        let timing = timing.ok_or(Block::NoQualifiedTiming)?;
        if !timing.valid() {
            return Err(Block::InvalidTiming);
        }
        if outage_real_ns == 0 {
            return Err(Block::InvalidOutage);
        }
        let mut margin = u128::MAX;
        for requests in &offer.proposal.hosts {
            let host = requests.host;
            for request in &requests.challenges {
                let (confirmation, received) = match self.slots.get(&(host.node_id, *request)) {
                    None => return Err(Block::Missing(host)),
                    Some(Slot::Ambiguous) => return Err(Block::Ambiguous(host)),
                    Some(Slot::Confirmed {
                        confirmation,
                        received,
                    }) => (confirmation, received),
                };
                if now.origin != received.origin || now.elapsed_nanos < received.elapsed_nanos {
                    return Err(Block::ClockBreak(host));
                }
                let left = usable_real_ns(confirmation, *received, now, timing, outage_real_ns)
                    .ok_or(Block::Expired(host))?;
                margin = margin.min(left);
            }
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
/// earlier than `floor((due - sampled) / fast)` real time after its sample,
/// which preceded the receipt by at most the delivery bound. The receipt is
/// at most `ceil(age / slow)` real time old.
fn usable_real_ns(
    confirmation: &InstalledMaintenanceConfirmation,
    received: RenewalInstant,
    now: RenewalInstant,
    timing: PlannedShutdownTiming,
    outage_real_ns: u64,
) -> Option<u128> {
    // Widened to u128: each product is below 2^84 and the sum of four terms
    // below 2^86, so nothing here can overflow. The callers checked that
    // `sampled < due` and `received <= now`.
    let remaining_host = u128::from(confirmation.deadline.due - confirmation.sampled);
    let remaining = remaining_host * NOMINAL / u128::from(timing.fast_host_ppm);
    let age_controller = u128::from(now.elapsed_nanos - received.elapsed_nanos);
    let age = (age_controller * NOMINAL).div_ceil(u128::from(timing.slow_controller_ppm));
    let needed = u128::from(timing.delivery_real_ns)
        + age
        + u128::from(timing.stop_tail_real_ns)
        + u128::from(outage_real_ns);
    remaining.checked_sub(needed).filter(|left| *left > 0)
}

impl SqliteStore {
    /// Read the applied offer, the latest applied activation, the applied
    /// position and roster, and whether every host the offer names is still
    /// its active host incarnation, in one transaction. Grants no authority.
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
                Ok(AppliedMaintenance {
                    marker,
                    applied: applied.as_ref().map(LogPosition::from_log_id),
                    membership: membership
                        .and_then(|membership| membership.log_id().map(Revision::from_log_id)),
                    offer: state.maintenance_offer,
                    activation: state.maintenance_activations.last().cloned(),
                    hosts_live,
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
}
