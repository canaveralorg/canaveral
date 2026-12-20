use super::*;
use canaveral_domain::{
    LeaseAdmission, LeasePosition, LeaseRenewal, ProtectedExecution, LEASE_DURATION_NS,
};
use canaveral_store::{
    replication::{
        Configuration, LeaderCommandAuthority, LeaderCommandError, MembershipView,
        RenewalCommitEvidence, RenewalError, Revision,
    },
    SqliteStore,
};
use canaveral_supervisor::{
    renewal::{
        Execution, Heartbeat, LeaseDuration, LogId, Message, RenewalGrant, RenewalPolicy, Roster,
        HEARTBEAT_INTERVAL,
    },
    ClockOrigin, Instant as LeaseInstant, Placement, Request as LeaseRequest,
    Target as LeaseTarget,
};
use canaverald::{
    control_features::OrdinaryRenewal,
    control_proof::CheckpointEvidence,
    control_renewal::{
        renewal_roster_from_verified_checkpoint, roster_from_verified_checkpoint, AuthorityEpoch,
    },
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Refused {
    Disabled,
    InvalidRequest,
    WrongNode,
    UnsupportedEpoch,
    OldEpoch,
    NotAdmitted,
    RequestConflict,
    AlreadyRecorded,
    RequestExpired,
    ReceiptQuotaExceeded,
    NotLeader,
    RenewalMembershipChanged,
    ClockUnavailable,
    Busy,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum StartupRefusal {
    RequiresStableVoter,
    RosterUnsettled,
    MembershipChanged,
    ClockUnavailable,
}

impl StartupRefusal {
    pub(super) fn condition(&self) -> &'static str {
        match self {
            Self::RequiresStableVoter => "ordinary_renewal_requires_stable_voter",
            Self::RosterUnsettled => "ordinary_renewal_roster_unsettled",
            Self::MembershipChanged => "ordinary_renewal_membership_changed",
            Self::ClockUnavailable => "ordinary_renewal_clock_unavailable",
        }
    }
}

fn stable_voters(
    view: &MembershipView,
    local: Uuid,
    epoch: AuthorityEpoch,
) -> Result<Revision, StartupRefusal> {
    if !epoch.admits(view.epoch)
        || !matches!(&view.committed.voter_sets[..], [voters] if voters.contains(&local))
        || !view.committed.learners.is_empty()
    {
        return Err(StartupRefusal::RequiresStableVoter);
    }
    if view.pending.is_some() || view.pending_intent.is_some() || view.committed != view.effective {
        return Err(StartupRefusal::RosterUnsettled);
    }
    view.committed
        .revision
        .ok_or(StartupRefusal::RosterUnsettled)
}

#[test]
fn ordinary_renewal_refuses_unsupported_rosters_and_latches_membership_changes() {
    use std::collections::{BTreeMap, BTreeSet};

    let local = Uuid::from_u128(1);
    let other = Uuid::from_u128(2);
    let revision = Revision {
        term: 1,
        index: 1,
        leader: local,
    };
    let roster = Configuration {
        revision: Some(revision),
        voter_sets: vec![BTreeSet::from([local])],
        learners: BTreeMap::new(),
        peers: BTreeMap::new(),
        leaf_pins: BTreeMap::new(),
        alternate_leaf_pins: BTreeMap::new(),
        endpoints: BTreeMap::new(),
        api_endpoints: BTreeMap::new(),
    };
    let original = MembershipView {
        epoch: AuthorityEpoch::BOOTSTRAP.get(),
        committed: roster.clone(),
        effective: roster.clone(),
        progress: BTreeMap::new(),
        pending: None,
        pending_intent: None,
        checkpoint_blocker: None,
    };
    assert_eq!(
        stable_voters(&original, local, AuthorityEpoch::BOOTSTRAP),
        Ok(revision)
    );
    assert_eq!(
        stable_voters(&original, other, AuthorityEpoch::BOOTSTRAP),
        Err(StartupRefusal::RequiresStableVoter)
    );
    let mut joint = original.clone();
    joint
        .committed
        .voter_sets
        .push(BTreeSet::from([local, other]));
    joint.effective = joint.committed.clone();
    assert_eq!(
        stable_voters(&joint, local, AuthorityEpoch::BOOTSTRAP),
        Err(StartupRefusal::RequiresStableVoter)
    );
    let mut combined = original.clone();
    combined.committed.voter_sets[0].insert(other);
    combined.effective = combined.committed.clone();
    assert_eq!(
        stable_voters(&combined, local, AuthorityEpoch::BOOTSTRAP),
        Ok(revision)
    );
    let mut unsettled = original.clone();
    unsettled.effective = combined.effective;
    assert_eq!(
        stable_voters(&unsettled, local, AuthorityEpoch::BOOTSTRAP),
        Err(StartupRefusal::RosterUnsettled)
    );
    let mut learner = original.clone();
    learner.committed.learners.insert(
        other,
        canaveral_store::replication::Peer {
            identity: canaveral_store::replication::PeerIdentity {
                installation_id: other,
                node_id: other,
                epoch: 1,
                incarnation: 1,
            },
            addresses: Vec::new(),
        },
    );
    learner.effective = learner.committed.clone();
    assert_eq!(
        stable_voters(&learner, local, AuthorityEpoch::BOOTSTRAP),
        Err(StartupRefusal::RequiresStableVoter)
    );

    let fixed = FixedRoster::new(roster);
    assert_eq!(
        fixed.check(&original, local, AuthorityEpoch::BOOTSTRAP),
        Ok(())
    );
    assert_eq!(fixed.check_revision(revision), Ok(()));
    let moved = FixedRoster::new(fixed.configuration.clone());
    assert_eq!(
        moved.check_revision(Revision {
            index: 2,
            ..revision
        }),
        Err(Refused::RenewalMembershipChanged)
    );
    // The change latches: the original revision is refused afterwards too.
    assert_eq!(
        moved.check_revision(revision),
        Err(Refused::RenewalMembershipChanged)
    );
    let with_learner = FixedRoster::new(fixed.configuration.clone());
    assert_eq!(
        with_learner.check(&learner, local, AuthorityEpoch::BOOTSTRAP),
        Err(Refused::RenewalMembershipChanged)
    );
    assert_eq!(
        fixed.check(&unsettled, local, AuthorityEpoch::BOOTSTRAP),
        Err(Refused::RenewalMembershipChanged)
    );
    assert_eq!(
        fixed.check(&original, local, AuthorityEpoch::BOOTSTRAP),
        Err(Refused::RenewalMembershipChanged)
    );
}

/// The authenticated local marker of the store the lane serves.
fn marker_epoch(store: &SqliteStore) -> Result<AuthorityEpoch, StartupRefusal> {
    AuthorityEpoch::from_marker(store.marker()).ok_or(StartupRefusal::RosterUnsettled)
}

struct FixedRoster {
    configuration: Configuration,
    digest: Option<[u8; 32]>,
    changed: std::sync::atomic::AtomicBool,
}

impl FixedRoster {
    fn new(configuration: Configuration) -> Self {
        Self {
            configuration,
            digest: None,
            changed: Default::default(),
        }
    }

    fn mark_changed(&self) -> Refused {
        use std::sync::atomic::Ordering;
        if !self.changed.swap(true, Ordering::AcqRel) {
            tracing::warn!(
                condition = "ordinary_renewal_membership_changed",
                "fixed renewal roster no longer agrees with control membership"
            );
        }
        Refused::RenewalMembershipChanged
    }

    fn unchanged(&self) -> Result<(), Refused> {
        if self.changed.load(std::sync::atomic::Ordering::Acquire) {
            Err(Refused::RenewalMembershipChanged)
        } else {
            Ok(())
        }
    }

    fn check(
        &self,
        view: &MembershipView,
        local: Uuid,
        epoch: AuthorityEpoch,
    ) -> Result<(), Refused> {
        if stable_voters(view, local, epoch).is_err() || view.committed != self.configuration {
            return Err(self.mark_changed());
        }
        self.unchanged()
    }

    /// A renewal committed under another membership revision latches the
    /// change, like a changed roster.
    fn check_revision(&self, membership: Revision) -> Result<(), Refused> {
        if self.configuration.revision != Some(membership) {
            return Err(self.mark_changed());
        }
        self.unchanged()
    }
}

pub(super) struct Lane {
    fixed_roster: Option<FixedRoster>,
    /// Pinned from the store marker at startup. Without a pin each call
    /// reads the marker of the store it is given.
    epoch: Option<AuthorityEpoch>,
    feature: OrdinaryRenewal,
    capacity: Arc<tokio::sync::Semaphore>,
    serial: Arc<tokio::sync::Mutex<Option<Revision>>>,
    clock: Option<canaveral_supervisor::BootClock>,
    #[cfg(test)]
    progress_budget: Duration,
    #[cfg(test)]
    pub(super) test_clock: Option<Arc<dyn Fn() -> (Uuid, LeaseInstant) + Send + Sync>>,
    #[cfg(test)]
    pub(super) before_write: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) next_rejected_receipt: std::sync::Mutex<Option<tokio::time::Instant>>,
    #[cfg(test)]
    pub(super) last_heartbeat_receipt: std::sync::Mutex<Option<serde_json::Value>>,
    #[cfg(test)]
    pub(super) signing_calls: std::sync::atomic::AtomicU64,
}

impl Lane {
    const PROGRESS_BUDGET: Duration = Duration::from_millis(20);

    // FIFO and election fixtures share a busy runtime. Allow scheduling
    // jitter there while still requiring real boot-clock progress.
    #[cfg(test)]
    pub(super) fn for_integration_test(feature: OrdinaryRenewal) -> Self {
        Self {
            progress_budget: Duration::from_millis(250),
            ..Self::new(feature)
        }
    }

    pub(super) fn new(feature: OrdinaryRenewal) -> Self {
        Self {
            fixed_roster: None,
            epoch: None,
            feature,
            capacity: Arc::new(tokio::sync::Semaphore::new(64)),
            serial: Arc::new(tokio::sync::Mutex::new(None)),
            clock: feature
                .enabled()
                .then(canaveral_supervisor::BootClock::open)
                .flatten(),
            #[cfg(test)]
            progress_budget: Self::PROGRESS_BUDGET,
            #[cfg(test)]
            test_clock: None,
            #[cfg(test)]
            before_write: None,
            next_rejected_receipt: Default::default(),
            #[cfg(test)]
            last_heartbeat_receipt: Default::default(),
            #[cfg(test)]
            signing_calls: Default::default(),
        }
    }

    pub(super) fn for_joining_replica(feature: OrdinaryRenewal) -> Result<Self, StartupRefusal> {
        if feature == OrdinaryRenewal::FixedEpoch {
            return Err(StartupRefusal::RequiresStableVoter);
        }
        let lane = Self::new(feature);
        lane.sample()
            .map_err(|_| StartupRefusal::ClockUnavailable)?;
        Ok(lane)
    }

    pub(super) async fn for_applied_roster(
        store: &SqliteStore,
        feature: OrdinaryRenewal,
    ) -> Result<Self, StartupRefusal> {
        if feature == OrdinaryRenewal::FixedEpoch {
            return Self::for_fixed_roster(store).await;
        }
        let epoch = marker_epoch(store)?;
        let view = store
            .view()
            .await
            .map_err(|_| StartupRefusal::RosterUnsettled)?;
        if !epoch.admits(view.epoch) || view.committed != view.effective {
            return Err(StartupRefusal::RosterUnsettled);
        }
        let revision = view
            .committed
            .revision
            .ok_or(StartupRefusal::RosterUnsettled)?;
        let checkpoint = CheckpointEvidence::committed_trust_evidence(store, revision.into())
            .await
            .map_err(|_| StartupRefusal::RosterUnsettled)?
            .ok_or(StartupRefusal::RosterUnsettled)?;
        let roster = renewal_roster_from_verified_checkpoint(&checkpoint, epoch)
            .ok_or(StartupRefusal::RosterUnsettled)?;
        if roster.voter_sets != view.committed.voter_sets
            || !checkpoint
                .authorities
                .contains_key(&store.identity().node_id)
        {
            return Err(StartupRefusal::RequiresStableVoter);
        }
        let mut lane = Self::new(feature);
        if lane.sample().is_err() {
            return Err(StartupRefusal::ClockUnavailable);
        }
        lane.epoch = Some(epoch);
        store
            .pin_renewal_roster(revision)
            .await
            .map_err(|error| match error {
                RenewalError::RenewalMembershipChanged => StartupRefusal::MembershipChanged,
                _ => StartupRefusal::RosterUnsettled,
            })?;
        lane.serial = Arc::new(tokio::sync::Mutex::new(Some(revision)));
        Ok(lane)
    }

    pub(super) async fn for_fixed_roster(store: &SqliteStore) -> Result<Self, StartupRefusal> {
        let epoch = marker_epoch(store)?;
        let view = store
            .view()
            .await
            .map_err(|_| StartupRefusal::RosterUnsettled)?;
        let revision = stable_voters(&view, store.identity().node_id, epoch)?;
        let checkpoint = CheckpointEvidence::committed_trust_evidence(store, revision.into())
            .await
            .map_err(|_| StartupRefusal::RosterUnsettled)?
            .ok_or(StartupRefusal::RosterUnsettled)?;
        let roster = roster_from_verified_checkpoint(&checkpoint, epoch)
            .ok_or(StartupRefusal::RosterUnsettled)?;
        if checkpoint.voter_sets != view.committed.voter_sets
            || roster.id.index != revision.index
            || roster.id.term != revision.term
            || roster.id.leader != revision.leader
        {
            return Err(StartupRefusal::RosterUnsettled);
        }
        let mut fixed = FixedRoster::new(view.committed);
        fixed.digest = Some(roster.configuration_digest(LeaseDuration(LEASE_DURATION_NS)));
        Self::pin(store, fixed, revision, epoch).await
    }

    async fn pin(
        store: &SqliteStore,
        fixed: FixedRoster,
        revision: Revision,
        epoch: AuthorityEpoch,
    ) -> Result<Self, StartupRefusal> {
        let mut lane = Self::new(OrdinaryRenewal::FixedEpoch);
        lane.epoch = Some(epoch);
        lane.sample()
            .map_err(|_| StartupRefusal::ClockUnavailable)?;
        store
            .pin_renewal_roster(revision)
            .await
            .map_err(|error| match error {
                RenewalError::RenewalMembershipChanged => StartupRefusal::MembershipChanged,
                _ => StartupRefusal::RosterUnsettled,
            })?;
        lane.serial = Arc::new(tokio::sync::Mutex::new(Some(revision)));
        lane.fixed_roster = Some(fixed);
        Ok(lane)
    }

    /// Match the checkpoint used for admission to the pinned voter keys.
    pub(super) fn permits_placement(&self, roster: &Roster, binding: LeaseBinding) -> bool {
        if self.feature == OrdinaryRenewal::LeaseAware {
            return roster.voter_sets.len() == 1
                && (roster.keys.len() == 1 || binding == LeaseBinding::Vm);
        }
        if let Some(fixed) = &self.fixed_roster {
            return fixed.unchanged().is_ok()
                && (roster.keys.len() == 1 || binding == LeaseBinding::Vm)
                && fixed.digest
                    == Some(roster.configuration_digest(LeaseDuration(LEASE_DURATION_NS)));
        }
        roster.keys.len() == 1
    }

    /// The exact epoch every renewal, placement and stop on this lane must
    /// carry: the store's marker, which must still be the one pinned at
    /// startup. A lane never follows its store into another epoch.
    pub(super) fn authority_epoch(&self, store: &SqliteStore) -> Result<AuthorityEpoch, Refused> {
        let epoch = AuthorityEpoch::from_marker(store.marker()).ok_or(Refused::Unavailable)?;
        if self.epoch.is_some_and(|pinned| pinned != epoch) {
            return Err(Refused::RenewalMembershipChanged);
        }
        Ok(epoch)
    }

    /// Returns the lane's authority epoch once membership still agrees.
    pub(super) async fn check_membership(
        &self,
        store: &SqliteStore,
    ) -> Result<AuthorityEpoch, Refused> {
        let epoch = self.authority_epoch(store)?;
        if self.feature == OrdinaryRenewal::LeaseAware {
            let view = store.view().await.map_err(|_| Refused::Unavailable)?;
            if !epoch.admits(view.epoch) || view.committed != view.effective {
                return Err(Refused::RenewalMembershipChanged);
            }
        }
        let Some(fixed) = &self.fixed_roster else {
            return Ok(epoch);
        };
        fixed.unchanged()?;
        let view = store.view().await.map_err(|_| Refused::Unavailable)?;
        fixed.check(&view, store.identity().node_id, epoch)?;
        Ok(epoch)
    }

    pub(super) fn check_position(&self, membership: Revision) -> Result<(), Refused> {
        match &self.fixed_roster {
            Some(fixed) => fixed.check_revision(membership),
            None => Ok(()),
        }
    }

    fn sample(&self) -> Result<(Uuid, LeaseInstant), Refused> {
        #[cfg(test)]
        if let Some(sample) = &self.test_clock {
            return Ok(sample());
        }
        self.clock
            .as_ref()
            .and_then(canaveral_supervisor::BootClock::sample_non_decreasing)
            .ok_or(Refused::ClockUnavailable)
    }

    async fn clock_progress(&self) -> Result<(Uuid, LeaseInstant), Refused> {
        let before = self.sample()?;
        #[cfg(not(test))]
        let budget = Self::PROGRESS_BUDGET;
        #[cfg(test)]
        let budget = self.progress_budget;
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            tokio::time::sleep_until(
                (tokio::time::Instant::now() + Duration::from_millis(1)).min(deadline),
            )
            .await;
            // Look before giving up: a task woken late by a busy runtime has seen the
            // clock advance, and the budget only bounds the wait for a clock that does not.
            let after = self.sample()?;
            if after.0 != before.0 || after.1 < before.1 {
                return Err(Refused::ClockUnavailable);
            }
            if after.1 > before.1 {
                return Ok(after);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(Refused::ClockUnavailable);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn with_pinned_epoch(mut self, epoch: AuthorityEpoch) -> Self {
        self.epoch = Some(epoch);
        self
    }

    pub(super) async fn drain(&self) {
        drop(self.serial.lock().await);
    }

    #[cfg(test)]
    pub(super) async fn pause(&self) -> impl Drop + '_ {
        self.serial.lock().await
    }

    #[cfg(test)]
    pub(super) fn available(&self) -> usize {
        self.capacity.available_permits()
    }

    #[cfg(test)]
    pub(super) fn writer_active(&self) -> bool {
        self.serial.try_lock().is_err()
    }
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct LeaderContact {
    pub id: Uuid,
    pub address: SocketAddr,
}

impl Refused {
    pub(super) fn reply(self) -> Reply {
        Reply::RenewalRefused {
            reason: self,
            not_submitted: false,
            leader: None,
        }
    }
}

/// The term was observed over authenticated TLS before submission.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Attempt {
    pub term: u64,
    pub retry: bool,
    wait_ms: u16,
}

const fn maximum_wait_ms() -> u16 {
    (HEARTBEAT_INTERVAL.as_millis() - 250) as u16
}

pub(super) fn contact_budget() -> Duration {
    Duration::from_millis(u64::from(maximum_wait_ms()))
}

impl Attempt {
    pub(super) fn with_budget(term: u64, retry: bool, budget: Duration) -> Self {
        Self {
            term,
            retry,
            wait_ms: budget.as_millis().min(u128::from(maximum_wait_ms())) as u16,
        }
    }

    #[cfg(test)]
    pub(super) fn new(term: u64, retry: bool) -> Self {
        Self::with_budget(term, retry, contact_budget())
    }

    pub(super) fn budget(self) -> Duration {
        Duration::from_millis(u64::from(self.wait_ms.min(maximum_wait_ms())))
    }
}

#[cfg(test)]
#[test]
fn oversized_wait_uses_the_cadence_limit_and_omitted_wait_is_refused() {
    assert!(serde_json::from_str::<Attempt>(r#"{"term":7,"retry":false}"#).is_err());
    let oversized: Attempt =
        serde_json::from_str(r#"{"term":7,"retry":false,"wait_ms":65535}"#).unwrap();
    assert_eq!(oversized.budget(), Duration::from_millis(4750));
    let sent = Attempt::with_budget(7, true, Duration::from_millis(123));
    let received: Attempt = serde_json::from_str(&serde_json::to_string(&sent).unwrap()).unwrap();
    assert_eq!(received.budget(), Duration::from_millis(123));
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn signing_clock_tolerates_equal_samples_until_it_advances() {
    let origin = Uuid::from_u128(99);
    let start = tokio::time::Instant::now();
    let mut lane = Lane::new(OrdinaryRenewal::FixedEpoch);
    lane.test_clock = Some(Arc::new(move || {
        let tick = u64::from(start.elapsed() >= Duration::from_millis(6));
        (origin, LeaseInstant(100 + tick))
    }));
    assert_eq!(lane.clock_progress().await, Ok((origin, LeaseInstant(101))));

    // The sample is now stationary. Pin the default refusal deadline
    // independently of the scheduler and the host's clock resolution.
    let frozen = tokio::time::Instant::now();
    assert_eq!(lane.clock_progress().await, Err(Refused::ClockUnavailable));
    assert_eq!(frozen.elapsed(), Duration::from_millis(20));
}

#[cfg(test)]
#[tokio::test]
async fn a_late_wakeup_still_sees_the_clock_advance() {
    let origin = Uuid::from_u128(99);
    let start = std::time::Instant::now();
    let mut lane = Lane::new(OrdinaryRenewal::FixedEpoch);
    lane.test_clock = Some(Arc::new(move || {
        (origin, LeaseInstant(start.elapsed().as_nanos() as u64))
    }));
    // Another task holds the runtime past the progress budget, as on a busy host.
    let stall = async {
        tokio::task::yield_now().await;
        std::thread::sleep(Lane::PROGRESS_BUDGET * 3);
    };
    let (progress, ()) = tokio::join!(lane.clock_progress(), stall);
    assert!(progress.is_ok_and(|(seen, _)| seen == origin));
}

fn position(id: LogId) -> LeasePosition {
    LeasePosition {
        term: id.term,
        index: id.index,
        leader: id.leader,
    }
}

fn log_id(id: LeasePosition) -> LogId {
    LogId {
        term: id.term,
        index: id.index,
        leader: id.leader,
    }
}

pub(super) fn execution(heartbeat: Heartbeat) -> ProtectedExecution {
    let Execution {
        target,
        placement,
        generation,
    } = heartbeat.execution;
    ProtectedExecution {
        installation_id: target.installation,
        workload_id: target.workload,
        node: NodeActor {
            node_id: target.host,
            incarnation: placement.incarnation,
        },
        generation: placement.generation,
        execution_generation: generation,
        epoch: placement.epoch,
        boot_origin: heartbeat.request.origin.boot,
        supervisor_origin: heartbeat.request.origin.supervisor,
    }
}

fn heartbeat(renewal: &LeaseRenewal) -> Heartbeat {
    let execution = renewal.execution;
    Heartbeat {
        execution: Execution {
            target: LeaseTarget {
                installation: execution.installation_id,
                host: execution.node.node_id,
                workload: execution.workload_id,
            },
            placement: Placement {
                epoch: execution.epoch,
                incarnation: execution.node.incarnation,
                generation: execution.generation,
            },
            generation: execution.execution_generation,
        },
        request: LeaseRequest {
            origin: ClockOrigin {
                boot: execution.boot_origin,
                supervisor: execution.supervisor_origin,
            },
            challenge: renewal.challenge,
            sent: LeaseInstant(renewal.sent_nanos),
        },
        policy: RenewalPolicy {
            roster: log_id(renewal.roster),
            duration: LeaseDuration(renewal.duration_nanos),
            voter_keys_digest: renewal.voter_keys_digest,
        },
        term_floor: renewal.term_floor,
    }
}

pub(super) fn decode_message(envelope: &str) -> Result<Message, Refused> {
    if envelope.len() > 4096usize.div_ceil(3) * 4 {
        return Err(Refused::InvalidRequest);
    }
    let bytes = STANDARD
        .decode(envelope)
        .map_err(|_| Refused::InvalidRequest)?;
    Message::decode(&bytes).map_err(|_| Refused::InvalidRequest)
}

fn decode(envelope: &str, subject: SubjectId, epoch: AuthorityEpoch) -> Result<Heartbeat, Refused> {
    let Message::Request(heartbeat) = decode_message(envelope)? else {
        return Err(Refused::InvalidRequest);
    };
    let execution = execution(heartbeat);
    if subject.installation_id != execution.installation_id
        || subject.node_id != execution.node.node_id
        || subject.incarnation != execution.node.incarnation
    {
        return Err(Refused::WrongNode);
    }
    // The request names its epoch; only the lane's own exact epoch is served.
    if !epoch.admits(execution.epoch) {
        return Err(Refused::UnsupportedEpoch);
    }
    if heartbeat.request.challenge == 0 || heartbeat.policy.duration.0 != LEASE_DURATION_NS {
        return Err(Refused::InvalidRequest);
    }
    Ok(heartbeat)
}

#[cfg(test)]
pub(super) fn prepare(
    request: Heartbeat,
    roster: &Roster,
    admission: LeaseAdmission,
    authority: LeaderCommandAuthority,
) -> Result<Command, Refused> {
    prepare_for_mode(
        request,
        roster,
        admission,
        authority,
        OrdinaryRenewal::FixedEpoch,
    )
}

fn prepare_for_mode(
    request: Heartbeat,
    roster: &Roster,
    admission: LeaseAdmission,
    authority: LeaderCommandAuthority,
    feature: OrdinaryRenewal,
) -> Result<Command, Refused> {
    let execution = execution(request);
    let expected_policy = roster.policy(LeaseDuration(LEASE_DURATION_NS));
    if request.policy != expected_policy
        || authority.membership.index != roster.id.index
        || authority.membership.term != roster.id.term
        || authority.membership.leader != roster.id.leader
        || roster.installation != authority.leader.installation_id
        || roster.epoch != authority.leader.epoch
        || !roster.can_sign(authority.leader.node_id)
        || (feature != OrdinaryRenewal::LeaseAware
            && (admission.roster != position(roster.id)
                || admission.voter_keys_digest != expected_policy.voter_keys_digest))
    {
        return Err(Refused::RenewalMembershipChanged);
    }
    if request.term_floor > authority.term || admission.admission.term > authority.term {
        return Err(Refused::Unavailable);
    }
    if admission.execution != execution {
        return Err(Refused::NotAdmitted);
    }
    Ok(Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: None,
        if_match: None,
        mutation: Mutation::RenewProtectedExecution {
            committing_term: authority.term,
            renewal: LeaseRenewal {
                execution,
                challenge: request.request.challenge,
                sent_nanos: request.request.sent.0,
                roster: position(request.policy.roster),
                duration_nanos: request.policy.duration.0,
                voter_keys_digest: request.policy.voter_keys_digest,
                term_floor: request.term_floor,
                permit_id: admission.permit_id,
                admission: admission.admission,
                required_revocation: admission.required_revocation,
            },
        },
    }))
}

#[cfg(test)]
pub(super) async fn answer(
    store: &Arc<SqliteStore>,
    (feature, lane): (OrdinaryRenewal, &Arc<Lane>),
    checkpoint: Option<&Checkpoint>,
    subject: SubjectId,
    (ca, key): (&PublicControlCa, &str),
    envelope: &str,
    attempt: Option<Attempt>,
) -> Reply {
    answer_with_cause(
        store,
        (feature, lane),
        checkpoint,
        subject,
        (ca, key),
        envelope,
        attempt,
    )
    .await
    .0
}

pub(super) async fn answer_with_cause(
    store: &Arc<SqliteStore>,
    (feature, lane): (OrdinaryRenewal, &Arc<Lane>),
    checkpoint: Option<&Checkpoint>,
    subject: SubjectId,
    (ca, key): (&PublicControlCa, &str),
    envelope: &str,
    attempt: Option<Attempt>,
) -> (Reply, Option<&'static str>) {
    if !feature.enabled() {
        return (Refused::Disabled.reply(), None);
    }
    let epoch = match lane.check_membership(store).await {
        Ok(epoch) => epoch,
        Err(reason) => return (reason.reply(), None),
    };
    let request = match decode(envelope, subject, epoch) {
        Ok(request) => request,
        Err(reason) => return (reason.reply(), None),
    };
    let leader = if feature == OrdinaryRenewal::LeaseAware {
        store.renewal_leader_hint().await.ok()
    } else {
        store
            .leader_barrier()
            .await
            .ok()
            .map(|barrier| barrier.leader)
    };
    let Some(leader) = leader else {
        let cause = if feature == OrdinaryRenewal::LeaseAware {
            "leader_hint_unavailable"
        } else {
            "quorum_unavailable"
        };
        return (Refused::Unavailable.reply(), Some(cause));
    };
    let Some(checkpoint) = checkpoint else {
        return (Refused::Unavailable.reply(), Some("snapshot_unavailable"));
    };
    if leader.node_id != store.identity().node_id {
        // This is an unsigned hint on the authenticated channel. The member
        // resolves it against its already verified enrolment endpoints.
        let contact = checkpoint
            .endpoints
            .get(&leader.node_id)
            .and_then(|addresses| addresses.first())
            .map(|&address| LeaderContact {
                id: leader.node_id,
                address,
            });
        return (
            Reply::RenewalRefused {
                reason: Refused::NotLeader,
                not_submitted: false,
                leader: contact,
            },
            None,
        );
    }
    let result = match attempt {
        Some(attempt) => grant(store, checkpoint, request, (ca, key), attempt, lane).await,
        None => store
            .leader_command_authority()
            .await
            .map_err(|_| Refused::Unavailable)
            .and_then(|authority| {
                lane.check_position(authority.membership)?;
                Ok(Reply::RenewalReady {
                    term: authority.term,
                })
            }),
    };
    (result.unwrap_or_else(Refused::reply), None)
}

pub(super) async fn grant(
    store: &Arc<SqliteStore>,
    checkpoint: &Checkpoint,
    request: Heartbeat,
    (ca, key): (&PublicControlCa, &str),
    attempt: Attempt,
    lane: &Arc<Lane>,
) -> Result<Reply, Refused> {
    let slot = Arc::clone(&lane.capacity)
        .try_acquire_owned()
        .map_err(|_| Refused::Busy)?;
    let mut pinned = Arc::clone(&lane.serial).lock_owned().await;
    let epoch = lane.check_membership(store).await?;
    let roster = if lane.feature == OrdinaryRenewal::LeaseAware {
        renewal_roster_from_verified_checkpoint(checkpoint, epoch)
    } else {
        roster_from_verified_checkpoint(checkpoint, epoch)
    }
    .ok_or(Refused::RenewalMembershipChanged)?;
    let authority = store.leader_command_authority().await.map_err(|error| {
        tracing::debug!(
            operation = "leader_command_authority",
            ?error,
            "renewal store operation failed"
        );
        Refused::Unavailable
    })?;
    lane.check_position(authority.membership)?;
    if attempt.term != authority.term {
        tracing::debug!(
            expected_term = attempt.term,
            leader = %authority.leader.node_id,
            term = authority.term,
            "leadership changed before renewal proposal"
        );
        return Err(Refused::Unavailable);
    }
    let admission = if lane.feature == OrdinaryRenewal::LeaseAware {
        store
            .read_renewal_admission(authority, request.execution.generation)
            .await
            .map_err(signing_error)?
            .ok_or(Refused::NotAdmitted)?
    } else {
        let stored = store
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind: QueryKind::LeaseAdmission {
                    execution_generation: request.execution.generation,
                },
            })
            .await
            .map_err(|error| {
                tracing::debug!(
                    operation = "read_lease_admission",
                    ?error,
                    "renewal store operation failed"
                );
                Refused::Unavailable
            })?
            .map_err(|_| Refused::NotAdmitted)?;
        let View::LeaseAdmission(Some(admission)) = stored.value else {
            return Err(Refused::NotAdmitted);
        };
        admission
    };
    let command = prepare_for_mode(request, &roster, admission, authority, lane.feature)?;
    let issuer = authority.leader.node_id;
    let key = key_from_base64(key).map_err(|_| Refused::Unavailable)?;
    if checkpoint.authorities.get(&issuer) != Some(ca)
        || !roster
            .keys
            .get(&issuer)
            .is_some_and(|expected| key.public_key_raw() == expected)
    {
        return Err(Refused::Unavailable);
    }
    // Pinning is durable. Proposal and signing revalidate the pin against
    // live and applied membership, including any refusal since we pinned it.
    if *pinned != Some(authority.membership) {
        store
            .pin_renewal_roster(authority.membership)
            .await
            .map_err(|error| {
                tracing::debug!(
                    operation = "pin_renewal_roster",
                    ?error,
                    "renewal store operation failed"
                );
                signing_error(error)
            })?;
        *pinned = Some(authority.membership);
    }
    // The writer reuses a retained exact confirmation in this term. On a
    // miss the durable execution ledger distinguishes a request that never
    // applied from an expired confirmation or a different request.
    #[cfg(test)]
    if let Some(before_write) = &lane.before_write {
        before_write();
    }
    // The store releases the lane on cancellation before dispatch and
    // holds it until completion after dispatch.
    let (_turn, receipt) = match store
        .propose_leader_command_with_guard(authority, command.clone(), (slot, pinned))
        .await
    {
        Ok(completed) => completed,
        Err(LeaderCommandError::QueueFull) => {
            return Ok(Reply::RenewalRefused {
                reason: Refused::Unavailable,
                not_submitted: true,
                leader: None,
            });
        }
        Err(error @ LeaderCommandError::Unavailable) => {
            tracing::debug!(
                operation = "propose_renewal",
                ?error,
                "renewal store operation failed"
            );
            return Err(Refused::Unavailable);
        }
    };
    if let Outcome::V1(Applied::Rejected(code)) = receipt.outcome {
        return Err(match code {
            ErrorCode::OperationConflict | ErrorCode::AlreadyExists if attempt.retry => {
                Refused::RequestExpired
            }
            ErrorCode::OperationConflict => Refused::RequestConflict,
            ErrorCode::AlreadyExists => Refused::AlreadyRecorded,
            ErrorCode::ReceiptQuotaExceeded => Refused::ReceiptQuotaExceeded,
            _ => Refused::NotAdmitted,
        });
    }
    if receipt.outcome != Outcome::V1(Applied::Empty) {
        return Err(Refused::Unavailable);
    }
    let guard_clock = Arc::clone(lane);
    store
        .sign_renewal_with_check(
            &receipt,
            async {
                lane.clock_progress()
                    .await
                    .map_err(|_| RenewalError::ClockUnavailable)
            },
            move |evidence, committed, progress| {
                let now = guard_clock.sample()?;
                if now.0 != progress.0 || now.1 < progress.1 {
                    return Err(Refused::ClockUnavailable);
                }
                if committed != &command {
                    return Err(Refused::RequestConflict);
                }
                #[cfg(test)]
                guard_clock
                    .signing_calls
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                sign_grant(evidence, committed, &key)
            },
        )
        .await
        .map_err(|error| {
            tracing::warn!(
                operation = "sign_renewal",
                ?error,
                "renewal store operation failed"
            );
            signing_error(error)
        })?
}

fn signing_error(error: RenewalError) -> Refused {
    match error {
        RenewalError::RenewalMembershipChanged => Refused::RenewalMembershipChanged,
        RenewalError::ClockUnavailable => Refused::ClockUnavailable,
        _ => Refused::Unavailable,
    }
}

pub(super) fn sign_grant(
    evidence: RenewalCommitEvidence,
    Command::V2(command): &Command,
    key: &KeyPair,
) -> Result<Reply, Refused> {
    let Mutation::RenewProtectedExecution {
        renewal,
        committing_term,
    } = &command.mutation
    else {
        return Err(Refused::InvalidRequest);
    };
    let index = evidence.confirmation.index;
    let term = evidence.committing_term;
    let issuer = evidence.issuer.node_id;
    let result = log_id(LeasePosition {
        index,
        term,
        leader: issuer,
    });
    if term != *committing_term
        || evidence.confirmation.leader != issuer
        || evidence.confirmation.term != term
        || evidence.issuer.installation_id != renewal.execution.installation_id
        || evidence.issuer.epoch != renewal.execution.epoch
        || evidence.membership.index != renewal.roster.index
        || evidence.membership.term != renewal.roster.term
        || evidence.membership.leader != renewal.roster.leader
        || term < renewal.term_floor
        || term < renewal.admission.term
        || index <= renewal.admission.index
        || index <= renewal.roster.index
        || evidence.committed_through.index < index
    {
        return Err(Refused::Unavailable);
    }
    let grant = Message::Grant(RenewalGrant {
        heartbeat: heartbeat(renewal),
        issuer,
        renewal: result,
        required_revocation: renewal.required_revocation,
    });
    let envelope = grant.encode().map_err(|_| Refused::Unavailable)?;
    let signature = key
        .sign(&Message::signing_bytes(&envelope))
        .map_err(|_| Refused::Unavailable)?;
    Ok(Reply::Renewal {
        envelope: STANDARD.encode(envelope),
        signature: STANDARD.encode(signature),
    })
}
