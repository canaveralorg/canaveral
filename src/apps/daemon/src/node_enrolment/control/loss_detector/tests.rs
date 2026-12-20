use super::*;
use crate::node_enrolment::control::renewal_replication_tests::{
    elected, three_fixed_voters, TestVoter, CLUSTER,
};
use canaveral_domain::{
    Actor, LeaseAdmission, LossTimingProvenance, Query, QueryKind, Store, View,
};
use canaveral_store::replication::MemoryNetwork;
use std::sync::Arc;

/// The replicated fixtures share stores, so the tests pass them as they are.
impl Control for Arc<SqliteStore> {
    async fn failover(&self) -> bool {
        <SqliteStore as Control>::failover(self).await
    }

    async fn authority(&self) -> Option<LeaderCommandAuthority> {
        <SqliteStore as Control>::authority(self).await
    }

    async fn barrier(&self, authority: LeaderCommandAuthority) -> bool {
        <SqliteStore as Control>::barrier(self, authority).await
    }

    async fn prepare_wait(&self, authority: LeaderCommandAuthority) {
        <SqliteStore as Control>::prepare_wait(self, authority).await
    }

    async fn state(&self) -> Option<DetectorState> {
        <SqliteStore as Control>::state(self).await
    }

    async fn propose(&self, authority: LeaderCommandAuthority, command: Command) -> bool {
        <SqliteStore as Control>::propose(self, authority, command).await
    }

    async fn loss_applied(&self, command: Command) -> bool {
        <SqliteStore as Control>::loss_applied(self, command).await
    }

    async fn advance(
        &self,
        node: NodeActor,
        observation: &mut ReplacementObservation,
    ) -> ReplacementStep {
        <SqliteStore as Control>::advance(self, node, observation).await
    }
}

pub(super) const SECOND: u64 = 1_000_000_000;
pub(super) const ORIGIN: Uuid = Uuid::from_u128(871);

pub(super) async fn interval(store: &SqliteStore, start: u64) -> SilenceInterval {
    let (authority, hosts, ..) = observe(store, None).await.unwrap();
    SilenceInterval {
        authority,
        hosts,
        start: (ORIGIN, Instant(start)),
    }
}

pub(super) fn cut(network: &MemoryNetwork, voters: &[TestVoter], isolated: usize, blocked: bool) {
    let node = voters[isolated].subject.node_id;
    for (index, voter) in voters.iter().enumerate() {
        if index != isolated {
            network.cut(node, voter.subject.node_id, blocked);
            network.cut(voter.subject.node_id, node, blocked);
        }
    }
}

async fn liveness(store: &SqliteStore) -> (u64, u8) {
    let (hosts, ..) = store.loss_detector_state().await.unwrap();
    assert_eq!(hosts.len(), 1);
    let status = hosts[0].liveness;
    (status.renewal_revision, status.silent_intervals)
}

#[tokio::test]
async fn protected_suspicion_survives_election_and_committed_renewal_clears_it() {
    let _cluster = CLUSTER.lock().await;
    let (voters, stores, network, heartbeat) = three_fixed_voters().await;
    let old = elected(&voters, &stores, None).await;
    let old_store = &stores[old];
    let profile = LossTimingProfile {
        mesh_drain: None,
        version: 1,
        provenance: LossTimingProvenance::Unqualified,
        evidence: "synthetic fixture".into(),
        executions: Default::default(),
    };
    observe(old_store, Some(&profile)).await.unwrap();
    assert_eq!(liveness(old_store).await, (0, 0));
    interval(old_store, 0)
        .await
        .complete(old_store, (ORIGIN, Instant(5 * SECOND - 1)))
        .await;
    assert_eq!(liveness(old_store).await, (0, 0));
    interval(old_store, 0)
        .await
        .complete(old_store, (ORIGIN, Instant(5 * SECOND)))
        .await;
    assert_eq!(liveness(old_store).await, (0, 1));
    let interrupted = interval(old_store, 5 * SECOND).await;

    cut(&network, &voters, old, true);
    let new = elected(&voters, &stores, Some(old)).await;
    let leader = &stores[new];
    interrupted
        .complete(leader, (ORIGIN, Instant(10 * SECOND)))
        .await;
    assert_eq!(liveness(leader).await, (0, 1));
    assert_eq!(leader.loss_detector_state().await.unwrap().1, Some(profile));
    interval(leader, 10 * SECOND)
        .await
        .complete(leader, (ORIGIN, Instant(15 * SECOND)))
        .await;
    assert_eq!(liveness(leader).await, (0, 2));
    interval(leader, 15 * SECOND)
        .await
        .complete(leader, (ORIGIN, Instant(20 * SECOND)))
        .await;
    assert_eq!(liveness(leader).await, (0, 3));

    let old_revision = leader.leader_barrier().await.unwrap().through.index;
    cut(&network, &voters, old, false);
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let mut poll = tokio::time::interval(std::time::Duration::from_millis(20));
        loop {
            poll.tick().await;
            if old_store.health().await.unwrap().last_applied.unwrap_or(0) >= old_revision {
                break;
            }
        }
    })
    .await
    .unwrap();
    cut(&network, &voters, new, true);
    let final_leader = elected(&voters, &stores, Some(new)).await;
    let store = &stores[final_leader];
    assert_eq!(liveness(store).await, (0, 3));

    let View::LeaseAdmission(Some(admission)) = store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LeaseAdmission {
                execution_generation: heartbeat.execution.generation,
            },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("missing committed admission");
    };
    let LeaseAdmission { roster, .. } = admission;
    let checkpoint = canaverald::control_proof::current(store).await.unwrap();
    let roster_keys = canaverald::control_renewal::roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let authority = store.leader_command_authority().await.unwrap();
    assert_eq!(authority.membership.index, roster.index);
    store
        .pin_renewal_roster(authority.membership)
        .await
        .unwrap();
    let restored =
        crate::node_enrolment::renewal::prepare(heartbeat, &roster_keys, admission, authority)
            .unwrap();
    assert_eq!(
        store
            .propose_leader_command(authority, restored)
            .await
            .unwrap()
            .outcome,
        Outcome::V1(Applied::Empty)
    );
    assert_eq!(liveness(store).await, (1, 0));

    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}

#[test]
fn the_leader_reports_a_committed_profile_version_and_digest_only_on_change() {
    let mut profile = LossTimingProfile {
        mesh_drain: None,
        version: 1,
        provenance: LossTimingProvenance::MeasuredLab,
        evidence: "private lab evidence".into(),
        executions: Default::default(),
    };
    let mut reported = CommittedProfile::default();
    assert!(reported.change(None).is_none());
    let first = reported.change(Some(&profile)).unwrap();
    assert_eq!(
        (first.version, first.provenance),
        (1, LossTimingProvenance::MeasuredLab)
    );
    assert!(first.digest.starts_with("sha256:") && first.digest.len() == 71);
    assert_eq!(first.digest, digest(&profile));
    // The same committed profile, or none, is not reported again.
    assert!(reported.change(Some(&profile)).is_none());
    assert!(reported.change(None).is_none());
    // A conflicting profile at the same version has another digest.
    profile.evidence = "other lab evidence".into();
    let conflict = reported.change(Some(&profile)).unwrap();
    assert_eq!(conflict.version, 1);
    assert_ne!(conflict.digest, first.digest);
    profile.version = 2;
    assert_eq!(reported.change(Some(&profile)).unwrap().version, 2);
    // After leadership moves, the next elected term reports it again.
    reported = CommittedProfile::default();
    assert_eq!(reported.change(Some(&profile)).unwrap().version, 2);
}
