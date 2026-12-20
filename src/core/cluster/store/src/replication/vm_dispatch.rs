//! Capability gate for protected VM entries introduced after rc.1.
//!
//! An authenticated ALPN is checked for each channel before sending a new
//! entry. Separately, a leader commits its observations about the exact
//! voters before the application can emit the new commands.
use super::{
    control::{control_state, save_control_state, Epochs},
    refused,
    transport::deadline,
    unavailable, LeaderCommandAuthority, LogPosition, MembershipError, PeerIdentity, Replication,
    Revision, DIAL_TIMEOUT, MAX_PEERS,
};
use crate::{
    database::{decode, raft_state, sql_error, sql_index},
    raft::{self, LogId, Membership, Payload, Prepared, Voters},
    records::Rows,
    SqliteStore, StoreMarker,
};
use canaveral_domain::{Applied, Command, ErrorCode, Mutation, Outcome, StorageResult, StoreError};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, sync::Arc};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Certification {
    pub(super) authority: LeaderCommandAuthority,
    pub(super) peers: Vec<PeerIdentity>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Supported {
    first: LogPosition,
    peers: BTreeMap<Uuid, PeerIdentity>,
}

impl Supported {
    /// A capability of `epoch` was first committed at a position that
    /// epoch wrote and certifies only identities of that epoch.
    pub(super) fn valid_snapshot(
        &self,
        marker: StoreMarker,
        epochs: Epochs<'_>,
        epoch: u64,
        applied: LogId,
    ) -> bool {
        !self.peers.is_empty()
            && self.peers.len() <= MAX_PEERS
            && self.first.index <= applied.index
            && epoch <= marker.epoch
            && epochs.wrote(epoch, self.first)
            && self.peers.iter().all(|(id, peer)| {
                *id == peer.node_id
                    && peer.valid()
                    && peer.installation_id == marker.installation_id
                    && peer.epoch == epoch
            })
    }

    /// Whether this capability names the exact identity of every voter.
    fn certifies(&self, local: PeerIdentity, membership: &Membership) -> bool {
        membership
            .voter_ids()
            .all(|id| self.certifies_member(local, membership, id))
    }

    fn certifies_member(&self, local: PeerIdentity, membership: &Membership, id: Uuid) -> bool {
        membership
            .get_node(&id)
            .is_some_and(|member| self.peers.get(&id) == Some(&member.peer(local).identity))
    }
}

pub(super) fn new_command(command: &Command) -> bool {
    let Command::V2(body) = command;
    matches!(
        body.mutation,
        Mutation::CreateClusterVm { .. }
            | Mutation::WithdrawUnadmittedVm { .. }
            // The operator drain for planned VM moves postdates rc.1 too.
            | Mutation::SetNodeDraining { .. }
    )
}

pub(super) fn new_payload(payload: &Payload) -> bool {
    let Payload::Normal(prepared) = payload else {
        return false;
    };
    certification(prepared) || dispatch_command(prepared)
}

fn certification(prepared: &Prepared) -> bool {
    matches!(prepared, Prepared::VmDispatchSupport(_))
}

pub(super) fn dispatch_command(prepared: &Prepared) -> bool {
    match prepared {
        // The same protected-VM voter certification gates offer submission and
        // prevents legacy connections from receiving these log entries or snapshots.
        Prepared::MaintenanceOffer(_) | Prepared::MaintenanceActivation(_) => true,
        Prepared::Command { command, .. } => new_command(command),
        Prepared::LeaderIntent(request) | Prepared::LeaderConfirmation { request, .. } => {
            new_command(request.command())
        }
        Prepared::MeshFence(command) => matches!(
            **command,
            super::mesh_fencing::MeshFenceCommand::ReleaseLostVm(_)
                | super::mesh_fencing::MeshFenceCommand::ReplaceWithRecentHost { .. }
        ),
        _ => false,
    }
}

fn voters_certified(local: PeerIdentity, proposed: &Voters, supported: &Supported) -> bool {
    proposed.voter_ids().all(|id| {
        proposed
            .get_node(&id)
            .is_some_and(|member| supported.peers.get(&id) == Some(&member.peer(local).identity))
    })
}

pub(crate) fn apply(
    tx: &Connection,
    marker: StoreMarker,
    position: LogId,
    request: Certification,
) -> StorageResult<Outcome> {
    let rejected = || Applied::Rejected(ErrorCode::PreconditionRequired).into();
    let mut state = control_state(tx)?;
    let Some(membership): Option<Membership> = raft_state(tx, raft::MEMBERSHIP)? else {
        return Ok(rejected());
    };
    let leader = request.authority.leader;
    // The certification is of the store's own epoch, which its recovery
    // bases must place.
    if !leader.same_group(PeerIdentity::from_marker(marker, 1))
        || state.epochs().current() != marker.epoch
        || !super::raft_voter(leader, &membership)
        || position.committed_leader_id().node_id != leader.node_id
        || position.committed_leader_id().term != request.authority.term
        || membership.log_id().map(Revision::from_log_id) != Some(request.authority.membership)
        || membership.get_joint_config().len() != 1
        || request.peers.is_empty()
        || request.peers.len() > MAX_PEERS
        || !canaveral_domain::persistence::protected_host_failover(&Rows::new(
            tx,
            #[cfg(test)]
            None,
        ))?
    {
        return Ok(rejected());
    }
    let mut peers = BTreeMap::new();
    for peer in request.peers {
        if membership
            .get_node(&peer.node_id)
            .map(|node| node.peer(leader).identity)
            != Some(peer)
            || peers.insert(peer.node_id, peer).is_some()
        {
            return Ok(rejected());
        }
    }
    // Only this epoch's own capability can carry proofs forward. One
    // inherited from an earlier epoch names identities of that epoch, never
    // a member of this one, and stays exactly as that epoch left it.
    let prior = state.dispatch_support(marker.epoch).cloned();
    if let Some(prior) = &prior {
        // Retain only proofs that still name an exact member of this epoch.
        for (&id, &peer) in &prior.peers {
            if membership
                .get_node(&id)
                .map(|node| node.peer(leader).identity)
                == Some(peer)
            {
                peers.insert(id, peer);
            }
        }
    }
    if membership.voter_ids().any(|id| !peers.contains_key(&id)) {
        return Ok(rejected());
    }
    let first = prior.map_or_else(|| LogPosition::from_log_id(&position), |prior| prior.first);
    let support = Supported { first, peers };
    if marker.epoch == canaveral_domain::INITIAL_EPOCH {
        state.vm_dispatch = Some(support);
    } else {
        state.recovery_dispatch.insert(marker.epoch, support);
    }
    save_control_state(tx, &state)?;
    Ok(Applied::Empty.into())
}

impl SqliteStore {
    /// Whether this installation has committed support for its current voters.
    pub async fn vm_dispatch_enabled(&self) -> StorageResult<bool> {
        let Some(lane) = self.replication.as_ref() else {
            return Ok(false);
        };
        lane.vm_dispatch_enabled().await
    }

    /// A leader can activate the lane after each exact voter negotiates support.
    /// A refusal leaves existing local VM placement and legacy traffic available.
    pub async fn enable_vm_dispatch(&self) -> StorageResult<bool> {
        let lane = self.replication.as_ref().ok_or(StoreError::Unavailable)?;
        if !self.protected_host_failover().await? {
            return Ok(false);
        }
        let _operation = lane
            .membership_operation
            .try_lock()
            .map_err(|_| StoreError::Unavailable)?;
        let (committed, effective) = lane
            .memberships(true)
            .await
            .map_err(|_| StoreError::Unavailable)?;
        if committed.log_id() != effective.log_id() || effective.get_joint_config().len() != 1 {
            return Ok(false);
        }
        if lane.vm_dispatch_enabled().await? {
            return Ok(true);
        }
        let voters = effective.voter_ids().collect::<Vec<_>>();
        lane.certify_dispatch_peers(&effective, &voters)
            .await
            .map_err(|_| StoreError::Unavailable)
    }
}

impl Replication {
    pub(super) async fn vm_dispatch_history(&self) -> io::Result<bool> {
        self.database
            .snapshot(|rows| Ok(rows.control_state()?.dispatch_history()))
            .await
            .map_err(raft::io_error)
    }

    pub(super) async fn vm_dispatch_enabled(&self) -> StorageResult<bool> {
        let local = self.local;
        self.database
            .run(move |handle| {
                let tx = handle.connection.transaction().map_err(sql_error)?;
                let state = control_state(&tx)?;
                let Some(membership): Option<Membership> = raft_state(&tx, raft::MEMBERSHIP)?
                else {
                    return Ok(false);
                };
                Ok(state
                    .dispatch_support(local.epoch)
                    .is_some_and(|support| support.certifies(local, &membership)))
            })
            .await
    }

    pub(super) async fn require_vm_dispatch(&self) -> io::Result<()> {
        self.vm_dispatch_enabled()
            .await
            .map_err(raft::io_error)?
            .then_some(())
            .ok_or_else(refused)
    }

    async fn certify_dispatch_peers(
        self: &Arc<Self>,
        membership: &Membership,
        nodes: &[Uuid],
    ) -> io::Result<bool> {
        let authority = self.command_authority().await?;
        if membership.log_id().map(Revision::from_log_id) != Some(authority.membership) {
            return Err(unavailable());
        }
        let peers = futures_util::future::try_join_all(nodes.iter().map(|id| async {
            let peer = membership
                .get_node(id)
                .ok_or_else(refused)?
                .peer(self.local);
            let supported = if peer.identity == self.local {
                self.options.transport.supports_vm_dispatch()
            } else {
                let peer = self.routed_peer(&peer);
                deadline(
                    self.clock(),
                    DIAL_TIMEOUT,
                    self.options.transport.open(&peer),
                )
                .await
                .is_ok_and(|channel| {
                    channel.peer == peer.identity && channel.send.supports_vm_dispatch()
                })
            };
            Ok::<_, io::Error>(supported.then_some(peer.identity))
        }))
        .await?;
        let Some(peers) = peers.into_iter().collect::<Option<Vec<_>>>() else {
            return Ok(false);
        };
        let entry = Prepared::VmDispatchSupport(Box::new(Certification { authority, peers }));
        let applied = self
            .submit_control(entry)
            .await
            .map_err(|_| unavailable())?;
        Ok(applied == Some(Applied::Empty.into()))
    }

    /// The caller owns the membership operation lock. Certify the prospective
    /// voters while they are still learners of the current committed roster.
    ///
    /// A recovery epoch inherits the installation's activation but no voter
    /// of its own: an inherited capability certifies only identities of the
    /// epoch that wrote it. Before its first membership entry, each current
    /// voter it has not certified negotiates support afresh, under this
    /// leadership and roster, and the epoch commits its own capability.
    pub(super) async fn certify_dispatch_promotions(
        self: &Arc<Self>,
        old: &Membership,
        proposed: &Voters,
    ) -> Result<(), MembershipError> {
        let local = self.local;
        let (history, support) = self
            .database
            .snapshot(move |rows| {
                let state = rows.control_state()?;
                Ok((
                    state.dispatch_history(),
                    state.dispatch_support(local.epoch).cloned(),
                ))
            })
            .await
            .map_err(|_| MembershipError::Unavailable)?;
        if !history {
            return Ok(());
        }
        let mut nodes: Vec<_> = if local.epoch == canaveral_domain::INITIAL_EPOCH {
            Vec::new()
        } else {
            old.voter_ids()
                .filter(|&id| {
                    support
                        .as_ref()
                        .is_none_or(|support| !support.certifies_member(local, old, id))
                })
                .collect()
        };
        nodes.extend(
            proposed
                .voter_ids()
                .filter(|id| !old.voter_ids().any(|voter| voter == *id)),
        );
        if nodes.is_empty() {
            return Ok(());
        }
        self.certify_dispatch_peers(old, &nodes)
            .await
            .map_err(|_| MembershipError::Unavailable)?
            .then_some(())
            .ok_or(MembershipError::PolicyRefused)
    }

    /// Called under the Raft submission lock. An activation in the suffix
    /// must apply before a membership entry can admit any uncertified voter.
    pub(super) async fn check_dispatch_voters(
        &self,
        proposed: Voters,
    ) -> Result<(), MembershipError> {
        let local = self.local;
        let supported = self.database.run(move |handle| {
            let db = &handle.connection;
            let state = control_state(db)?;
            if let Some(support) = state.dispatch_support(local.epoch) {
                return Ok(voters_certified(local, &proposed, support));
            }
            // An inherited capability certifies no voter of this epoch.
            if state.dispatch_history() {
                return Ok(false);
            }
            let after = raft::last_applied(db)?.map_or(Ok(-1), |id| sql_index(id.index))?;
            let mut query = db.prepare("SELECT entry FROM raft_log WHERE position > ?1 AND instr(entry, '\"vm_dispatch_support\":') > 0").map_err(sql_error)?;
            let mut matches = query.query([after]).map_err(sql_error)?;
            while let Some(row) = matches.next().map_err(sql_error)? {
                let entry: raft::Entry = decode(&row.get::<_, Vec<u8>>(0).map_err(sql_error)?)?;
                if matches!(entry.payload, Payload::Normal(Prepared::VmDispatchSupport(_))) {
                    return Ok(false);
                }
            }
            Ok(true)
        }).await.map_err(|_| MembershipError::Unavailable)?;
        supported
            .then_some(())
            .ok_or(MembershipError::PolicyRefused)
    }
}
