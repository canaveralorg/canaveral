//! The Raft admission and applied-trust boundaries for ordinary renewal.
use crate::{
    control_features::OrdinaryRenewal,
    control_membership::ControlRelayGate,
    control_proof::{ca_public_key, Checkpoint, Proof, Refusal, RETAINED_STEPS},
};
use canaveral_domain::persistence::{
    lab_loss_timing, lookup_protected_host_loss, loss_timing_profile, protected_host_loss_target,
    record_protected_host_loss, Reader, Transaction,
};
use canaveral_domain::{
    check_lease_renewal, Actor, Command, LeaseAdmission, LeasePosition, LeaseRenewal, Mutation,
    NodeActor, StorageResult, INITIAL_EPOCH, LEASE_DURATION_NS,
};
use canaveral_store::replication::{
    AssignedConfiguration, ConsensusGate, DurableChange, GateDecision, GateEntry, GateRequest,
    GateState, LeaderCommandPhase, LossAdmission, LossApplyEvidence, LossSubject, LossTiming,
    PeerIdentity, PromiseRequest, RenewalInstant,
};
use canaveral_store::StoreMarker;
use canaveral_supervisor::{
    renewal::{
        ConfigurationInput, Heartbeat, LeaseDuration, LogId, RenewalPolicy, Roster,
        VerifiedEnvelope,
    },
    BootClock, Outcome, RenewalAccess,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

pub struct ControlRenewalGate {
    feature: OrdinaryRenewal,
    epoch: AuthorityEpoch,
    clock: Option<BootClock>,
    seal_key: Option<Arc<rcgen::KeyPair>>,
    #[cfg(feature = "testing")]
    simulated_clock: Option<std::sync::Arc<dyn Fn() -> Option<RenewalInstant> + Send + Sync>>,
    #[cfg(feature = "testing")]
    defer_loss_confirmation: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl ControlRenewalGate {
    /// `epoch` must come from the local store marker the replica opened, never
    /// from a peer. The gate refuses authority in every other epoch.
    pub fn new(feature: OrdinaryRenewal, epoch: AuthorityEpoch) -> Self {
        Self {
            feature,
            epoch,
            clock: BootClock::open(),
            seal_key: None,
            #[cfg(feature = "testing")]
            simulated_clock: None,
            #[cfg(feature = "testing")]
            defer_loss_confirmation: None,
        }
    }

    #[cfg(feature = "testing")]
    pub fn with_simulated_clock(
        mut self,
        clock: impl Fn() -> Option<RenewalInstant> + Send + Sync + 'static,
    ) -> Self {
        self.simulated_clock = Some(std::sync::Arc::new(clock));
        self
    }

    #[cfg(feature = "testing")]
    pub fn with_deferred_loss_confirmation(
        mut self,
        deferred: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.defer_loss_confirmation = Some(deferred);
        self
    }

    pub fn with_seal_key(mut self, key: Arc<rcgen::KeyPair>) -> Self {
        self.seal_key = Some(key);
        self
    }

    fn admit_entries(&self, entries: &[GateEntry<'_>], local_term: Option<u64>) -> GateDecision {
        for entry in entries {
            let proposing = entry.index.is_none();
            if proposing
                && !cfg!(feature = "lab-raft-faults")
                && matches!(entry.command, Some(Command::V2(body)) if matches!(
                    body.mutation, Mutation::Initialise { lab_loss_timing: true, .. }
                ))
            {
                return GateDecision::Refuse;
            }
            if proposing
                && self.feature == OrdinaryRenewal::FixedEpoch
                && entry.voter_sets.is_some()
            {
                return GateDecision::Refuse;
            }
            if proposing && !self.feature.enabled() && entry.command.is_some_and(admission_command)
            {
                return GateDecision::Refuse;
            }
            if let Some(command) = entry.command.filter(|command| detector_command(command)) {
                let Command::V2(body) = command;
                if body.actor != Actor::Internal
                    || body
                        .operation
                        .as_ref()
                        .is_none_or(|operation| operation.id.is_nil())
                    || entry.leader_command.is_none()
                {
                    return GateDecision::Refuse;
                }
            }
            if let Some((actor, renewal, committing_term)) = entry.command.and_then(renewal_command)
            {
                if (proposing && !self.feature.enabled())
                    || actor != Actor::Internal
                    || entry.leader_command.is_none()
                    || !self.epoch.admits(renewal.execution.epoch)
                    || (proposing && local_term.is_some_and(|term| term != committing_term))
                    || entry
                        .position
                        .is_some_and(|position| position.term != committing_term)
                {
                    return GateDecision::Refuse;
                }
            }
        }
        GateDecision::Allow
    }

    /// Each durable write that names an identity must name this epoch.
    fn admit_change(&self, change: &DurableChange<'_>) -> GateDecision {
        let identity = match change {
            DurableChange::Vote { local, .. } | DurableChange::Append { local, .. } => Some(local),
            DurableChange::AppendAcknowledgement { leader, .. } => Some(leader),
            _ => None,
        };
        if identity.is_some_and(|identity| !self.epoch.admits(identity.epoch)) {
            return GateDecision::Refuse;
        }
        match change {
            DurableChange::Append { entries, .. } => self.admit_entries(entries, None),
            _ => GateDecision::Allow,
        }
    }
}

impl ConsensusGate for ControlRenewalGate {
    fn lease_aware_membership(&self) -> bool {
        self.feature == OrdinaryRenewal::LeaseAware
    }

    fn sign_membership_seal(&self, message: &[u8]) -> Option<Vec<u8>> {
        use rcgen::SigningKey;
        self.seal_key.as_ref()?.sign(message).ok()
    }

    fn check(&self, request: GateRequest<'_>) -> GateDecision {
        let (peer, entries, term) = match request {
            GateRequest::Campaign { local, .. } => (local, &[][..], None),
            GateRequest::Vote { candidate, .. } => (candidate, &[][..], None),
            GateRequest::Append {
                leader,
                entries,
                term,
                ..
            } => (leader, entries, Some(term)),
        };
        if !self.epoch.admits(peer.epoch) {
            return GateDecision::Refuse;
        }
        self.admit_entries(entries, term)
    }

    fn authorize(
        &self,
        change: &DurableChange<'_>,
        _: &mut GateState<'_>,
    ) -> io::Result<GateDecision> {
        Ok(self.admit_change(change))
    }

    fn allow_node_relay(&self, sender: PeerIdentity, actor: NodeActor, command: &Command) -> bool {
        self.epoch.admits(sender.epoch) && ControlRelayGate.allow_node_relay(sender, actor, command)
    }

    fn is_renewal(&self, command: &Command) -> bool {
        renewal_command(command).is_some()
    }

    fn requires_single_voter(&self, Command::V2(body): &Command) -> bool {
        matches!(
            body.mutation,
            Mutation::AdvanceClock { .. } | Mutation::RemotePlacement { .. }
        )
    }

    fn renewal_execution_key(&self, command: &Command) -> Option<uuid::Uuid> {
        renewal_command(command).map(|(_, renewal, _)| renewal.execution.execution_generation)
    }

    fn retired_renewal_execution_key(&self, Command::V2(body): &Command) -> Option<uuid::Uuid> {
        match body.mutation {
            Mutation::RetireProtectedExecution {
                execution_generation,
            } => Some(execution_generation),
            _ => None,
        }
    }

    fn requires_leader_proof(&self, command: &Command) -> bool {
        let Command::V2(body) = command;
        admission_command(command)
            || detector_command(command)
            || matches!(
                body.mutation,
                Mutation::RemotePlacement { .. }
                    | Mutation::CheckHostnameWrappingKey { .. }
                    | Mutation::UpdateHostnameAcmeAccount { .. }
                    | Mutation::BeginHostnameOrder { .. }
                    | Mutation::RefreshHostnameProof { .. }
            )
            || matches!(
                &body.mutation,
                Mutation::UpdateHostnameOrder { update, .. } if update.requires_local_order_leader()
            )
    }

    fn loss_subject(&self, Command::V2(body): &Command) -> Option<LossSubject> {
        let Mutation::DeclareProtectedHostLost { node, .. } = body.mutation else {
            return None;
        };
        Some(LossSubject {
            node_id: node.node_id,
            incarnation: node.incarnation,
        })
    }

    fn authorize_loss_append(
        &self,
        assigned: &AssignedConfiguration,
        _phase: LeaderCommandPhase,
        subject: LossSubject,
        command: &Command,
        _: &mut GateState<'_>,
    ) -> io::Result<GateDecision> {
        #[cfg(feature = "testing")]
        if matches!(_phase, LeaderCommandPhase::Confirmation { .. })
            && self
                .defer_loss_confirmation
                .as_ref()
                .is_some_and(|held| held.load(std::sync::atomic::Ordering::Acquire))
        {
            return Ok(GateDecision::Refuse);
        }
        // The store checks the exact predecessor, membership and admission
        // before this callback and writes the pin before crediting storage.
        Ok(
            if self.epoch.admits(assigned.epoch) && self.loss_subject(command) == Some(subject) {
                GateDecision::Allow
            } else {
                GateDecision::Refuse
            },
        )
    }

    fn loss_timing(
        &self,
        Command::V2(body): &Command,
        admission: &LeaseAdmission,
        rows: &dyn Reader,
    ) -> StorageResult<Option<LossTiming>> {
        let Mutation::DeclareProtectedHostLost {
            profile_version, ..
        } = body.mutation
        else {
            return Ok(None);
        };
        qualified_timing(
            rows,
            admission.execution.execution_generation,
            Some(profile_version),
        )
    }

    fn authorize_promise(
        &self,
        request: &PromiseRequest,
        _: u64,
        _: &GateState<'_>,
        rows: &dyn Reader,
    ) -> io::Result<Option<LossTiming>> {
        let Some(execution) = request.execution.filter(|execution| {
            self.lease_aware_membership() && self.epoch.admits(execution.epoch)
        }) else {
            return Ok(None);
        };
        // The reservation transaction checks bootstrap opt-in, exact ordinary
        // authority, scope, seals and local pins before reaching this hook.
        qualified_timing(rows, execution.execution_generation, None)
            .map_err(|_| io::Error::other("promise timing evidence unavailable"))
    }

    fn authorize_timed_loss(
        &self,
        _: &LossAdmission<'_>,
        command: &Command,
        rows: &dyn Reader,
    ) -> bool {
        self.feature.enabled() && matches!(protected_host_loss_target(rows, command), Ok(true))
    }

    fn validate_loss_target(
        &self,
        subject: LossSubject,
        command: &Command,
        rows: &dyn Reader,
    ) -> bool {
        self.loss_subject(command) == Some(subject)
            && matches!(protected_host_loss_target(rows, command), Ok(true))
    }

    fn apply_loss_command(
        &self,
        evidence: &LossApplyEvidence,
        command: &Command,
        transaction: &mut dyn Transaction,
    ) -> StorageResult<Option<canaveral_domain::Outcome>> {
        let position = evidence.confirmation.position;
        record_protected_host_loss(
            transaction,
            command,
            LeasePosition {
                term: position.term,
                index: position.index,
                leader: position.leader,
            },
        )
        .map(Some)
    }

    fn lookup_loss_outcome(
        &self,
        command: &Command,
        rows: &dyn Reader,
    ) -> StorageResult<Option<canaveral_domain::Outcome>> {
        lookup_protected_host_loss(rows, command)
    }

    fn renewal_clock(&self) -> Option<RenewalInstant> {
        #[cfg(feature = "testing")]
        if let Some(clock) = &self.simulated_clock {
            return clock();
        }
        let (origin, elapsed) = self.clock.as_ref()?.sample_non_decreasing()?;
        Some(RenewalInstant {
            origin,
            elapsed_nanos: elapsed.0,
        })
    }

    fn validate_renewal_signing(&self, command: &Command, reader: &dyn Reader) -> bool {
        self.feature.enabled()
            && matches!(renewal_command(command), Some((Actor::Internal, renewal, _))
                if self.epoch.admits(renewal.execution.epoch)
                    && matches!(check_lease_renewal(reader, renewal), Ok(Ok(()))))
    }
}

fn detector_command(Command::V2(body): &Command) -> bool {
    matches!(
        body.mutation,
        Mutation::ObserveProtectedHostSilence { .. }
            | Mutation::SetLossTimingProfile { .. }
            | Mutation::DeclareProtectedHostLost { .. }
    )
}

fn admission_command(Command::V2(body): &Command) -> bool {
    matches!(body.mutation, Mutation::AdmitProtectedExecution { .. })
}

fn renewal_command(Command::V2(body): &Command) -> Option<(Actor, &LeaseRenewal, u64)> {
    match &body.mutation {
        Mutation::RenewProtectedExecution {
            renewal,
            committing_term,
        } => Some((body.actor, renewal, *committing_term)),
        _ => None,
    }
}

/// The one epoch this process holds authority in (D122, D123).
///
/// It comes from local evidence only: the store marker the replica opened,
/// the applied roster that store reports, or a checkpoint this process
/// verified itself. An epoch named by a peer, a request or a relayed reply
/// never becomes one. Every check compares exactly, so authority from an older
/// or a newer epoch is refused in both directions. A process never moves to
/// another epoch: recovery publication starts the new epoch from a new store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AuthorityEpoch(u64);

impl AuthorityEpoch {
    /// The epoch of an installation that has never recovered.
    pub const BOOTSTRAP: Self = Self(INITIAL_EPOCH);

    /// Epoch zero is never valid.
    pub const fn new(epoch: u64) -> Option<Self> {
        if epoch == 0 {
            None
        } else {
            Some(Self(epoch))
        }
    }

    /// From the marker the local store was opened and checked against.
    pub const fn from_marker(marker: StoreMarker) -> Option<Self> {
        Self::new(marker.epoch)
    }

    /// From a locally applied checkpoint or the member's locally verified
    /// checkpoint chain. Never pass a checkpoint taken from a single reply.
    pub const fn of_verified_checkpoint(checkpoint: &Checkpoint) -> Option<Self> {
        Self::new(checkpoint.epoch)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    /// Exactly this epoch: an older or a newer one confers no authority.
    pub const fn admits(self, epoch: u64) -> bool {
        epoch == self.0
    }

    /// D122: an epochless offer belongs to epoch 1. It is admitted before any
    /// recovery and refused as an older epoch once epoch 2 or later started.
    pub const fn admits_offer(self, epoch: Option<u64>) -> bool {
        match epoch {
            Some(epoch) => self.admits(epoch),
            None => self.admits(INITIAL_EPOCH),
        }
    }
}

/// Project a checkpoint that [`AuthorityEpoch::of_verified_checkpoint`]
/// accepts as a source. Refuses joint rosters and every other epoch.
pub fn roster_from_verified_checkpoint(
    checkpoint: &Checkpoint,
    epoch: AuthorityEpoch,
) -> Option<Roster> {
    if checkpoint.voter_sets.len() != 1 {
        return None;
    }
    renewal_roster_from_verified_checkpoint(checkpoint, epoch)
}

fn qualified_timing(
    rows: &dyn Reader,
    execution: uuid::Uuid,
    version: Option<u64>,
) -> StorageResult<Option<LossTiming>> {
    let lab = lab_loss_timing(rows)?;
    Ok(loss_timing_profile(rows)?
        .filter(|profile| {
            version.is_none_or(|version| profile.version == version)
                && profile.provenance.qualifies(lab)
        })
        .and_then(|profile| profile.executions.get(&execution).copied())
        .map(|bounds| LossTiming {
            slow_host_ppm: bounds.slow_host_ppm,
            fast_controller_ppm: bounds.fast_controller_ppm,
            stop_host_ns: bounds.stop_host_ns,
            lost_host_ns: bounds.lost_host_ns,
            initiation_real_ns: bounds.initiation_real_ns,
            controller_error_ns: bounds.controller_error_ns,
            minimum_wait_ns: LEASE_DURATION_NS + 15_000_000_000,
        }))
}

/// Like [`roster_from_verified_checkpoint`], also for a joint roster.
pub fn renewal_roster_from_verified_checkpoint(
    checkpoint: &Checkpoint,
    epoch: AuthorityEpoch,
) -> Option<Roster> {
    renewal_roster_at_epoch(checkpoint, epoch.get())
}

/// Project an authenticated checkpoint against the installation's applied epoch.
pub fn renewal_roster_at_epoch(checkpoint: &Checkpoint, epoch: u64) -> Option<Roster> {
    if AuthorityEpoch::new(epoch).is_none_or(|epoch| !epoch.admits(checkpoint.epoch))
        || !matches!(checkpoint.voter_sets.as_slice(), [_] | [_, _])
        || checkpoint.voter_sets.iter().any(BTreeSet::is_empty)
    {
        return None;
    }
    let position = checkpoint.position;
    let keys = checkpoint
        .voter_sets
        .iter()
        .flatten()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|&id| {
            let key = ca_public_key(checkpoint.authorities.get(&id)?).ok()?;
            (key.len() == 65 && key.first() == Some(&4)).then_some((id, key))
        })
        .collect::<Option<_>>()?;
    Some(Roster {
        installation: checkpoint.installation_id,
        epoch: checkpoint.epoch,
        id: LogId {
            index: position.index,
            term: position.term,
            leader: position.leader,
        },
        voter_sets: checkpoint.voter_sets.clone(),
        keys,
    })
}

/// Projection from the provisioned, independently verified control chain.
/// The supervisor checks this against its durable first-placement pin.
#[derive(Clone)]
pub struct HostRenewalTrust {
    roster: Roster,
}

impl HostRenewalTrust {
    /// `epoch` is the host's own: the epoch of its locally verified chain.
    pub fn from_verified_checkpoint(
        checkpoint: &Checkpoint,
        epoch: AuthorityEpoch,
    ) -> Option<Self> {
        Some(Self {
            roster: renewal_roster_from_verified_checkpoint(checkpoint, epoch)?,
        })
    }

    pub fn epoch(&self) -> AuthorityEpoch {
        // The projection admitted only a valid, exactly matching epoch.
        AuthorityEpoch(self.roster.epoch)
    }

    pub fn configuration(&self) -> ConfigurationInput<'_> {
        let duration = LeaseDuration(LEASE_DURATION_NS);
        ConfigurationInput {
            roster: &self.roster,
            duration,
            authenticated_digest: self.roster.configuration_digest(duration),
        }
    }
}

/// A bounded suffix of committed checkpoints relayed by the enrolled host.
/// The supervisor checks signatures before consulting its own durable pin.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RosterHandoff {
    pub anchor: Checkpoint,
    pub steps: Vec<Proof>,
}

impl RosterHandoff {
    /// `epoch` is the verifier's own. The anchor and every step must carry it,
    /// so a handoff can never move a host across epochs.
    pub fn verify(&self, epoch: AuthorityEpoch) -> Result<VerifiedRosterHandoff, Refusal> {
        if self.steps.is_empty() || self.steps.len() > RETAINED_STEPS {
            return Err(Refusal::Invalid);
        }
        let project = |checkpoint| {
            HostRenewalTrust::from_verified_checkpoint(checkpoint, epoch).ok_or(Refusal::Invalid)
        };
        let mut previous = &self.anchor;
        let mut path = vec![project(previous)?];
        for proof in &self.steps {
            if proof.checkpoint.position.index <= previous.position.index {
                return Err(Refusal::Fork);
            }
            proof.verify(previous)?;
            previous = &proof.checkpoint;
            path.push(project(previous)?);
        }
        Ok(VerifiedRosterHandoff(path))
    }
}

pub struct VerifiedRosterHandoff(Vec<HostRenewalTrust>);

impl VerifiedRosterHandoff {
    /// The renewal policy pin carries no epoch, so the owner names its own.
    pub(crate) fn anchored_path(
        &self,
        pinned: Option<RenewalPolicy>,
        epoch: AuthorityEpoch,
    ) -> Result<&[HostRenewalTrust], Outcome> {
        if self.0.iter().any(|trust| trust.epoch() != epoch) {
            return Err(Outcome::WrongRenewalPolicy);
        }
        let index = self
            .0
            .iter()
            .position(|trust| {
                let config = trust.configuration();
                pinned == Some(config.roster.policy(config.duration))
            })
            .ok_or(Outcome::WrongRenewalPolicy)?;
        Ok(&self.0[index..])
    }
}

/// Requests the daemon can submit to an already admitted supervisor.
pub enum SupervisorHeartbeat {
    Record {
        retry: Option<u64>,
        reply: oneshot::Sender<Result<Heartbeat, Outcome>>,
    },
    Deliver(Box<VerifiedEnvelope>),
    Activate {
        handoff: Box<VerifiedRosterHandoff>,
        reply: oneshot::Sender<Result<(), Outcome>>,
    },
}

impl SupervisorHeartbeat {
    /// Run on the supervisor's owning thread with its short renewal-only loan.
    pub fn dispatch(self, client: &mut impl RenewalAccess) {
        match self {
            Self::Record { retry, reply } => {
                let _ = reply.send(client.record_request(retry));
            }
            Self::Deliver(envelope) => client.deliver(&envelope),
            Self::Activate { reply, .. } => {
                let _ = reply.send(Err(Outcome::WrongRenewalPolicy));
            }
        }
    }
}

/// The transport's side of a bounded supervisor mailbox. The placement
/// package owns the receiver and attaches the sender to its execution task.
pub struct HostHeartbeats(mpsc::Sender<SupervisorHeartbeat>);

impl HostHeartbeats {
    pub fn channel() -> (Self, mpsc::Receiver<SupervisorHeartbeat>) {
        let (sender, receiver) = mpsc::channel(1);
        (Self(sender), receiver)
    }

    pub async fn record_request(&self, retry: Option<u64>) -> Option<Result<Heartbeat, Outcome>> {
        let (reply, result) = oneshot::channel();
        self.0
            .send(SupervisorHeartbeat::Record { retry, reply })
            .await
            .ok()?;
        result.await.ok()
    }

    pub async fn deliver(&self, reply: VerifiedEnvelope) {
        let _ = self
            .0
            .send(SupervisorHeartbeat::Deliver(Box::new(reply)))
            .await;
    }

    /// `epoch` is the host's own, from its locally verified chain.
    pub async fn activate_roster(
        &self,
        handoff: &RosterHandoff,
        epoch: AuthorityEpoch,
    ) -> Option<Result<(), Outcome>> {
        let handoff = match handoff.verify(epoch) {
            Ok(handoff) => handoff,
            Err(_) => return Some(Err(Outcome::WrongRenewalPolicy)),
        };
        let (reply, result) = oneshot::channel();
        self.0
            .send(SupervisorHeartbeat::Activate {
                handoff: Box::new(handoff),
                reply,
            })
            .await
            .ok()?;
        result.await.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::persistence::{Record, RecordKey};
    use canaveral_domain::{
        ChangeRecord, Collection, CommandV2, Cursor, ExecutionLossBounds, LeaseBinding,
        LossTimingProfile, LossTimingProvenance, Object, ProtectedExecution, ProtectedHostLiveness,
    };
    use std::collections::BTreeSet;
    use uuid::Uuid;

    struct TimingRows {
        profile: LossTimingProfile,
        lab: bool,
    }

    impl Reader for TimingRows {
        fn get(&self, key: &RecordKey) -> StorageResult<Option<Record>> {
            Ok(match key {
                RecordKey::LossTimingProfile => {
                    Some(Record::LossTimingProfile(Box::new(self.profile.clone())))
                }
                RecordKey::LabLossTiming => self.lab.then_some(Record::LabLossTiming),
                _ => panic!("unexpected timing record"),
            })
        }

        fn has_active_protected_execution(&self, _: NodeActor) -> StorageResult<bool> {
            unreachable!()
        }

        fn ephemeral_assignment_ids(&self, _: Option<Uuid>, _: usize) -> StorageResult<Vec<Uuid>> {
            unreachable!()
        }

        fn objects(
            &self,
            _: Collection,
            _: Option<Uuid>,
            _: usize,
        ) -> StorageResult<Vec<(Object, Record)>> {
            unreachable!()
        }

        fn change_bounds(&self) -> StorageResult<(Cursor, Cursor)> {
            unreachable!()
        }

        fn change_rows(&self, _: Cursor, _: usize) -> StorageResult<Vec<ChangeRecord>> {
            unreachable!()
        }
    }

    #[test]
    fn loss_timing_gate_requires_committed_lab_mode_for_lab_bounds() {
        let node = NodeActor {
            node_id: Uuid::from_u128(31),
            incarnation: 1,
        };
        let execution = Uuid::from_u128(32);
        let position = LeasePosition {
            term: 1,
            index: 1,
            leader: Uuid::from_u128(33),
        };
        let admission = LeaseAdmission {
            execution: ProtectedExecution {
                installation_id: Uuid::from_u128(30),
                workload_id: Uuid::from_u128(34),
                node,
                generation: 1,
                execution_generation: execution,
                epoch: INITIAL_EPOCH,
                boot_origin: Uuid::from_u128(35),
                supervisor_origin: 1,
            },
            binding: LeaseBinding::Vm,
            permit_id: 1,
            admission: position,
            required_revocation: 1,
            roster: position,
            voter_keys_digest: [0; 32],
        };
        let command = Command::V2(CommandV2 {
            actor: Actor::Internal,
            at: 0,
            operation: None,
            if_match: None,
            mutation: Mutation::DeclareProtectedHostLost {
                node,
                execution,
                expected: ProtectedHostLiveness {
                    renewal_revision: 0,
                    silent_intervals: 3,
                },
                profile_version: 1,
                close_authority: false,
            },
        });
        let gate = ControlRenewalGate::new(OrdinaryRenewal::FixedEpoch, AuthorityEpoch::BOOTSTRAP);
        let mut rows = TimingRows {
            lab: false,
            profile: LossTimingProfile {
                mesh_drain: None,
                version: 1,
                provenance: LossTimingProvenance::MeasuredLab,
                evidence: "synthetic lab measurement".into(),
                executions: [(
                    execution,
                    ExecutionLossBounds {
                        slow_host_ppm: 1_000_000,
                        fast_controller_ppm: 1_000_000,
                        stop_host_ns: 1_000_000_000,
                        lost_host_ns: 0,
                        initiation_real_ns: 0,
                        controller_error_ns: 0,
                    },
                )]
                .into_iter()
                .collect(),
            },
        };
        assert_eq!(gate.loss_timing(&command, &admission, &rows).unwrap(), None);
        rows.lab = true;
        assert!(gate
            .loss_timing(&command, &admission, &rows)
            .unwrap()
            .is_some());
    }

    #[test]
    fn fixed_epoch_rejects_both_voter_changes_and_learner_only_entries() {
        let id = Uuid::from_u128(31);
        let other = Uuid::from_u128(32);
        let gate = ControlRenewalGate::new(OrdinaryRenewal::FixedEpoch, AuthorityEpoch::BOOTSTRAP);
        let ordinary =
            ControlRenewalGate::new(OrdinaryRenewal::Disabled, AuthorityEpoch::BOOTSTRAP);
        let peer = PeerIdentity {
            installation_id: Uuid::from_u128(30),
            node_id: id,
            incarnation: 1,
            epoch: INITIAL_EPOCH,
        };
        for sets in [
            vec![BTreeSet::from([id])],
            vec![BTreeSet::from([id]), BTreeSet::from([id, other])],
        ] {
            let entries = [GateEntry {
                index: None,
                position: None,
                command: None,
                voter_sets: Some(&sets),
                leader_command: None,
            }];
            let request = || GateRequest::Append {
                leader: peer,
                term: 1,
                committed_index: None,
                entries: &entries,
            };
            assert_eq!(ordinary.check(request()), GateDecision::Allow);
            assert_eq!(gate.check(request()), GateDecision::Refuse);
        }
        assert_eq!(
            gate.check(GateRequest::Campaign {
                local: peer,
                current_term: 1
            }),
            GateDecision::Allow
        );
        assert_eq!(
            gate.check(GateRequest::Campaign {
                local: PeerIdentity { epoch: 2, ..peer },
                current_term: 1
            }),
            GateDecision::Refuse
        );
    }

    #[test]
    fn proposal_switch_does_not_change_follower_admission() {
        use canaveral_store::replication::{LeaderCommandPhase, LogPosition};
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../core/domain/tests/command_v2.json"))
                .unwrap();
        let commands = fixture["commands"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .map(|wire| serde_json::from_value::<Command>(wire).unwrap())
            .filter(|command| admission_command(command) || renewal_command(command).is_some());
        let off = ControlRenewalGate::new(OrdinaryRenewal::Disabled, AuthorityEpoch::BOOTSTRAP);
        let on = ControlRenewalGate::new(OrdinaryRenewal::FixedEpoch, AuthorityEpoch::BOOTSTRAP);
        let id = Uuid::from_u128(1);
        let peer = PeerIdentity {
            installation_id: id,
            node_id: id,
            incarnation: 1,
            epoch: 1,
        };
        for command in commands {
            let check = |gate: &ControlRenewalGate, index: Option<u64>, term| {
                gate.check(GateRequest::Append {
                    leader: peer,
                    term,
                    committed_index: Some(2),
                    entries: &[GateEntry {
                        index,
                        position: index.map(|index| LogPosition {
                            index,
                            term,
                            leader: id,
                        }),
                        command: Some(&command),
                        voter_sets: None,
                        leader_command: Some(LeaderCommandPhase::Intent),
                    }],
                })
            };
            assert_eq!(check(&off, None, 1), GateDecision::Refuse);
            assert_eq!(check(&on, None, 1), GateDecision::Allow);
            assert_eq!(check(&off, Some(3), 1), GateDecision::Allow);
            assert_eq!(check(&on, Some(3), 1), GateDecision::Allow);
            if renewal_command(&command).is_some() {
                assert_eq!(check(&off, Some(3), 2), GateDecision::Refuse);
                assert_eq!(check(&on, None, 2), GateDecision::Refuse);
            }
        }
    }

    #[test]
    fn authority_epoch_is_exact_and_an_epochless_offer_is_epoch_one() {
        assert_eq!(AuthorityEpoch::new(0), None);
        assert_eq!(AuthorityEpoch::BOOTSTRAP.get(), INITIAL_EPOCH);
        let marker = |epoch| StoreMarker {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            epoch,
        };
        assert_eq!(AuthorityEpoch::from_marker(marker(0)), None);
        assert_eq!(
            AuthorityEpoch::from_marker(marker(1)),
            Some(AuthorityEpoch::BOOTSTRAP)
        );
        let recovered = AuthorityEpoch::from_marker(marker(2)).unwrap();
        for epoch in [AuthorityEpoch::BOOTSTRAP, recovered] {
            let (older, current, newer) = (epoch.get() - 1, epoch.get(), epoch.get() + 1);
            assert!(epoch.admits(current) && epoch.admits_offer(Some(current)));
            assert!(!epoch.admits(older) && !epoch.admits_offer(Some(older)));
            assert!(!epoch.admits(newer) && !epoch.admits_offer(Some(newer)));
        }
        // D122: an epochless offer joins a cluster that never recovered and
        // is refused as an older epoch once recovery started epoch 2.
        assert!(AuthorityEpoch::BOOTSTRAP.admits_offer(None));
        assert!(!recovered.admits_offer(None));
    }

    #[test]
    fn the_gate_refuses_every_crossing_between_epochs() {
        use canaveral_store::replication::{LeaderCommandPhase, LogPosition};
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../core/domain/tests/command_v2.json"))
                .unwrap();
        let renewal = fixture["commands"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .map(|wire| serde_json::from_value::<Command>(wire).unwrap())
            .find(|command| renewal_command(command).is_some())
            .unwrap();
        let renewal_at = |epoch| {
            let mut command = renewal.clone();
            let Command::V2(body) = &mut command;
            let Mutation::RenewProtectedExecution { renewal, .. } = &mut body.mutation else {
                unreachable!();
            };
            renewal.execution.epoch = epoch;
            command
        };
        let id = Uuid::from_u128(1);
        let identity = |epoch| PeerIdentity {
            installation_id: id,
            node_id: id,
            incarnation: 1,
            epoch,
        };
        let actor = NodeActor {
            node_id: id,
            incarnation: 1,
        };
        for local in [1, 2] {
            let gate = ControlRenewalGate::new(
                OrdinaryRenewal::FixedEpoch,
                AuthorityEpoch::new(local).unwrap(),
            );
            for epoch in [local - 1, local, local + 1] {
                let expected = if epoch == local {
                    GateDecision::Allow
                } else {
                    GateDecision::Refuse
                };
                let peer = identity(epoch);
                // Campaign, vote and append requests from a peer.
                assert_eq!(
                    gate.check(GateRequest::Campaign {
                        local: peer,
                        current_term: 1
                    }),
                    expected
                );
                assert_eq!(
                    gate.check(GateRequest::Vote {
                        candidate: peer,
                        term: 1,
                        pre_vote: false
                    }),
                    expected
                );
                // Durable votes, appends and acknowledgements name the store.
                for change in [
                    DurableChange::Vote {
                        local: peer,
                        candidate: id,
                        term: 1,
                        committed: false,
                        candidate_last: None,
                    },
                    DurableChange::Append {
                        local: peer,
                        previous: None,
                        entries: &[],
                    },
                    DurableChange::AppendAcknowledgement {
                        leader: peer,
                        term: 1,
                        through: None,
                    },
                ] {
                    assert_eq!(gate.admit_change(&change), expected);
                }
                // Relay from a node of another epoch is never forwarded.
                assert_eq!(
                    gate.allow_node_relay(peer, actor, &renewal),
                    epoch == local && ControlRelayGate.allow_node_relay(peer, actor, &renewal)
                );
                // A same-epoch leader cannot carry another epoch's renewal.
                let command = renewal_at(epoch);
                let entries = [GateEntry {
                    index: Some(3),
                    position: Some(LogPosition {
                        index: 3,
                        term: 1,
                        leader: id,
                    }),
                    command: Some(&command),
                    voter_sets: None,
                    leader_command: Some(LeaderCommandPhase::Intent),
                }];
                assert_eq!(
                    gate.check(GateRequest::Append {
                        leader: identity(local),
                        term: 1,
                        committed_index: Some(2),
                        entries: &entries,
                    }),
                    expected
                );
                assert_eq!(
                    gate.admit_change(&DurableChange::Append {
                        local: identity(local),
                        previous: None,
                        entries: &entries,
                    }),
                    expected
                );
            }
        }
    }

    #[tokio::test]
    async fn heartbeat_mailbox_passes_only_the_original_challenge_to_the_supervisor() {
        struct LocalSupervisor(Vec<Option<u64>>);
        impl RenewalAccess for LocalSupervisor {
            fn record_request(&mut self, challenge: Option<u64>) -> Result<Heartbeat, Outcome> {
                self.0.push(challenge);
                Err(Outcome::NoOutstandingRequest)
            }
            fn deliver(&mut self, _: &VerifiedEnvelope) {
                panic!("unexpected grant");
            }
        }
        let (transport, mut requests) = HostHeartbeats::channel();
        let run = async {
            assert!(matches!(
                transport.record_request(Some(71)).await,
                Some(Err(Outcome::NoOutstandingRequest))
            ));
            assert!(matches!(
                transport.record_request(None).await,
                Some(Err(Outcome::NoOutstandingRequest))
            ));
        };
        let supervisor = async {
            let mut supervisor = LocalSupervisor(vec![]);
            for _ in 0..2 {
                requests.recv().await.unwrap().dispatch(&mut supervisor);
            }
            supervisor.0
        };
        let ((), recorded) = tokio::join!(run, supervisor);
        assert_eq!(recorded, vec![Some(71), None]);
    }
}
