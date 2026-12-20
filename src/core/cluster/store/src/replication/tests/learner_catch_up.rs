//! A learner admitted from a verified checkpoint catches up through replayed
//! history whose configurations predate the voters that admitted it.

use super::*;

/// The verified admission revision the daemon's TLS transport reports after
/// `pin_seed_issuers`, over the memory network.
struct Seeded {
    inner: Arc<dyn Transport>,
    revision: Option<Revision>,
}

impl Transport for Seeded {
    fn identity(&self) -> PeerIdentity {
        self.inner.identity()
    }
    fn apply_trust(&self, trust: &AppliedTrust) -> io::Result<()> {
        self.inner.apply_trust(trust)
    }
    fn seed_revision(&self) -> Option<Revision> {
        self.revision
    }
    fn open<'a>(&'a self, peer: &'a Peer) -> Task<'a, io::Result<Channel>> {
        self.inner.open(peer)
    }
    fn accept(&self) -> Task<'_, io::Result<Channel>> {
        self.inner.accept()
    }
}

/// A founder that wrote more than one append batch before the other voters
/// joined, then stopped. Returns the group and the leader among the rest.
async fn founder_gone(seed: u64) -> (Group, usize) {
    let mut group = Group::start(seed, 1).await;
    for sequence in 1..=(MAX_APPEND_ENTRIES as u64 + 8) {
        group
            .node(0)
            .propose(edit(sequence))
            .await
            .unwrap_or_else(|error| panic!("seed {seed}: edit {sequence}: {error:?}"));
    }
    for index in 1..3 {
        let revision = group.node(0).view().await.unwrap().effective.revision;
        let seeds = vec![group.peer(0)];
        push_member(&mut group);
        let added = group
            .node(0)
            .add_learner(group.peer(index), revision.unwrap())
            .await
            .unwrap_or_else(|error| panic!("seed {seed}: add {index}: {error:?}"));
        open_member(&mut group, index, seeds, None, false).await;
        group.applied(index, added.index).await;
    }
    let revision = group.node(0).view().await.unwrap().effective.revision;
    let voters = BTreeSet::from([group.id(0), group.id(1), group.id(2)]);
    let promoted = group
        .node(0)
        .transition(vec![voters], revision.unwrap())
        .await
        .unwrap_or_else(|error| panic!("seed {seed}: promote: {error:?}"));
    for index in 0..3 {
        group.applied(index, promoted.index).await;
    }
    group.stop(0).await;
    let leader = group.leader(0).await;
    (group, leader)
}

fn push_member(group: &mut Group) {
    let index = group.identities.len();
    group.identities.push(PeerIdentity {
        node_id: Uuid::from_u128(100 + index as u128),
        ..group.identities[0]
    });
    group.gates.push(Arc::new(TestGate::default()));
    group.vouch_disabled.push(Arc::default());
    group.nodes.push(None);
}

/// Create, or with `reopen` restart, a learner that trusts `seeds` and,
/// with `revision`, the verified admission it was pinned from.
async fn open_member(
    group: &mut Group,
    index: usize,
    seeds: Vec<Peer>,
    revision: Option<Revision>,
    reopen: bool,
) {
    // A stopped store's tasks can hold its endpoint briefly; see
    // `Group::restart_options`.
    let inner = tokio::time::timeout(TEST_TIMEOUT, async {
        loop {
            if let Ok(transport) = group.network.attach(group.identities[index]) {
                break transport;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mut options = group.options_for_transport(index, Arc::new(Seeded { inner, revision }));
    options.seed_peers = seeds;
    let (path, marker) = (group.path(index), group.marker(index));
    let store = if reopen {
        SqliteStore::open_replicated(path, marker, options).await
    } else {
        SqliteStore::create_replicated_learner(path, marker, options).await
    };
    group.nodes[index] =
        Some(store.unwrap_or_else(|error| panic!("seed {}: learner {index}: {error}", group.seed)));
}

/// Admit learner 3 through `leader`, which only the voters at the
/// admission, 1 and 2, can bring up to date.
async fn admit(group: &mut Group, leader: usize) -> Revision {
    let revision = group.node(leader).view().await.unwrap().effective.revision;
    push_member(group);
    group
        .node(leader)
        .add_learner(group.peer(3), revision.unwrap())
        .await
        .unwrap_or_else(|error| panic!("seed {}: add learner: {error:?}", group.seed))
}

async fn applied_index(group: &Group, index: usize) -> Option<u64> {
    group.node(index).health().await.unwrap().last_applied
}

#[tokio::test(start_paused = true)]
async fn learner_catches_up_and_joins_under_a_non_founder_leader_after_the_founder_left() {
    let seed = 331;
    let (mut group, leader) = founder_gone(seed).await;
    let admitted = admit(&mut group, leader).await;
    // A seed the replayed history never lists: admitted only while behind.
    let stale = PeerIdentity {
        incarnation: 2,
        ..group.identities[0]
    };
    let seeds = vec![
        group.peer(1),
        group.peer(2),
        Peer {
            identity: stale,
            addresses: Vec::new(),
        },
    ];
    open_member(&mut group, 3, seeds, Some(admitted), false).await;
    group.applied(3, admitted.index).await;
    let lane = group.node(3).replication.as_ref().unwrap();
    for role in [PeerRole::Connection, PeerRole::Consensus] {
        assert!(
            lane.authorize_role(stale, role).await.is_err(),
            "seed {seed}: seed admission outlived the admission"
        );
    }
    // Trust stays current past the admission.
    group
        .node(leader)
        .propose(edit(500))
        .await
        .unwrap_or_else(|error| panic!("seed {seed}: edit after admission: {error:?}"));
    let after = group.node(leader).health().await.unwrap().last_applied;
    group.applied(3, after.unwrap()).await;
    // The learner becomes a voter under the non-founder leader.
    let revision = group.node(leader).view().await.unwrap().effective.revision;
    let voters = BTreeSet::from([group.id(1), group.id(2), group.id(3)]);
    let promoted = group
        .node(leader)
        .transition(vec![voters.clone()], revision.unwrap())
        .await
        .unwrap_or_else(|error| panic!("seed {seed}: promote learner: {error:?}"));
    group.applied(3, promoted.index).await;
    let view = group.node(3).view().await.unwrap();
    assert_eq!(view.committed.voter_sets, vec![voters], "seed {seed}");
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn learner_restarted_behind_its_admission_catches_up_from_the_pinned_seed() {
    let seed = 332;
    let (mut group, leader) = founder_gone(seed).await;
    let admitted = admit(&mut group, leader).await;
    let seeds = vec![group.peer(1), group.peer(2)];
    // Without the admission floor the replayed configuration lists only the
    // stopped founder, and no voter it lists can vouch for the leader.
    open_member(&mut group, 3, seeds.clone(), None, false).await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    let stuck = applied_index(&group, 3).await;
    assert!(
        stuck.is_some_and(|index| index < admitted.index),
        "seed {seed}: learner applied {stuck:?} of {}",
        admitted.index
    );
    group.stop(3).await;
    // The daemon pins the same verified admission again on restart.
    open_member(&mut group, 3, seeds.clone(), Some(admitted), true).await;
    group.applied(3, admitted.index).await;
    // A restart past the admission follows its own configuration.
    group.stop(3).await;
    open_member(&mut group, 3, seeds, Some(admitted), true).await;
    group
        .node(leader)
        .propose(edit(501))
        .await
        .unwrap_or_else(|error| panic!("seed {seed}: edit after restart: {error:?}"));
    let after = group.node(leader).health().await.unwrap().last_applied;
    group.applied(3, after.unwrap()).await;
    group.close().await;
}
