use canaveral_domain::{
    loss_detector_operation, Actor, Applied, Command, CommandV2, LossTimingProfile,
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
use uuid::Uuid;

fn command(mutation: Mutation) -> Command {
    Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: Some(loss_detector_operation(&mutation)),
        if_match: None,
        mutation,
    })
}

async fn propose(
    store: &SqliteStore,
    authority: LeaderCommandAuthority,
    mutation: Mutation,
) -> bool {
    store
        .propose_leader_command(authority, command(mutation))
        .await
        .is_ok_and(|receipt| receipt.outcome == Outcome::V1(Applied::Empty))
}

/// Observe the applied state at the beginning of each interval. Replicas
/// compare the expected revision at apply, so a renewal within the interval
/// cancels that interval's silence even if the detector has already queued it.
///
/// A lab control unit that may read a profile observes the committed profile
/// even when its own file is absent, so whichever replica leads reports it.
pub(crate) async fn run(
    store: &SqliteStore,
    profile: Option<&LossTimingProfile>,
    loss_enabled: bool,
    observe_profiles: bool,
) {
    let clock = BootClock::open();
    let mut reports = BTreeMap::new();
    let mut committed = CommittedProfile::default();
    let mut replacements = BTreeMap::new();
    loop {
        // A replica can start before it has applied the installation bootstrap.
        let failover = store.protected_host_failover().await.unwrap_or(false);
        if !loss_enabled && !failover && profile.is_none() && !observe_profiles {
            tokio::time::sleep(HEARTBEAT_INTERVAL).await;
            continue;
        }
        observe_interval(
            store,
            clock.as_ref(),
            profile,
            loss_enabled || failover,
            failover,
            &mut reports,
            &mut committed,
        )
        .await;
        if failover {
            advance_replacements(store, &mut replacements).await;
        }
    }
}

async fn advance_replacements(
    store: &SqliteStore,
    pending: &mut BTreeMap<NodeActor, (ReplacementObservation, Option<ReplacementStep>)>,
) {
    if store.leader_command_authority().await.is_err() {
        pending.clear();
        return;
    }
    let Ok((hosts, _, _)) = store.loss_detector_state().await else {
        return;
    };
    let closed: BTreeSet<_> = hosts
        .iter()
        .filter(|host| host.authority_closed)
        .map(|host| host.node)
        .collect();
    pending.retain(|node, _| closed.contains(node));
    for node in closed {
        let (observation, previous) = pending.entry(node).or_default();
        let step = store
            .advance_stateless_replacement_at(node, observation, super::super::now())
            .await
            .unwrap_or(ReplacementStep::Refused(
                canaveral_domain::ErrorCode::Unavailable,
            ));
        if previous.replace(step) != Some(step) {
            tracing::info!(
                condition = "protected_vm_replacement",
                node = %node.node_id, incarnation = node.incarnation, ?step
            );
        }
    }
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

async fn observe_interval(
    store: &SqliteStore,
    clock: Option<&BootClock>,
    configured: Option<&LossTimingProfile>,
    loss_enabled: bool,
    failover: bool,
    reports: &mut BTreeMap<NodeActor, LossAttempt>,
    reported: &mut CommittedProfile,
) {
    let observation = match observe(store, configured).await {
        Some((authority, hosts, committed, lab)) => {
            if let Some(profile) = reported.change(committed.as_ref()) {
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
            // A slow loss proposal delays the next full silence sample. It cannot age hosts early.
            if loss_enabled {
                report_suspects(
                    store,
                    authority,
                    &hosts,
                    committed.as_ref(),
                    lab,
                    failover,
                    reports,
                )
                .await;
            }
            clock
                .and_then(BootClock::sample_non_decreasing)
                .map(|start| SilenceInterval {
                    authority,
                    hosts,
                    start,
                })
        }
        None => {
            // A later elected term reports the committed profile again.
            if store.leader_command_authority().await.is_err() {
                *reported = CommittedProfile::default();
            }
            None
        }
    };
    tokio::time::sleep(HEARTBEAT_INTERVAL).await;
    if let Some((observation, now)) =
        observation.zip(clock.and_then(BootClock::sample_non_decreasing))
    {
        observation.complete(store, now).await;
    }
}

async fn observe(
    store: &SqliteStore,
    configured: Option<&LossTimingProfile>,
) -> Option<(
    LeaderCommandAuthority,
    Vec<ProtectedHostObservation>,
    Option<LossTimingProfile>,
    bool,
)> {
    let authority = store.leader_command_authority().await.ok()?;
    let barrier = store.leader_barrier().await.ok()?;
    if barrier.leader != authority.leader || barrier.through.term != authority.term {
        return None;
    }
    let (hosts, committed, lab) = store.loss_detector_state().await.ok()?;
    if let Some(profile) = configured {
        if committed
            .as_ref()
            .is_none_or(|current| current.version < profile.version)
        {
            if !propose(
                store,
                authority,
                Mutation::SetLossTimingProfile {
                    profile: Box::new(profile.clone()),
                },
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
}

async fn report_suspects(
    store: &SqliteStore,
    authority: LeaderCommandAuthority,
    hosts: &[ProtectedHostObservation],
    profile: Option<&LossTimingProfile>,
    lab: bool,
    failover: bool,
    reports: &mut BTreeMap<NodeActor, LossAttempt>,
) {
    let mut suspects = BTreeSet::new();
    for host in hosts.iter().filter(|host| {
        host.liveness.suspect()
            && host.host_only
            && !host.authority_closed
            && (!host.loss_recorded || failover)
    }) {
        suspects.insert(host.node);
        let outcome = attempt_loss(store, authority, host, profile, lab, failover).await;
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
}

async fn attempt_loss(
    store: &SqliteStore,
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
    if store
        .propose_leader_command(authority, proposal.clone())
        .await
        .is_ok_and(|receipt| receipt.outcome == Outcome::V1(Applied::Empty))
        || matches!(
            store.lookup_loss_outcome(proposal).await,
            Ok(Some(Outcome::V1(Applied::Empty)))
        )
    {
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
    async fn complete(self, store: &SqliteStore, (now_origin, now): (Uuid, Instant)) {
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
            || store.leader_command_authority().await.ok() != Some(authority)
        {
            return;
        }
        for host in hosts.into_iter().filter(|host| !host.liveness.suspect()) {
            if propose(
                store,
                authority,
                Mutation::ObserveProtectedHostSilence {
                    node: host.node,
                    execution: host.execution,
                    expected: host.liveness,
                },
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
mod turnover;

#[cfg(test)]
mod replacement;
