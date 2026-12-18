use super::{
    admission, control_state, save_control_state, timeout, unavailable, wire,
    LeaderCommandAuthority, LogPosition, Revision, MAX_COMMAND_BYTES,
};
use crate::{
    database::raft_state,
    raft::{LogId, Membership, Prepared, MEMBERSHIP},
    records::Rows,
    SqliteStore, StoreMarker,
};
use canaveral_domain::{
    Applied, ErrorCode, NodeActor, NodeState, Outcome, StorageResult, StoreError,
};
use futures_util::StreamExt;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

/// A request to prepare a maintenance deadline for the exact host incarnations.
/// The duration is measured from each host's original request sample.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceProposal {
    pub hosts: Vec<NodeActor>,
    pub duration_ns: u64,
}

impl MaintenanceProposal {
    fn valid(&self) -> bool {
        self.duration_ns > 0
            && !self.hosts.is_empty()
            && self
                .hosts
                .iter()
                .all(|host| !host.node_id.is_nil() && host.incarnation > 0)
            && self
                .hosts
                .windows(2)
                .all(|pair| pair[0].node_id < pair[1].node_id)
            && wire::encode(self, MAX_COMMAND_BYTES).is_ok()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OfferRequest {
    authority: LeaderCommandAuthority,
    proposal: MaintenanceProposal,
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
    pub(super) fn valid_snapshot(&self, marker: StoreMarker, applied: LogPosition) -> bool {
        let leader = self.authority.leader;
        leader.valid()
            && leader.installation_id == marker.installation_id
            && leader.epoch == marker.epoch
            && leader.node_id == self.position.leader
            && self.authority.term == self.position.term
            && self.authority.membership.term <= self.position.term
            && self.authority.membership.index < self.position.index
            && self.position.term <= applied.term
            && (self.position.index < applied.index || self.position == applied)
            && self.proposal.valid()
    }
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
    if !offer.valid_snapshot(marker, position)
        || !admission::voter(offer.authority.leader, &membership)
        || membership.log_id().map(Revision::from_log_id) != Some(offer.authority.membership)
    {
        return rejected();
    }
    for host in &offer.proposal.hosts {
        if !rows.node(host.node_id)?.is_some_and(|node| {
            node.cluster.incarnation == host.incarnation
                && node.cluster.state == NodeState::Active
                && !node.cluster.roles.host.is_empty()
        }) {
            return rejected();
        }
    }
    let mut state = control_state(tx)?;
    state.maintenance_offer = Some(offer);
    save_control_state(tx, &state)?;
    Ok(Applied::Empty.into())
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
        proposal.hosts.sort_unstable();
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
