use super::{
    admission, control::Epochs, control_state, save_control_state, timeout, unavailable, wire,
    ConsensusGate, LeaderCommandAuthority, LogPosition, PendingLeaderCommand, Revision,
    MAX_COMMAND_BYTES,
};
use crate::{
    database::raft_state,
    raft::{LogId, Membership, Prepared, MEMBERSHIP},
    records::Rows,
    SqliteStore, StoreMarker,
};
use canaveral_domain::{
    Applied, Command, ErrorCode, Mutation, NodeActor, NodeState, Outcome, StorageResult,
    StoreError, MAX_MAINTENANCE_DURATION_NS,
};
use futures_util::StreamExt;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// The original supervisor request challenges for the protected executions on one host.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceHostRequests {
    pub host: NodeActor,
    pub challenges: Vec<Uuid>,
}

/// A request to prepare a maintenance deadline for the exact host incarnations.
/// The duration is measured from each host's original request sample.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceProposal {
    pub hosts: Vec<MaintenanceHostRequests>,
    pub duration_ns: u64,
}

impl MaintenanceProposal {
    fn valid(&self) -> bool {
        (1..=MAX_MAINTENANCE_DURATION_NS).contains(&self.duration_ns)
            && !self.hosts.is_empty()
            && self.hosts.iter().all(|requests| {
                !requests.host.node_id.is_nil()
                    && requests.host.incarnation > 0
                    && !requests.challenges.is_empty()
                    && requests.challenges.iter().all(|id| !id.is_nil())
                    && requests.challenges.windows(2).all(|pair| pair[0] < pair[1])
            })
            && self
                .hosts
                .windows(2)
                .all(|pair| pair[0].host.node_id < pair[1].host.node_id)
            && wire::encode(self, MAX_COMMAND_BYTES).is_ok()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OfferRequest {
    pub(super) authority: LeaderCommandAuthority,
    pub(super) proposal: MaintenanceProposal,
}

/// A committed offer is evidence for preparation only. Every retry written at
/// a new Raft position has a new identity, even with the same host roster.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommittedMaintenanceOffer {
    pub authority: LeaderCommandAuthority,
    pub position: LogPosition,
    pub proposal: MaintenanceProposal,
}

impl CommittedMaintenanceOffer {
    /// `epochs` says which epoch wrote each position: an offer replayed
    /// from an earlier epoch stays valid at its own position, under its own
    /// leader, and never as a claim of the current one.
    pub(super) fn valid_snapshot(
        &self,
        marker: StoreMarker,
        epochs: Epochs<'_>,
        applied: LogPosition,
    ) -> bool {
        let leader = self.authority.leader;
        leader.valid()
            && leader.installation_id == marker.installation_id
            && leader.epoch <= marker.epoch
            && epochs.wrote(leader.epoch, self.position)
            && epochs.at(self.authority.membership.index) == leader.epoch
            && leader.node_id == self.position.leader
            && self.authority.term == self.position.term
            && self.authority.membership.term <= self.position.term
            && self.authority.membership.index < self.position.index
            && self.position.term <= applied.term
            && (self.position.index < applied.index || self.position == applied)
            && self.proposal.valid()
    }
}

/// Every named host is still the active host incarnation the offer names.
pub(super) fn hosts_eligible(
    rows: &Rows<'_>,
    proposal: &MaintenanceProposal,
) -> StorageResult<bool> {
    for requests in &proposal.hosts {
        let host = requests.host;
        if !rows.node(host.node_id)?.is_some_and(|node| {
            node.cluster.incarnation == host.incarnation
                && node.cluster.state == NodeState::Active
                && !node.cluster.roles.host.is_empty()
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn apply(
    tx: &Connection,
    rows: Rows<'_>,
    marker: StoreMarker,
    position: LogId,
    request: OfferRequest,
) -> StorageResult<Outcome> {
    let position = LogPosition::from_log_id(&position);
    let membership: Membership = raft_state(tx, MEMBERSHIP)?.ok_or(StoreError::Corrupt)?;
    let offer = CommittedMaintenanceOffer {
        authority: request.authority,
        position,
        proposal: request.proposal,
    };
    let rejected = || Ok(Applied::Rejected(ErrorCode::PreconditionRequired).into());
    let mut state = control_state(tx)?;
    if !offer.valid_snapshot(marker, state.epochs(), position)
        || !admission::voter(offer.authority.leader, &membership)
        || membership.log_id().map(Revision::from_log_id) != Some(offer.authority.membership)
    {
        return rejected();
    }
    if !hosts_eligible(&rows, &offer.proposal)? {
        return rejected();
    }
    // An offer of this epoch needs this epoch's own capability.
    if state.dispatch_support(marker.epoch).is_none() {
        return rejected();
    }
    if let Some(prior) = state.maintenance_offer.replace(offer) {
        state.prior_maintenance_offers.push(prior);
    }
    save_control_state(tx, &state)?;
    Ok(Applied::Empty.into())
}

/// One host's report that each supervisor the offer names for it durably
/// prepared the prospective deadline of that exact offer. The host daemon
/// sends it only after every named challenge has a durable preparation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceAcknowledgement {
    pub host: NodeActor,
    pub offer: LogPosition,
    pub challenges: Vec<Uuid>,
}

/// An acknowledgement together with the host incarnation that sent it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatedMaintenanceAcknowledgement {
    sender: NodeActor,
    acknowledgement: MaintenanceAcknowledgement,
}

impl AuthenticatedMaintenanceAcknowledgement {
    /// The caller must have authenticated `sender` as this exact host
    /// incarnation of the local installation and epoch, from the channel the
    /// acknowledgement arrived on, and must pass the received acknowledgement
    /// unchanged. The store cannot check either obligation. It refuses an
    /// acknowledgement whose sender differs from the host it names.
    pub fn from_authenticated(
        sender: NodeActor,
        acknowledgement: MaintenanceAcknowledgement,
    ) -> Self {
        Self {
            sender,
            acknowledgement,
        }
    }
}

/// Why an acknowledgement cannot count towards an activation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaintenanceAcknowledgementError {
    /// The authenticated sender is not the host incarnation it names.
    OtherSender,
    /// It acknowledges a different offer, including one this offer replaced
    /// or one at the same index in another term.
    OtherOffer,
    /// The offer names no host with this node ID and incarnation.
    NotNamed,
    /// Its challenge set differs from the offer's set for this host.
    Challenges,
}

/// Acknowledgements collected in memory for one committed offer. Nothing is
/// persisted: a controller that crashes before activation commits leaves
/// every lease as it was and collects again. Each host counts at most once.
#[derive(Clone, Debug)]
pub struct MaintenanceAcknowledgements {
    offer: CommittedMaintenanceOffer,
    received: BTreeMap<Uuid, MaintenanceAcknowledgement>,
}

impl MaintenanceAcknowledgements {
    /// Begin a collection for the applied offer read from this store.
    pub fn new(offer: CommittedMaintenanceOffer) -> Self {
        Self {
            offer,
            received: BTreeMap::new(),
        }
    }

    pub fn offer(&self) -> &CommittedMaintenanceOffer {
        &self.offer
    }

    /// Count one authenticated acknowledgement. `Ok(false)` reports an exact
    /// repeat from a host that is already counted.
    pub fn record(
        &mut self,
        acknowledgement: AuthenticatedMaintenanceAcknowledgement,
    ) -> Result<bool, MaintenanceAcknowledgementError> {
        let AuthenticatedMaintenanceAcknowledgement {
            sender,
            acknowledgement: mut ack,
        } = acknowledgement;
        if sender != ack.host {
            return Err(MaintenanceAcknowledgementError::OtherSender);
        }
        if ack.offer != self.offer.position {
            return Err(MaintenanceAcknowledgementError::OtherOffer);
        }
        let Some(requests) = self
            .offer
            .proposal
            .hosts
            .iter()
            .find(|requests| requests.host == ack.host)
        else {
            return Err(MaintenanceAcknowledgementError::NotNamed);
        };
        ack.challenges.sort_unstable();
        if ack.challenges != requests.challenges {
            return Err(MaintenanceAcknowledgementError::Challenges);
        }
        // The offer fixes every field, so a repeat is identical.
        Ok(self.received.insert(ack.host.node_id, ack).is_none())
    }

    /// Named host incarnations without a counted acknowledgement.
    pub fn missing(&self) -> Vec<NodeActor> {
        self.offer
            .proposal
            .hosts
            .iter()
            .map(|requests| requests.host)
            .filter(|host| !self.received.contains_key(&host.node_id))
            .collect()
    }

    pub fn complete(&self) -> bool {
        self.missing().is_empty()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActivationRequest {
    pub(super) authority: LeaderCommandAuthority,
    pub(super) offer: LogPosition,
    pub(super) acknowledgements: Vec<MaintenanceAcknowledgement>,
}

/// Committed authority for the named supervisors to install the deadlines
/// they prepared for one offer. It changes no ordinary grant or cut-off,
/// and it outlives a successor offer. The loss gate holds every incarnation
/// of each named node through its full maintenance hold; recovery still holds
/// every retained offer. No supervisor receives it yet.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommittedMaintenanceActivation {
    pub authority: LeaderCommandAuthority,
    pub position: LogPosition,
    pub offer: LogPosition,
    pub acknowledgements: Vec<MaintenanceAcknowledgement>,
}

/// One acknowledgement per named host, in the offer's order, for its exact
/// incarnation, offer position and challenge set.
fn acknowledged(
    offer: &CommittedMaintenanceOffer,
    acknowledgements: &[MaintenanceAcknowledgement],
) -> bool {
    acknowledgements.len() == offer.proposal.hosts.len()
        && offer
            .proposal
            .hosts
            .iter()
            .zip(acknowledgements)
            .all(|(requests, ack)| {
                ack.host == requests.host
                    && ack.offer == offer.position
                    && ack.challenges == requests.challenges
            })
}

impl CommittedMaintenanceActivation {
    /// Check the activation against the offer it names. The activating
    /// leadership may be newer than the offer's, but not its voter roster.
    pub(super) fn valid_snapshot(
        &self,
        marker: StoreMarker,
        epochs: Epochs<'_>,
        applied: LogPosition,
        offer: &CommittedMaintenanceOffer,
    ) -> bool {
        let leader = self.authority.leader;
        leader.valid()
            && leader.installation_id == marker.installation_id
            && leader.epoch <= marker.epoch
            // An activation belongs to its offer's epoch: a later epoch
            // cannot activate an offer it inherited.
            && leader.epoch == offer.authority.leader.epoch
            && epochs.wrote(leader.epoch, self.position)
            && leader.node_id == self.position.leader
            && self.authority.term == self.position.term
            && self.authority.membership == offer.authority.membership
            && self.offer == offer.position
            && offer.position.term <= self.position.term
            && offer.position.index < self.position.index
            && self.position.term <= applied.term
            && (self.position.index < applied.index || self.position == applied)
            && acknowledged(offer, &self.acknowledgements)
    }
}

/// A staged loss intent is unresolved until its confirmation or a later
/// term or roster entry drops it. Activation must not bind across it.
pub(crate) fn unresolved_loss(
    pending: Option<&PendingLeaderCommand>,
    gate: Option<&dyn ConsensusGate>,
) -> bool {
    pending.is_some_and(|pending| {
        let command = pending.command();
        let Command::V2(body) = command;
        matches!(body.mutation, Mutation::DeclareProtectedHostLost { .. })
            || gate.is_some_and(|gate| gate.loss_subject(command).is_some())
    })
}

pub(crate) fn activate(
    tx: &Connection,
    rows: Rows<'_>,
    marker: StoreMarker,
    position: LogId,
    request: ActivationRequest,
    unresolved_loss: bool,
) -> StorageResult<Outcome> {
    let position = LogPosition::from_log_id(&position);
    let membership: Membership = raft_state(tx, MEMBERSHIP)?.ok_or(StoreError::Corrupt)?;
    let rejected = || Ok(Applied::Rejected(ErrorCode::PreconditionRequired).into());
    let mut state = control_state(tx)?;
    let activation = CommittedMaintenanceActivation {
        authority: request.authority,
        position,
        offer: request.offer,
        acknowledgements: request.acknowledgements,
    };
    // Only the current offer can activate, once.
    let Some(offer) = state.maintenance_offer.as_ref() else {
        return rejected();
    };
    if unresolved_loss
        || state.dispatch_support(marker.epoch).is_none()
        || !activation.valid_snapshot(marker, state.epochs(), position, offer)
        || !admission::voter(activation.authority.leader, &membership)
        || membership.log_id().map(Revision::from_log_id) != Some(activation.authority.membership)
        || state
            .maintenance_activations
            .iter()
            .any(|prior| prior.offer == activation.offer)
        || !hosts_eligible(&rows, &offer.proposal)?
        || authority_closed(&rows, &offer.proposal)?
    {
        return rejected();
    }
    state.maintenance_activations.push(activation);
    save_control_state(tx, &state)?;
    Ok(Applied::Empty.into())
}

/// A committed loss that closed a named incarnation's authority came first in
/// the prefix. Activating after it would extend the host past its replacement.
pub(super) fn authority_closed(
    rows: &Rows<'_>,
    proposal: &MaintenanceProposal,
) -> StorageResult<bool> {
    for requests in &proposal.hosts {
        if canaveral_domain::persistence::protected_host_authority_closed(rows, requests.host)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Start the leader's local hold for an activation this replica just applied.
pub(crate) fn record_applied(
    tx: &Connection,
    db: &crate::Database,
    position: LogId,
) -> StorageResult<()> {
    super::loss_inventory::record_activation(tx, db, LogPosition::from_log_id(&position))
}

impl SqliteStore {
    /// Submit an inert preparation offer from the indicated local leadership.
    /// A timeout leaves the commit outcome uncertain. Read the applied offer
    /// before retrying if the previous identity still matters.
    pub async fn commit_maintenance_offer(
        &self,
        authority: LeaderCommandAuthority,
        mut proposal: MaintenanceProposal,
    ) -> StorageResult<Option<CommittedMaintenanceOffer>> {
        proposal
            .hosts
            .sort_unstable_by_key(|requests| requests.host.node_id);
        for requests in &mut proposal.hosts {
            requests.challenges.sort_unstable();
        }
        if !proposal.valid() {
            return Ok(None);
        }
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        timeout(lane, async {
            lane.allow_local(&[]).await?;
            let prepared = Prepared::MaintenanceOffer(Box::new(OfferRequest {
                authority,
                proposal: proposal.clone(),
            }));
            let (mut responses, first) = lane
                .submit_batch_bound(vec![prepared], Some(authority))
                .await?;
            let reply = match first {
                Some(first) => first,
                None => responses.next().await,
            }
            .and_then(Result::ok)
            .and_then(Result::ok)
            .ok_or_else(unavailable)?;
            match reply.response {
                Some(Outcome::V1(Applied::Empty)) => Ok(Some(CommittedMaintenanceOffer {
                    authority,
                    position: LogPosition::from_log_id(&reply.log_id),
                    proposal,
                })),
                Some(Outcome::V1(Applied::Rejected(_))) => Ok(None),
                _ => Err(unavailable()),
            }
        })
        .await
    }

    /// Activate the collected offer once every named host acknowledged it.
    /// Returns `None` without appending when the collection is incomplete or
    /// the local applied state already rules it out, and when apply refuses.
    /// A timeout leaves the outcome uncertain: read the applied activations
    /// before collecting again.
    pub async fn commit_maintenance_activation(
        &self,
        authority: LeaderCommandAuthority,
        acknowledgements: &MaintenanceAcknowledgements,
    ) -> StorageResult<Option<CommittedMaintenanceActivation>> {
        if !acknowledgements.complete() {
            return Ok(None);
        }
        let offer = acknowledgements.offer.clone();
        let request = ActivationRequest {
            authority,
            offer: offer.position,
            acknowledgements: acknowledgements.received.values().cloned().collect(),
        };
        if !acknowledged(&offer, &request.acknowledgements)
            || wire::encode(&request, MAX_COMMAND_BYTES).is_err()
        {
            return Ok(None);
        }
        let current = offer.clone();
        let open = self
            .database
            .run(move |handle| {
                let state = control_state(&handle.connection)?;
                Ok(state.maintenance_offer.as_ref() == Some(&current)
                    && !state
                        .maintenance_activations
                        .iter()
                        .any(|prior| prior.offer == current.position))
            })
            .await?;
        if !open {
            return Ok(None);
        }
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        timeout(lane, async {
            lane.allow_local(&[]).await?;
            let prepared = Prepared::MaintenanceActivation(Box::new(request.clone()));
            let (mut responses, first) = lane
                .submit_batch_bound(vec![prepared], Some(authority))
                .await?;
            let reply = match first {
                Some(first) => first,
                None => responses.next().await,
            }
            .and_then(Result::ok)
            .and_then(Result::ok)
            .ok_or_else(unavailable)?;
            match reply.response {
                Some(Outcome::V1(Applied::Empty)) => Ok(Some(CommittedMaintenanceActivation {
                    authority,
                    position: LogPosition::from_log_id(&reply.log_id),
                    offer: request.offer,
                    acknowledgements: request.acknowledgements,
                })),
                Some(Outcome::V1(Applied::Rejected(_))) => Ok(None),
                _ => Err(unavailable()),
            }
        })
        .await
    }

    /// Every applied activation in log order, including those whose offer a
    /// successor replaced, after a restart or snapshot too.
    pub async fn applied_maintenance_activations(
        &self,
    ) -> StorageResult<Vec<CommittedMaintenanceActivation>> {
        self.database
            .run(|handle| Ok(control_state(&handle.connection)?.maintenance_activations))
            .await
    }

    /// Read the local applied offer, including after a restart or snapshot.
    /// Leadership and freshness must be checked separately before relaying it.
    pub async fn applied_maintenance_offer(
        &self,
    ) -> StorageResult<Option<CommittedMaintenanceOffer>> {
        self.database
            .run(|handle| Ok(control_state(&handle.connection)?.maintenance_offer))
            .await
    }
}
