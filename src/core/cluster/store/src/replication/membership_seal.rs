//! Durable promise retirement and its certificate at an applied joint cut.
use super::{
    archive::verify_control_signature, control, promises, Configuration, MembershipError,
    PeerIdentity, PromiseScope, Replication, Revision, RPC_TIMEOUT,
};
use crate::{
    database::{raft_state, save_raft_state, sql_error},
    raft::{Entry, Membership, Payload, Vote, MEMBERSHIP, VOTE},
    Database,
};
use canaveral_domain::{StorageResult, StoreError};
use futures_util::{stream::FuturesUnordered, StreamExt};
use openraft::ReadPolicy;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, sync::Arc};
use uuid::Uuid;

const SEALED: &str = "sealed_promise_activation";
const CONTEXT: &[u8] = b"canaveral/membership-seal/1\0";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Cut {
    installation: Uuid,
    epoch: u64,
    pub(super) revision: Revision,
    retiring: PromiseScope,
    incoming: PromiseScope,
}

impl Cut {
    fn current(tx: &Connection, local: PeerIdentity) -> StorageResult<Option<Cut>> {
        let Some(membership) = raft_state::<Membership>(tx, MEMBERSHIP)? else {
            return Ok(None);
        };
        let state = control::control_state(tx)?;
        let configuration = control::trust_configuration(local, &membership, &state);
        Ok(Self::at(local, &membership, &configuration, &state))
    }

    fn at(
        local: PeerIdentity,
        membership: &Membership,
        configuration: &Configuration,
        state: &control::ControlState,
    ) -> Option<Self> {
        let [retiring, incoming] = promises::scopes(membership, state, configuration)?
            .try_into()
            .ok()?;
        Some(Self {
            installation: local.installation_id,
            epoch: local.epoch,
            revision: configuration.revision?,
            retiring,
            incoming,
        })
    }

    pub(super) fn message(&self) -> StorageResult<Vec<u8>> {
        // Keep the term out of the signed cut so a successor can reuse its
        // signature. The durable seal and `refuses` close the scope in every term.
        let mut bytes = CONTEXT.to_vec();
        serde_json::to_writer(&mut bytes, self).map_err(|_| StoreError::Corrupt)?;
        Ok(bytes)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SealCertificate {
    cut: Cut,
    term: u64,
    signatures: BTreeMap<Uuid, Vec<u8>>,
}

impl SealCertificate {
    pub(super) fn term(&self) -> u64 {
        self.term
    }

    fn valid(&self, membership: &Membership) -> StorageResult<bool> {
        let voters = self.cut.retiring.voters();
        if self.signatures.len() <= voters.len() / 2 || self.signatures.len() > voters.len() {
            return Ok(false);
        }
        let bytes = self.cut.message()?;
        Ok(self.signatures.iter().all(|(id, signature)| {
            voters.iter().any(|voter| voter.node_id == *id)
                && membership
                    .get_node(id)
                    .and_then(|member| member.ca.as_ref())
                    .is_some_and(|authority| verify_control_signature(authority, &bytes, signature))
        }))
    }
}

/// The latest local seal fences every earlier activation. Configuration
/// indices are monotone within an epoch, including across snapshot installs.
pub(super) fn refuses(tx: &Connection, scope: &PromiseScope) -> StorageResult<bool> {
    let Some(cut) = raft_state::<Cut>(tx, SEALED)? else {
        return Ok(false);
    };
    let PromiseScope::Activation {
        activation: sealed, ..
    } = cut.retiring
    else {
        return Err(StoreError::Corrupt);
    };
    Ok(match scope {
        PromiseScope::Legacy(_) => true,
        PromiseScope::Activation { activation, .. } => activation.index <= sealed.index,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Admission {
    Allowed,
    Refused,
    Hold,
}

fn log_hold(target: super::LossSubject) {
    tracing::debug!(target_host = %target.node_id, incarnation = target.incarnation,
        "membership change awaits durable promise drain");
}

fn refused(held: Option<super::LossSubject>) -> Admission {
    if let Some(target) = held {
        log_hold(target);
        Admission::Hold
    } else {
        Admission::Refused
    }
}

pub(crate) fn admits(
    db: &Database,
    tx: &Connection,
    entries: &[Entry],
) -> StorageResult<Admission> {
    let opted_in = db
        .gate()
        .is_some_and(|(_, gate)| gate.lease_aware_membership());
    for entry in entries {
        let (proposed, effect) = match &entry.payload {
            Payload::Membership(proposed) => (proposed, None),
            Payload::Control(proposed, effect) => (proposed, Some(effect)),
            _ => continue,
        };
        let state = control::control_state(tx)?;
        let current = raft_state::<Membership>(tx, MEMBERSHIP)?;
        // A restart can change the local opt-in while a host still relies on
        // a promise. Only a durable drain can remove that obligation.
        let held = promises::activation_hold(tx)?;
        let sealed_change = opted_in || state.seal_required || held.is_some();
        if effect.is_none()
            && (held.is_some() || (sealed_change && current.as_ref().is_some_and(control::trusted)))
        {
            return Ok(refused(held));
        }
        let Some(effect) = effect else { continue };
        let reduces_joint = matches!(proposed.get_joint_config().as_slice(), [_])
            && current
                .as_ref()
                .is_some_and(|membership| membership.get_joint_config().len() == 2);
        if sealed_change
            && ((effect.step == super::MembershipStep::Joint && !effect.seal_required)
                || (reduces_joint && effect.step != super::MembershipStep::Final))
        {
            return Ok(refused(held));
        }
        let Some(seal) = &effect.lease_seal else {
            if effect.step == super::MembershipStep::Final && sealed_change {
                return Ok(refused(held));
            }
            continue;
        };
        let local = PeerIdentity::from_marker(db.marker(), 1);
        if effect.step != super::MembershipStep::Final
            || seal.cut.revision != effect.previous
            || seal.term != entry.log_id.committed_leader_id().term
            || Cut::current(tx, local)?.as_ref() != Some(&seal.cut)
        {
            return Ok(Admission::Refused);
        }
        let membership = current.ok_or(StoreError::Corrupt)?;
        if !seal.valid(&membership)? {
            return Ok(Admission::Refused);
        }
    }
    Ok(Admission::Allowed)
}

pub(super) fn required_applied(entry: &Entry) -> Option<Revision> {
    match &entry.payload {
        Payload::Control(_, effect) if effect.lease_seal.is_some() => Some(effect.previous),
        _ => None,
    }
}

impl Replication {
    /// Acknowledge only from the same SQLite transaction that checks the
    /// exact retiring scope and closes it to future local promises.
    pub(super) async fn seal_local(
        &self,
        leader: PeerIdentity,
        term: u64,
        cut: Cut,
    ) -> io::Result<Option<Vec<u8>>> {
        let local = self.local;
        let gate = self.options.gate.clone();
        let database = self.database.clone();
        self.database
            .run(move |handle| {
                promises::refresh(&mut handle.connection, &database, gate.as_ref())?;
                let tx = handle.connection.transaction().map_err(sql_error)?;
                let vote = raft_state::<Vote>(&tx, VOTE)?;
                if !gate.lease_aware_membership()
                    || !cut.retiring.voters().contains(&local)
                    || !vote.is_some_and(|vote| {
                        vote.is_committed()
                            && vote.leader_id().term == term
                            && vote.leader_id().node_id == leader.node_id
                    })
                    || Cut::current(&tx, local)?.as_ref() != Some(&cut)
                {
                    return Ok(None);
                }
                if let Some(target) = promises::scope_hold(&tx, &cut.retiring)? {
                    log_hold(target);
                    return Ok(None);
                }
                if refuses(&tx, &cut.retiring)?
                    && raft_state::<Cut>(&tx, SEALED)?.as_ref() != Some(&cut)
                {
                    return Ok(None);
                }
                let Some(signature) = gate.sign_membership_seal(&cut.message()?) else {
                    return Ok(None);
                };
                save_raft_state(&tx, SEALED, &cut)?;
                tx.commit().map_err(sql_error)?;
                Ok(Some(signature))
            })
            .await
            .map_err(crate::raft::io_error)
    }

    pub(super) async fn collect_membership_seal(
        self: &Arc<Self>,
        joint: &Membership,
    ) -> Result<SealCertificate, MembershipError> {
        use super::{
            unavailable,
            wire::{Request, Response},
        };
        let local = self.local;
        let revision = joint
            .log_id()
            .map(Revision::from_log_id)
            .ok_or(MembershipError::Unavailable)?;
        let cut = self
            .database
            .run(move |handle| Cut::current(&handle.connection, local))
            .await
            .map_err(|_| MembershipError::Unavailable)?
            .filter(|cut| cut.revision == revision)
            .ok_or(MembershipError::InProgress)?;
        let certificate = super::transport::deadline(self.clock(), RPC_TIMEOUT, async {
            let node = self.node()?;
            let (boundary, _) = node
                .get_read_log_id(ReadPolicy::ReadIndex)
                .await
                .map_err(|_| unavailable())?;
            node.wait(None)
                .applied_index_at_least(Some(boundary.index()), "membership seal boundary")
                .await
                .map_err(|_| unavailable())?;
            let term = boundary.log_id().committed_leader_id().term;
            if boundary.log_id().committed_leader_id().node_id != local.node_id {
                return Err(unavailable());
            }
            let mut proof = SealCertificate {
                cut: cut.clone(),
                term,
                signatures: BTreeMap::new(),
            };
            let mut pending = FuturesUnordered::new();
            for &voter in cut.retiring.voters() {
                let peer = joint
                    .get_node(&voter.node_id)
                    .ok_or_else(unavailable)?
                    .peer(local);
                let peer = self.routed_peer(&peer);
                let cut = cut.clone();
                pending.push(async move {
                    let signature = if voter == local {
                        let _guard = self.authority.lock().await;
                        self.seal_local(local, term, cut).await.ok().flatten()
                    } else {
                        match self
                            .rpc(
                                &peer,
                                Request::SealMembership {
                                    term,
                                    cut: Box::new(cut),
                                },
                                RPC_TIMEOUT,
                            )
                            .await
                        {
                            Ok(Response::MembershipSeal(signature)) => Some(signature),
                            _ => None,
                        }
                    };
                    (voter.node_id, signature)
                });
            }
            let bytes = proof.cut.message().map_err(crate::raft::io_error)?;
            while let Some((id, signature)) = pending.next().await {
                if let Some(signature) = signature {
                    if joint
                        .get_node(&id)
                        .and_then(|member| member.ca.as_ref())
                        .is_some_and(|ca| verify_control_signature(ca, &bytes, &signature))
                    {
                        proof.signatures.insert(id, signature);
                        if proof.signatures.len() > cut.retiring.voters().len() / 2 {
                            return Ok(Some(proof));
                        }
                    }
                }
            }
            Ok(None)
        })
        .await
        .map_err(|_| MembershipError::Unavailable)?;
        certificate.ok_or(MembershipError::InProgress)
    }
}
