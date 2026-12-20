//! Versioned minority-continuation evidence shared by host and supervisor.
use crate::{
    renewal::{ConfigurationIdentity, Heartbeat, LeaseDuration, LogId, RenewalPolicy, Roster},
    Instant,
};
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

const CONTEXT: &[u8] = b"canaveral/continuation-promise/v1\0";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationProof {
    pub installation: Uuid,
    pub epoch: u64,
    pub policy: RenewalPolicy,
    /// Ordered like the voter lists in the authenticated roster.
    pub activations: Vec<LogId>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub heartbeat: Heartbeat,
    pub list: u8,
    pub activation: LogId,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "body", rename_all = "snake_case")]
pub enum Statement {
    Roster(ActivationProof),
    Reserved(Request),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Signed {
    pub issuer: Uuid,
    pub statement: Statement,
    pub signature: Vec<u8>,
}

impl Signed {
    pub fn signing_bytes(issuer: Uuid, statement: &Statement) -> serde_json::Result<Vec<u8>> {
        let canonical = serde_json::to_vec(&(issuer, statement))?;
        Ok([CONTEXT, canonical.as_slice()].concat())
    }

    fn verifies(&self, roster: &Roster) -> bool {
        roster.can_sign(self.issuer)
            && Self::signing_bytes(self.issuer, &self.statement).is_ok_and(|bytes| {
                UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &roster.keys[&self.issuer])
                    .verify(&bytes, &self.signature)
                    .is_ok()
            })
    }
}

/// A majority in each applied list attests its activation once. Hosts keep
/// these attestations so they can verify promises after losing a quorum.
pub struct VerifiedRoster<'a> {
    roster: &'a Roster,
    proof: &'a ActivationProof,
}

/// Authority for an outstanding heartbeat, after checking the voter signatures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Continuation {
    pub(crate) heartbeat: Heartbeat,
    pub(crate) trust: ConfigurationIdentity,
}

impl<'a> VerifiedRoster<'a> {
    pub fn verify(
        roster: &'a Roster,
        duration: LeaseDuration,
        attestations: &'a [Signed],
    ) -> Option<Self> {
        if !roster.valid() {
            return None;
        }
        if !matches!(roster.voter_sets.as_slice(), [stable] if stable.len() == 2)
            && roster.voter_sets.len() != 2
        {
            return None;
        }
        let proof = attestations.iter().find_map(|attestation| {
            let Statement::Roster(proof) = &attestation.statement else {
                return None;
            };
            (attestation.verifies(roster)
                && proof.installation == roster.installation
                && proof.epoch == roster.epoch
                && proof.policy == roster.policy(duration)
                && proof.activations.len() == roster.voter_sets.len()
                && proof.activations.iter().all(|activation| {
                    activation.index < roster.id.index || *activation == roster.id
                })
                && proof
                    .activations
                    .windows(2)
                    .all(|pair| pair[0].index < pair[1].index))
            .then_some(proof)
        })?;
        let signers: BTreeSet<_> = attestations
            .iter()
            .filter(|reply| {
                matches!(&reply.statement, Statement::Roster(signed) if signed == proof)
                    && reply.verifies(roster)
            })
            .map(|reply| reply.issuer)
            .collect();
        roster
            .voter_sets
            .iter()
            .all(|list| list.intersection(&signers).count() > list.len() / 2)
            .then_some(Self { roster, proof })
    }

    /// The caller retains the heartbeat recorded in its own running
    /// execution's journal. Every list uses that same execution and challenge.
    pub fn requests(&self, heartbeat: Heartbeat) -> Option<impl Iterator<Item = Request> + '_> {
        if heartbeat.policy != self.proof.policy
            || heartbeat.execution.target.installation != self.proof.installation
            || heartbeat.execution.placement.epoch != self.proof.epoch
            || heartbeat.request.origin.boot.is_nil()
            || heartbeat.request.challenge == 0
            || heartbeat.policy.duration.0 == 0
        {
            return None;
        }
        Some(
            self.proof
                .activations
                .iter()
                .enumerate()
                .map(move |(list, activation)| Request {
                    heartbeat,
                    list: list as u8,
                    activation: *activation,
                }),
        )
    }

    /// Independently verify the raw replies and compute the deadline from the
    /// original send. A stopped execution cannot use this evidence to start.
    pub fn deadline(
        &self,
        heartbeat: Heartbeat,
        boot: Uuid,
        now: Instant,
        replies: &[Signed],
    ) -> Option<Instant> {
        let sent = heartbeat.request.sent.0;
        let deadline = Instant(sent.checked_add(heartbeat.policy.duration.0)?);
        if boot != heartbeat.request.origin.boot || now.0 < sent || now.0 >= deadline.0 {
            return None;
        }
        self.continuation(heartbeat, replies).map(|_| deadline)
    }

    pub fn continuation(&self, heartbeat: Heartbeat, replies: &[Signed]) -> Option<Continuation> {
        let stable = self.roster.voter_sets.len() == 1;
        self.requests(heartbeat)?
            .all(|request| {
                let voters = &self.roster.voter_sets[usize::from(request.list)];
                let count = self.signers(request, replies).len();
                if stable {
                    count >= 1
                } else {
                    count > voters.len() / 2
                }
            })
            .then_some(Continuation {
                heartbeat,
                trust: self.roster.identity(heartbeat.policy.duration),
            })
    }

    /// The issuers whose verified reserved promises for `heartbeat` count in
    /// some list, for evidence only. Authority still comes from
    /// [`Self::continuation`], which needs the majorities this set may lack.
    pub fn issuers(&self, heartbeat: Heartbeat, replies: &[Signed]) -> BTreeSet<Uuid> {
        self.requests(heartbeat)
            .into_iter()
            .flatten()
            .flat_map(|request| self.signers(request, replies))
            .collect()
    }

    /// The distinct voters of the request's own list that signed exactly it.
    fn signers(&self, request: Request, replies: &[Signed]) -> BTreeSet<Uuid> {
        let voters = &self.roster.voter_sets[usize::from(request.list)];
        replies
            .iter()
            .filter(|reply| {
                reply.statement == Statement::Reserved(request)
                    && voters.contains(&reply.issuer)
                    && reply.verifies(self.roster)
            })
            .map(|reply| reply.issuer)
            .collect()
    }
}

#[cfg(test)]
mod tests;
