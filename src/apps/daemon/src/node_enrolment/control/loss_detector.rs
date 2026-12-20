use canaveral_domain::{
    loss_detector_operation, Actor, Applied, Command, CommandV2, ErrorCode, LossTimingProfile,
    LossTimingProvenance, Mutation, NodeActor, Outcome,
};
use canaveral_store::{
    replication::{
        LeaderCommandAuthority, ProtectedHostObservation, ReplacementObservation, ReplacementStep,
    },
    SqliteStore,
};
use canaveral_supervisor::{renewal::HEARTBEAT_INTERVAL, BootClock, Instant};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::time::Instant as Due;
use uuid::Uuid;

/// How soon the leader retries a loss the store has not admitted yet. The
/// store decides admission, so this paces the detector and grants nothing.
const LOSS_RETRY: Duration = Duration::from_secs(1);
/// How soon the leader retries a replacement step the store could not serve.
const STEP_RETRY: Duration = Duration::from_secs(1);
/// How soon the leader reads mesh acknowledgements and drain time again.
const MESH_READBACK: Duration = Duration::from_millis(250);
/// Committed replacement steps for one host before the detector waits.
const PROGRESS_BUDGET: usize = 8;
/// The shortest sleep between passes, so no state can make the loop spin.
const PASS_FLOOR: Duration = Duration::from_millis(10);

type DetectorState = (
    Vec<ProtectedHostObservation>,
    Option<LossTimingProfile>,
    bool,
);

/// The store reads and writes the detector uses. Each one consults the
/// authoritative store, which keeps every lease, profile, quorum and
/// membership guard; the detector only decides when to ask.
pub(super) trait Control {
    async fn failover(&self) -> bool;
    async fn authority(&self) -> Option<LeaderCommandAuthority>;
    /// A read barrier in the authority's own term, so a new leader reads
    /// every committed entry before it acts on what it reads.
    async fn barrier(&self, authority: LeaderCommandAuthority) -> bool;
    /// Best effort only. The store always checks the wait again on loss.
    async fn prepare_wait(&self, authority: LeaderCommandAuthority);
    async fn state(&self) -> Option<DetectorState>;
    /// True only when the command applied.
    async fn propose(&self, authority: LeaderCommandAuthority, command: Command) -> bool;
    /// True when an earlier attempt of this exact loss already applied.
    async fn loss_applied(&self, command: Command) -> bool;
    async fn advance(
        &self,
        node: NodeActor,
        observation: &mut ReplacementObservation,
    ) -> ReplacementStep;
}

impl Control for SqliteStore {
    async fn failover(&self) -> bool {
        // A replica can start before it has applied the installation bootstrap.
        self.protected_host_failover().await.unwrap_or(false)
    }

    async fn authority(&self) -> Option<LeaderCommandAuthority> {
        self.leader_command_authority().await.ok()
    }

    async fn barrier(&self, authority: LeaderCommandAuthority) -> bool {
        self.leader_barrier().await.is_ok_and(|barrier| {
            barrier.leader == authority.leader && barrier.through.term == authority.term
        })
    }

    async fn prepare_wait(&self, authority: LeaderCommandAuthority) {
        if self.prepare_loss_wait(authority).await.is_err() {
            tracing::debug!(term = authority.term, "loss wait preparation deferred");
        }
    }

    async fn state(&self) -> Option<DetectorState> {
        self.loss_detector_state().await.ok()
    }

    async fn propose(&self, authority: LeaderCommandAuthority, command: Command) -> bool {
        self.propose_leader_command(authority, command)
            .await
            .is_ok_and(|receipt| receipt.outcome == Outcome::V1(Applied::Empty))
    }

    async fn loss_applied(&self, command: Command) -> bool {
        matches!(
            self.lookup_loss_outcome(command).await,
            Ok(Some(Outcome::V1(Applied::Empty)))
        )
    }

    async fn advance(
        &self,
        node: NodeActor,
        observation: &mut ReplacementObservation,
    ) -> ReplacementStep {
        self.advance_stateless_replacement_at(node, observation, super::super::now())
            .await
            .unwrap_or(ReplacementStep::Refused(ErrorCode::Unavailable))
    }
}

/// The monotonic clock that times a silence interval.
pub(super) trait Clock {
    fn sample(&self) -> Option<(Uuid, Instant)>;
}

impl Clock for Option<BootClock> {
    fn sample(&self) -> Option<(Uuid, Instant)> {
        self.as_ref().and_then(BootClock::sample_non_decreasing)
    }
}

fn command(mutation: Mutation) -> Command {
    Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: Some(loss_detector_operation(&mutation)),
        if_match: None,
        mutation,
    })
}

/// Silence is sampled over whole heartbeat intervals. Replicas compare the
/// expected revision at apply, so a renewal within the interval cancels that
/// interval's silence even if the detector has already queued it.
///
/// Loss retries and replacement steps run on their own deadlines between
/// interval boundaries: a refused loss is retried within a second, each
/// committed step is followed at once by the next, and a wait for the mesh is
/// read back within half a second. None of them can shorten an interval.
///
/// A lab control unit that may read a profile observes the committed profile
/// even when its own file is absent, so whichever replica leads reports it.
pub(crate) async fn run(
    store: &SqliteStore,
    profile: Option<&LossTimingProfile>,
    loss_enabled: bool,
    observe_profiles: bool,
) {
    detect(
        store,
        &BootClock::open(),
        profile,
        loss_enabled,
        observe_profiles,
    )
    .await;
}

async fn detect(
    store: &impl Control,
    clock: &impl Clock,
    profile: Option<&LossTimingProfile>,
    loss_enabled: bool,
    observe_profiles: bool,
) {
    let mut detector = Detector::default();
    loop {
        let failover = store.failover().await;
        if !loss_enabled && !failover && profile.is_none() && !observe_profiles {
            detector.pause();
            tokio::time::sleep(HEARTBEAT_INTERVAL).await;
            continue;
        }
        let next = detector
            .pass(store, clock, profile, loss_enabled || failover, failover)
            .await;
        tokio::time::sleep_until(next.max(Due::now() + PASS_FLOOR)).await;
    }
}

#[derive(Default)]
struct Replacement {
    observation: ReplacementObservation,
    previous: Option<ReplacementStep>,
    /// Unset until the first step, which is due at once.
    due: Option<Due>,
}

#[derive(Default)]
struct Detector {
    reports: BTreeMap<NodeActor, LossAttempt>,
    committed: CommittedProfile,
    replacements: BTreeMap<NodeActor, Replacement>,
    open: Option<SilenceInterval>,
    next_interval: Option<Due>,
    next_loss: Option<Due>,
}

impl Detector {
    /// Forget timing state while the detector has nothing to do, so a later
    /// start opens a fresh interval.
    fn pause(&mut self) {
        self.open = None;
        self.next_interval = None;
        self.next_loss = None;
        self.replacements.clear();
    }

    /// Run whatever is due and return when the next work is due. The next
    /// interval boundary is always among the candidates, so fast work never
    /// postpones it beyond the time that work itself takes.
    async fn pass(
        &mut self,
        store: &impl Control,
        clock: &impl Clock,
        configured: Option<&LossTimingProfile>,
        loss_enabled: bool,
        failover: bool,
    ) -> Due {
        let now = Due::now();
        if self.next_interval.is_none_or(|due| due <= now) {
            self.turn_interval(store, clock, configured, loss_enabled, failover)
                .await;
        } else if loss_enabled && self.next_loss.is_some_and(|due| due <= now) {
            self.retry_loss(store, failover).await;
        }
        if failover {
            self.advance_replacements(store).await;
        } else {
            self.replacements.clear();
        }
        self.wake()
    }

    fn wake(&self) -> Due {
        [self.next_interval, self.next_loss]
            .into_iter()
            .flatten()
            .chain(self.replacements.values().filter_map(|step| step.due))
            .min()
            .unwrap_or_else(|| Due::now() + HEARTBEAT_INTERVAL)
    }

    /// Complete the open interval, then open the next one from a fresh
    /// observation. Its start is sampled before any loss proposal, and it
    /// completes only after a full interval on the boot clock.
    async fn turn_interval(
        &mut self,
        store: &impl Control,
        clock: &impl Clock,
        configured: Option<&LossTimingProfile>,
        loss_enabled: bool,
        failover: bool,
    ) {
        if let Some((open, now)) = self.open.take().zip(clock.sample()) {
            open.complete(store, now).await;
        }
        let Some((authority, hosts, committed, lab)) = observe(store, configured).await else {
            // A later elected term reports the committed profile again.
            if store.authority().await.is_none() {
                self.committed = CommittedProfile::default();
            }
            self.next_interval = Some(Due::now() + HEARTBEAT_INTERVAL);
            self.next_loss = None;
            return;
        };
        if let Some(profile) = self.committed.change(committed.as_ref()) {
            // The version and digest only: the evidence text stays in the store.
            tracing::info!(
                condition = "loss_timing_profile_committed",
                version = profile.version,
                digest = %profile.digest,
                provenance = ?profile.provenance,
                term = authority.term,
                "the leader observed a newly committed loss timing profile",
            );
        }
        let start = clock.sample();
        self.next_interval = Some(Due::now() + HEARTBEAT_INTERVAL);
        if !loss_enabled {
            self.next_loss = None;
        } else if self.next_loss.is_none_or(|due| due <= Due::now()) {
            // A pending retry keeps its own spacing.
            let retry = report_suspects(
                store,
                authority,
                &hosts,
                committed.as_ref(),
                lab,
                failover,
                &mut self.reports,
            )
            .await;
            self.next_loss = retry.map(|delay| Due::now() + delay);
        }
        // Install the leader's own clock anchor before suspicion. A healthy
        // repeat keeps the original installation, a clock break or election
        // needs a new one. Retry only on the ordinary interval. This never
        // substitutes for the store's barrier and wait on the actual loss.
        // Charge preparation to the open interval and give already due
        // loss proposals priority over starting a new wait.
        if failover
            && hosts.iter().any(|host| {
                host.host_only
                    && !host.authority_closed
                    && !host.loss_recorded
                    && !host.liveness.suspect()
            })
        {
            store.prepare_wait(authority).await;
        }
        self.open = start.map(|start| SilenceInterval {
            authority,
            hosts,
            start,
        });
    }

    /// Retry a loss between interval boundaries from a fresh, barrier-checked
    /// observation, so a retry never uses state or leadership read earlier.
    async fn retry_loss(&mut self, store: &impl Control, failover: bool) {
        self.next_loss = None;
        if let Some((authority, hosts, committed, lab)) = observe(store, None).await {
            let retry = report_suspects(
                store,
                authority,
                &hosts,
                committed.as_ref(),
                lab,
                failover,
                &mut self.reports,
            )
            .await;
            self.next_loss = retry.map(|delay| Due::now() + delay);
        }
    }

    /// Advance each host whose loss closed its authority and whose next step
    /// is due. A host newly closed in this pass starts at once.
    async fn advance_replacements(&mut self, store: &impl Control) {
        if store.authority().await.is_none() {
            self.replacements.clear();
            return;
        }
        let Some((hosts, _, _)) = store.state().await else {
            let retry = Due::now() + STEP_RETRY;
            for replacement in self.replacements.values_mut() {
                replacement.due = Some(replacement.due.map_or(retry, |due| due.max(retry)));
            }
            return;
        };
        let closed: BTreeSet<_> = hosts
            .iter()
            .filter(|host| host.authority_closed)
            .map(|host| host.node)
            .collect();
        self.replacements.retain(|node, _| closed.contains(node));
        for node in closed {
            let replacement = self.replacements.entry(node).or_default();
            if replacement.due.is_none_or(|due| due <= Due::now()) {
                drive(store, node, replacement).await;
            }
        }
    }
}

/// When to ask the store again after a replacement step, or `None` to ask at
/// once because the step committed.
fn after_step(step: ReplacementStep) -> Option<Duration> {
    match step {
        ReplacementStep::Revoked | ReplacementStep::Placed | ReplacementStep::Released => None,
        ReplacementStep::WaitingForMesh => Some(MESH_READBACK),
        ReplacementStep::Refused(ErrorCode::Unavailable) => Some(STEP_RETRY),
        // A rejected write or a settled state cannot change sooner than the
        // committed state does, so it is checked with the heartbeat.
        _ => Some(HEARTBEAT_INTERVAL),
    }
}

/// Advance one host until it has to wait. Each step reads leadership and the
/// committed state afresh in the store, so it never builds on an earlier read.
/// A run of committed steps stops at the budget and resumes after a readback.
async fn drive(store: &impl Control, node: NodeActor, replacement: &mut Replacement) {
    for _ in 0..=PROGRESS_BUDGET {
        let step = store.advance(node, &mut replacement.observation).await;
        if replacement.previous.replace(step) != Some(step) {
            tracing::info!(
                condition = "protected_vm_replacement",
                node = %node.node_id, incarnation = node.incarnation, ?step
            );
        }
        match after_step(step) {
            Some(delay) => {
                replacement.due = Some(Due::now() + delay);
                return;
            }
            None => tokio::task::yield_now().await,
        }
    }
    replacement.due = Some(Due::now() + MESH_READBACK);
}

/// A SHA-256 digest of the profile's canonical JSON. It identifies the
/// committed bytes without logging the evidence text.
pub(crate) fn digest(profile: &LossTimingProfile) -> String {
    let bytes = serde_json::to_vec(profile).unwrap_or_default();
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    let hex: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

pub(super) struct ProfileReport {
    version: u64,
    digest: String,
    provenance: LossTimingProvenance,
}

/// The committed profile the leader last reported, so it reports only changes.
#[derive(Default)]
pub(super) struct CommittedProfile(Option<(u64, String)>);

impl CommittedProfile {
    pub(super) fn change(
        &mut self,
        committed: Option<&LossTimingProfile>,
    ) -> Option<ProfileReport> {
        let profile = committed?;
        let current = (profile.version, digest(profile));
        if self.0.as_ref() == Some(&current) {
            return None;
        }
        let (version, digest) = current.clone();
        self.0 = Some(current);
        Some(ProfileReport {
            version,
            digest,
            provenance: profile.provenance,
        })
    }
}

async fn observe(
    store: &impl Control,
    configured: Option<&LossTimingProfile>,
) -> Option<(
    LeaderCommandAuthority,
    Vec<ProtectedHostObservation>,
    Option<LossTimingProfile>,
    bool,
)> {
    let authority = store.authority().await?;
    if !store.barrier(authority).await {
        return None;
    }
    let (hosts, committed, lab) = store.state().await?;
    if let Some(profile) = configured {
        if committed
            .as_ref()
            .is_none_or(|current| current.version < profile.version)
        {
            if !store
                .propose(
                    authority,
                    command(Mutation::SetLossTimingProfile {
                        profile: Box::new(profile.clone()),
                    }),
                )
                .await
            {
                tracing::debug!(
                    condition = "loss_timing_profile_unavailable",
                    version = profile.version
                );
            }
        } else if committed
            .as_ref()
            .is_some_and(|current| current.version == profile.version && current != profile)
        {
            tracing::warn!(
                condition = "loss_timing_profile_conflict",
                version = profile.version
            );
        }
    }
    Some((authority, hosts, committed, lab))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LossAttempt {
    NoQualifiedTimingProfile,
    LabProfileOutsideLab,
    MissingExecutionBounds,
    RaftAdmissionRefused,
    Recorded,
}

impl LossAttempt {
    fn condition(self) -> &'static str {
        match self {
            Self::NoQualifiedTimingProfile => "no_qualified_timing_profile",
            Self::LabProfileOutsideLab => "loss_timing_profile_lab_only",
            Self::MissingExecutionBounds => "loss_timing_profile_incomplete",
            Self::RaftAdmissionRefused => "loss_raft_admission_refused",
            Self::Recorded => "protected_host_loss_recorded",
        }
    }

    /// Only a loss the store has not admitted yet is retried between
    /// intervals. A missing or unqualified profile changes only by a commit,
    /// which the next interval observes, and a recorded loss is not retried.
    fn retry(self) -> Option<Duration> {
        (self == Self::RaftAdmissionRefused).then_some(LOSS_RETRY)
    }
}

fn eligible(host: &ProtectedHostObservation, failover: bool) -> bool {
    host.liveness.suspect()
        && host.host_only
        && !host.authority_closed
        && (!host.loss_recorded || failover)
}

/// Attempt a loss for each eligible suspect and return how soon to retry.
async fn report_suspects(
    store: &impl Control,
    authority: LeaderCommandAuthority,
    hosts: &[ProtectedHostObservation],
    profile: Option<&LossTimingProfile>,
    lab: bool,
    failover: bool,
    reports: &mut BTreeMap<NodeActor, LossAttempt>,
) -> Option<Duration> {
    let mut suspects = BTreeSet::new();
    let mut retry = None::<Duration>;
    for host in hosts.iter().filter(|host| eligible(host, failover)) {
        suspects.insert(host.node);
        let outcome = attempt_loss(store, authority, host, profile, lab, failover).await;
        retry = retry.or(outcome.retry());
        if reports.insert(host.node, outcome) != Some(outcome) {
            tracing::info!(
                condition = outcome.condition(),
                node = %host.node.node_id,
                incarnation = host.node.incarnation,
                profile_version = profile.map(|profile| profile.version),
            );
        }
    }
    reports.retain(|node, _| suspects.contains(node));
    retry
}

async fn attempt_loss(
    store: &impl Control,
    authority: LeaderCommandAuthority,
    host: &ProtectedHostObservation,
    committed: Option<&LossTimingProfile>,
    lab: bool,
    failover: bool,
) -> LossAttempt {
    let Some(profile) = committed else {
        return LossAttempt::NoQualifiedTimingProfile;
    };
    if !profile.provenance.qualifies(lab) {
        return if profile.provenance == LossTimingProvenance::MeasuredLab {
            LossAttempt::LabProfileOutsideLab
        } else {
            LossAttempt::NoQualifiedTimingProfile
        };
    }
    if !host.profile_covers_inventory {
        return LossAttempt::MissingExecutionBounds;
    }
    let proposal = loss_command(host, profile.version, failover);
    if store.propose(authority, proposal.clone()).await || store.loss_applied(proposal).await {
        LossAttempt::Recorded
    } else {
        LossAttempt::RaftAdmissionRefused
    }
}

fn loss_command(
    host: &ProtectedHostObservation,
    profile_version: u64,
    close_authority: bool,
) -> Command {
    command(Mutation::DeclareProtectedHostLost {
        node: host.node,
        execution: host.execution,
        expected: host.liveness,
        profile_version,
        close_authority,
    })
}

struct SilenceInterval {
    authority: LeaderCommandAuthority,
    hosts: Vec<ProtectedHostObservation>,
    start: (Uuid, Instant),
}

impl SilenceInterval {
    async fn complete(self, store: &impl Control, (now_origin, now): (Uuid, Instant)) {
        let Self {
            authority,
            hosts,
            start: (origin, start),
        } = self;
        if now_origin != origin
            || now
                .0
                .checked_sub(start.0)
                .is_none_or(|elapsed| u128::from(elapsed) < HEARTBEAT_INTERVAL.as_nanos())
            || store.authority().await != Some(authority)
        {
            return;
        }
        for host in hosts.into_iter().filter(|host| !host.liveness.suspect()) {
            if store
                .propose(
                    authority,
                    command(Mutation::ObserveProtectedHostSilence {
                        node: host.node,
                        execution: host.execution,
                        expected: host.liveness,
                    }),
                )
                .await
                && host.liveness.silent_intervals == 2
            {
                tracing::info!(
                    condition = "protected_host_suspect",
                    node = %host.node.node_id,
                    incarnation = host.node.incarnation
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cadence;

#[cfg(test)]
mod turnover;

#[cfg(test)]
mod replacement;
