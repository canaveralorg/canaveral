use canaveral_domain::{
    Actor, Applied, Command, CommandV2, Fingerprint, LossTimingProfile, Mutation, Operation,
    Outcome,
};
use canaveral_store::{
    replication::{LeaderCommandAuthority, ProtectedHostObservation},
    SqliteStore,
};
use canaveral_supervisor::{renewal::HEARTBEAT_INTERVAL, BootClock, Instant};
use uuid::Uuid;

fn command(mutation: Mutation) -> Command {
    let fingerprint =
        Fingerprint::of(&serde_json::to_vec(&mutation).expect("serializable mutation"));
    let id = Uuid::from_bytes(fingerprint.bytes()[..16].try_into().expect("fixed length"));
    Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: Some(Operation { id, fingerprint }),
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
pub(crate) async fn run(store: &SqliteStore, profile: Option<&LossTimingProfile>) {
    let clock = BootClock::open();
    loop {
        observe_interval(store, clock.as_ref(), profile).await;
    }
}

async fn observe_interval(
    store: &SqliteStore,
    clock: Option<&BootClock>,
    configured: Option<&LossTimingProfile>,
) {
    let observation = match observe(store, configured).await {
        Some((authority, hosts)) => clock
            .and_then(BootClock::sample_non_decreasing)
            .map(|start| SilenceInterval {
                authority,
                hosts,
                start,
            }),
        None => None,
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
) -> Option<(LeaderCommandAuthority, Vec<ProtectedHostObservation>)> {
    let authority = store.leader_command_authority().await.ok()?;
    let barrier = store.leader_barrier().await.ok()?;
    if barrier.leader != authority.leader || barrier.through.term != authority.term {
        return None;
    }
    let (hosts, committed) = store.loss_detector_state().await.ok()?;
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
    Some((authority, hosts))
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
