//! VM dispatch support across a recovery epoch. The initial epoch's
//! capability certifies identities of that epoch only, so a recovery
//! epoch keeps it exactly as inherited and never counts it for its own
//! voters. Before its first membership entry the epoch's leader negotiates
//! support afresh and commits a capability of its own.

use super::*;
use crate::replication::{control_state, MembershipError, Peer};
use std::time::Duration;

/// The renewal policy with lease-aware membership, as the daemon can run
/// it. Without it the old epoch's pinned renewal roster fences every
/// membership change, as it does in the initial epoch.
struct LeaseAwareRenewalGate;

impl ConsensusGate for LeaseAwareRenewalGate {
    fn lease_aware_membership(&self) -> bool {
        true
    }

    fn requires_leader_proof(&self, command: &Command) -> bool {
        RenewalGate.requires_leader_proof(command)
    }

    fn is_renewal(&self, command: &Command) -> bool {
        RenewalGate.is_renewal(command)
    }

    fn renewal_execution_key(&self, command: &Command) -> Option<Uuid> {
        RenewalGate.renewal_execution_key(command)
    }

    fn retired_renewal_execution_key(&self, command: &Command) -> Option<Uuid> {
        RenewalGate.retired_renewal_execution_key(command)
    }
}

/// A member of `marker` under the lease-aware renewal policy.
fn gated(transport: Arc<dyn crate::replication::Transport>) -> ReplicationOptions {
    let mut options = ReplicationOptions::new(transport);
    options.gate = Arc::new(LeaseAwareRenewalGate);
    options
}

fn member(network: &MemoryNetwork, marker: StoreMarker) -> ReplicationOptions {
    gated(
        network
            .attach(PeerIdentity::from_marker(marker, 1))
            .unwrap(),
    )
}

/// The store's dispatch capabilities as JSON: the initial epoch's and each
/// recovery epoch's own, by epoch.
pub(in crate::recovery::tests) fn dispatch(
    db: &Connection,
) -> (serde_json::Value, serde_json::Value) {
    let state = serde_json::to_value(control_state(db).unwrap()).unwrap();
    (
        state["vm_dispatch"].clone(),
        state["recovery_dispatch"].clone(),
    )
}

pub(in crate::recovery::tests) fn renewal_history(db: &Connection) -> serde_json::Value {
    serde_json::to_value(crate::replication::renewal::history(db).unwrap()).unwrap()
}

/// Every hold a member of the recovery epoch must carry exactly as the old
/// epoch left it: the keyed grants, the renewal history and the initial
/// epoch's capability.
pub(in crate::recovery::tests) fn inherited(
    db: &Connection,
) -> (
    BTreeMap<Uuid, serde_json::Value>,
    serde_json::Value,
    serde_json::Value,
) {
    (keyed_grants(db), renewal_history(db), dispatch(db).0)
}

fn peer(identity: PeerIdentity) -> Peer {
    Peer {
        identity,
        addresses: Vec::new(),
    }
}

async fn wait_applied(store: &SqliteStore, index: u64) {
    store
        .raft
        .wait(Some(Duration::from_secs(30)))
        .applied_index_at_least(Some(index), "recovery learner catch-up")
        .await
        .unwrap();
}

pub(in crate::recovery::tests) async fn on_disk<T: Send + 'static>(
    store: &SqliteStore,
    read: impl FnOnce(&Connection) -> T + Send + 'static,
) -> T {
    store
        .database
        .run(move |handle| Ok(read(&handle.connection)))
        .await
        .unwrap()
}

/// [`member`] again once a stopped store's tasks let go of its identity.
async fn reattach(network: &MemoryNetwork, marker: StoreMarker) -> ReplicationOptions {
    let transport = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(transport) = network.attach(PeerIdentity::from_marker(marker, 1)) {
                break transport;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    gated(transport)
}

/// A store of the initial epoch with a real keyed protected grant and a
/// real dispatch activation publishes a recovery epoch. Its gated sole
/// voter cannot use the inherited capability and commits support of its
/// own before adding a genuinely empty, gated learner through Raft. Every
/// inherited hold stays exactly as the old epoch wrote it, and a relabelled
/// grant or capability is refused.
#[tokio::test]
async fn a_recovery_epoch_certifies_its_own_voters_before_an_empty_learner_joins() {
    let (candidate, sequence) = Survivor::renewed_with(true).await;
    let key = sequence.execution_generation();
    let old_leader = PeerIdentity::from_marker(candidate.local, 1);
    let frozen = Connection::open(&candidate.path).unwrap();
    let grants = keyed_grants(&frozen);
    assert_eq!(grants.keys().copied().collect::<Vec<_>>(), vec![key]);
    // The initial epoch activated dispatch through the ordinary path: one
    // capability for its exact voter and none of a recovery epoch.
    let (initial, none) = dispatch(&frozen);
    assert_eq!(
        initial["peers"],
        serde_json::json!({ old_leader.node_id.to_string(): old_leader })
    );
    assert!(none.is_null());
    drop(frozen);

    seed(&candidate).await;
    let receipt = publish_to(&candidate).await.unwrap();
    let marker = receipt.marker;
    assert_eq!(marker.epoch, 2);
    let path = publication_target(&candidate.path).unwrap();
    let published = Connection::open(&path).unwrap();
    assert_eq!(
        dispatch(&published),
        (initial.clone(), serde_json::Value::Null)
    );
    assert_eq!(keyed_grants(&published), grants);
    // The lone survivor's replayed log is the old epoch's: publication
    // compacts it, so Raft must start every new member from a snapshot.
    let purged: Option<LogId> = raft_state(&published, raft::PURGED).unwrap();
    assert_eq!(
        purged.map(|id| id.index + 1),
        Some(receipt.membership.index)
    );
    let entries: i64 = published
        .query_row("SELECT count(*) FROM raft_log", [], |row| row.get(0))
        .unwrap();
    assert_eq!(entries, 1);
    drop(published);

    let network = MemoryNetwork::new(9, Arc::new(TokioClock));
    let leader_identity = PeerIdentity::from_marker(marker, 1);
    let leader = SqliteStore::open_replicated(&path, marker, member(&network, marker))
        .await
        .unwrap();
    // The inherited capability names the old identity, never this epoch's.
    assert!(!leader.vm_dispatch_enabled().await.unwrap());
    leader.propose(crate::tests::edit(1)).await.unwrap();
    let holds = on_disk(&leader, inherited).await;
    assert_eq!(holds.0, grants);
    assert_eq!(holds.2, initial);

    // A genuinely empty learner of the recovery epoch under the renewal
    // policy, trusting only the leader as its seed.
    let joiner = StoreMarker {
        node_id: Uuid::from_u128(JOINER),
        ..marker
    };
    let joiner_identity = PeerIdentity::from_marker(joiner, 1);
    let directory = tempfile::tempdir().unwrap();
    let joiner_path = directory.path().join("store.db");
    let mut learner_options = member(&network, joiner);
    learner_options.seed_peers = vec![peer(leader_identity)];
    let learner = crate::recovery::create_learner(
        RecoveryEntry::Enabled,
        &joiner_path,
        joiner,
        learner_options,
    )
    .await
    .unwrap();

    // The sole voter must negotiate afresh: while its own transport cannot
    // carry dispatch, adding the learner is refused and nothing commits.
    let revision = leader.view().await.unwrap().committed.revision.unwrap();
    network.set_legacy_vm_peer(marker.node_id, true);
    assert_eq!(
        leader.add_learner(peer(joiner_identity), revision).await,
        Err(MembershipError::PolicyRefused)
    );
    assert_eq!(
        leader.view().await.unwrap().committed.revision,
        Some(revision)
    );
    assert_eq!(
        on_disk(&leader, dispatch).await,
        (initial.clone(), serde_json::Value::Null)
    );
    assert!(!leader.vm_dispatch_enabled().await.unwrap());

    // Negotiated, the epoch commits support for its own voter only, leaves
    // the inherited capability alone and adds the learner.
    network.set_legacy_vm_peer(marker.node_id, false);
    let added = leader
        .add_learner(peer(joiner_identity), revision)
        .await
        .unwrap();
    let (kept, own) = on_disk(&leader, dispatch).await;
    assert_eq!(kept, initial);
    assert_eq!(
        own["2"]["peers"],
        serde_json::json!({ marker.node_id.to_string(): leader_identity })
    );
    assert!(own["2"]["first"]["index"].as_u64().unwrap() > receipt.membership.index);
    assert!(own["2"]["first"]["index"].as_u64().unwrap() < added.index);
    assert_eq!(own.as_object().unwrap().len(), 1);
    assert!(leader.vm_dispatch_enabled().await.unwrap());

    // Raft sends the learner the snapshot and the log. It restores the
    // keyed grant against the ledger at the old epoch and holds the same
    // obligations, the inherited capability and the epoch's own.
    leader.propose(crate::tests::edit(2)).await.unwrap();
    let through = leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(&learner, through).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");
    let leader_holds = on_disk(&leader, inherited).await;
    assert_eq!(on_disk(&learner, inherited).await, leader_holds);
    assert_eq!(
        on_disk(&learner, dispatch).await,
        (initial.clone(), own.clone())
    );
    let restored = on_disk(&learner, keyed_grants).await;
    let command: Command = serde_json::from_value(restored[&key]["command"].clone()).unwrap();
    assert_eq!(renewal(&command), Some(&sequence.renewal));

    // A restart keeps all of it, and the learner catches up again.
    learner.shutdown().await.unwrap();
    let mut learner_options = reattach(&network, joiner).await;
    learner_options.seed_peers = vec![peer(leader_identity)];
    let learner = SqliteStore::open_replicated(&joiner_path, joiner, learner_options)
        .await
        .unwrap();
    assert_eq!(on_disk(&learner, inherited).await, leader_holds);
    leader.propose(crate::tests::edit(3)).await.unwrap();
    let through = leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(&learner, through).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");

    // Every image that relabels a grant or a capability is refused.
    let mut image = snapshot::build(&leader.database).await.unwrap();
    let limits = crate::SnapshotLimits::default();
    snapshot::validate(&mut image.snapshot, joiner, limits).unwrap();
    let key_field = key.to_string();
    let old_id = old_leader.node_id.to_string();
    let new_id = marker.node_id.to_string();
    type Forge<'a> = &'a dyn Fn(&mut serde_json::Value);
    let renewals = "invalid snapshot renewal history";
    let control = "invalid snapshot control state";
    let initial_first = initial["first"].clone();
    let cases: [(&str, Forge, &str); 8] = [
        (
            "grant retagged to the next epoch",
            &|h| {
                h["renewals"]["active"][&key_field]["authority"]["leader"]["epoch"] = 2.into();
            },
            renewals,
        ),
        (
            "old leader renewing a next-epoch execution",
            &|h| {
                *execution_epoch(&mut h["renewals"]["active"][&key_field]) = 2.into();
            },
            renewals,
        ),
        (
            "inherited capability retagged",
            &|h| {
                h["control"]["vm_dispatch"]["peers"][&old_id]["epoch"] = 2.into();
            },
            control,
        ),
        (
            "inherited capability filed as the epoch's own",
            &|h| {
                h["control"]["recovery_dispatch"]["2"] = h["control"]["vm_dispatch"].clone();
            },
            control,
        ),
        (
            "the epoch's own capability retagged",
            &|h| {
                h["control"]["recovery_dispatch"]["2"]["peers"][&new_id]["epoch"] = 1.into();
            },
            control,
        ),
        (
            "the epoch's own capability before its base",
            &|h| {
                h["control"]["recovery_dispatch"]["2"]["first"] = initial_first.clone();
            },
            control,
        ),
        (
            "the epoch's own capability filed under the initial epoch",
            &|h| {
                let own = h["control"]["recovery_dispatch"]["2"].take();
                h["control"]["recovery_dispatch"] = serde_json::json!({ "1": own });
            },
            control,
        ),
        (
            "a capability of an epoch not yet entered",
            &|h| {
                let own = h["control"]["recovery_dispatch"]["2"].clone();
                h["control"]["recovery_dispatch"]["3"] = own;
            },
            control,
        ),
    ];
    for (case, forge, refusal) in cases {
        let mut forged = snapshot::rewrite_test_header(&mut image.snapshot, joiner, forge);
        assert_eq!(
            snapshot::validate(&mut forged, joiner, limits)
                .err()
                .map(|error| error.to_string())
                .as_deref(),
            Some(refusal),
            "{case}"
        );
    }

    learner.shutdown().await.unwrap();
    leader.shutdown().await.unwrap();
}
