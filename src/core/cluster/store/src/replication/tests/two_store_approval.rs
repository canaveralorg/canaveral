//! Proof 8 on stores whose recovery premises come from real replication
//! (D119, D120, D123, D124).
//!
//! Four replicated stores grow from one bootstrap in the daemon's order. The
//! bootstrap control node publishes its control CA. Each joining control
//! node enrols with a join token, is activated with its own control CA and
//! is then admitted through the managed learner admission, which checks
//! that row under the control-eligibility effect. One managed voter
//! transition makes all four voters. The operator registers the recovery
//! public key through an ordinary command, so every store mirrors the
//! applied record into its own durable copy. Raft then stops cleanly on the
//! four separate store files. Two survive: each reads its own committed
//! voter configuration and recovery key and takes in its own signed
//! approval for exactly that configuration, and the higher survivor
//! converts to the lower candidate, which publishes once. Nothing in the
//! survivors' roster, membership, node rows or key is planted.
//!
//! Stand-ins: the test-only [`RecoveryEntry::Enabled`] gate, a deterministic
//! fixture signing key in place of the operator's offline key, fixture
//! control CAs, leaf pins, mesh keys and certificate fingerprints, the
//! in-memory network and test gate of the replication fixture, the fixture
//! domain effect, the seed's clock samples, and caller-asserted
//! authentication of the survivors to each other in place of an
//! authenticated link. All four stores run in one process.

use super::*;
use crate::database::{raft_state, Database, OpenMode};
use crate::recovery::{
    collected_receipts, intake, local_recovery_key, prepare_seed, publication_target, publish,
    record_receipt, CandidateProof, Receipt, RecoveryEntry, RecoveryTiming, ReplayGate,
    SurrenderError,
};
use crate::tests::{
    command, initialise, operator,
    recovery_key::{assert_no_private_material, key_pair, register},
};
use canaveral_domain::{
    Command, NodeActor, RecoveryApproval, RecoveryLogPosition, SignedRecoveryApproval,
};
use ed25519_dalek::{Signer as _, SigningKey};

/// The survivors' wall clock, in Unix seconds.
const NOW: u64 = 1_800_000_000;
const EFFECT: &str = "test-control-role/1";

/// The daemon's control rules under a fixture version: a learner must be an
/// active control node of the same incarnation carrying the admitted CA, and
/// removal clears the control role and CA of the exact incarnation.
struct ControlEffect;

impl MembershipDomainEffect for ControlEffect {
    fn version(&self) -> &str {
        EFFECT
    }

    fn eligible_learner(
        &self,
        node: Option<&canaveral_domain::Node>,
        peer: &Peer,
        ca: &canaveral_domain::PublicControlCa,
        _: Option<&[u8]>,
    ) -> bool {
        node.is_some_and(|node| {
            node.cluster.state == canaveral_domain::NodeState::Active
                && node.cluster.incarnation == peer.identity.incarnation
                && node.cluster.roles.control
                && node.cluster.control_ca.as_ref() == Some(ca)
        })
    }

    fn remove_control_authority(
        &self,
        rows: &mut dyn canaveral_domain::persistence::Transaction,
        identity: PeerIdentity,
        _: LogPosition,
    ) -> StorageResult<()> {
        canaveral_domain::remove_control_authority(
            rows,
            canaveral_domain::NodeActor {
                node_id: identity.node_id,
                incarnation: identity.incarnation,
            },
        )
    }
}

fn effect() -> Arc<dyn MembershipDomainEffect> {
    Arc::new(ControlEffect)
}

/// The control CA of `index`. The fixture signs a fresh certificate on each
/// call, so each node's CA is made once and every command reuses it.
fn ca(index: usize) -> canaveral_domain::PublicControlCa {
    static CAS: std::sync::OnceLock<Vec<canaveral_domain::PublicControlCa>> =
        std::sync::OnceLock::new();
    CAS.get_or_init(|| (0..4).map(control_ca).collect())[index].clone()
}

/// The fixture mesh key of `index`.
fn mesh_key(index: usize) -> String {
    format!("approval-mesh-key-{index}")
}

fn accepted(outcome: canaveral_domain::Outcome) {
    assert!(
        !matches!(
            outcome,
            canaveral_domain::Outcome::V1(canaveral_domain::Applied::Rejected(_))
        ),
        "{outcome:?}"
    );
}

/// The bootstrap control node enrols control node `index` through a join
/// token and activates it with its own control CA, as the daemon does
/// before it asks the store to admit the node.
async fn enrol_control(store: &SqliteStore, controller: NodeActor, index: usize) {
    use canaveral_domain::{Actor, ControlCaIssuer, Mutation, NodeRoles};
    let base = 62_000 + 10 * index as u64;
    let token_id = Uuid::from_u128(u128::from(base));
    let verifier =
        serde_json::from_value(serde_json::to_value([token_id.into_bytes(); 2].concat()).unwrap())
            .unwrap();
    accepted(
        store
            .propose(command(
                operator(),
                base,
                None,
                Mutation::CreateJoinToken {
                    id: token_id,
                    verifier,
                    ttl_seconds: Some(60),
                    name: None,
                    roles: Some(NodeRoles {
                        control: true,
                        host: BTreeSet::new(),
                    }),
                },
            ))
            .await
            .unwrap(),
    );
    let Command::V2(initial) = initialise(store.identity());
    let Mutation::Initialise { inventory, .. } = initial.mutation else {
        unreachable!();
    };
    let node = NodeActor {
        node_id: Uuid::from_u128(100 + index as u128),
        incarnation: 1,
    };
    accepted(
        store
            .propose(command(
                Actor::Join(verifier),
                base + 1,
                None,
                Mutation::EnrolNode {
                    node_id: node.node_id,
                    previous_incarnation: None,
                    name: format!("Control {index}"),
                    inventory,
                    mesh_public_key: mesh_key(index),
                    enrolment_public_key: None,
                    endpoints: Vec::new(),
                },
            ))
            .await
            .unwrap(),
    );
    accepted(
        store
            .propose(command(
                Actor::Node(controller),
                base + 2,
                None,
                Mutation::ActivateNode {
                    node,
                    certificate_fingerprint: format!("approval-leaf-{index}"),
                    certificate_issuer: ControlCaIssuer {
                        node_id: controller.node_id,
                        ca_fingerprint: ca(0).fingerprint().to_owned(),
                    },
                    control_ca: Some(ca(index)),
                },
            ))
            .await
            .unwrap(),
    );
}

/// Four voters grown from one bootstrap through the domain enrolment, the
/// managed learner admission and one managed voter transition, every store
/// running the control effect.
async fn grow(seed: u64) -> Group {
    let mut group = Group::empty(seed, 4, GateMode::Test, true, tempfile::tempdir().unwrap());
    let options = |group: &Group, index: usize| {
        let mut options = group.options(index);
        options.membership_domain_effect = Some(effect());
        if index == 0 {
            options.bootstrap_ca = Some(ca(0));
        }
        options
    };
    let first = SqliteStore::create_replicated(
        group.path(0),
        StartupOptions {
            identity: OpenOptions::default(),
            compaction: CompactionOptions {
                entries: None,
                bytes: None,
                retained_entries: 0,
            },
        },
        options(&group, 0),
    )
    .await
    .unwrap();
    crate::tests::bootstrap(&first).await;
    group.nodes[0] = Some(first);
    let controller = NodeActor {
        node_id: group.id(0),
        incarnation: 1,
    };
    accepted(
        group
            .node(0)
            .propose(command(
                canaveral_domain::Actor::Node(controller),
                61_999,
                None,
                canaveral_domain::Mutation::PublishControlCa {
                    node: controller,
                    ca: ca(0),
                    enrolment_public_key: None,
                },
            ))
            .await
            .unwrap(),
    );
    for index in 1..4 {
        if index == 1 {
            // The admission reads the enrolled row: a node not yet
            // activated with its CA is refused.
            let revision = group
                .node(0)
                .view()
                .await
                .unwrap()
                .effective
                .revision
                .unwrap();
            let refused = group
                .node(0)
                .prepare_membership(MembershipIntent {
                    operation_id: Uuid::from_u128(6_200),
                    expected_revision: revision,
                    change: MembershipChange::AddLearner {
                        peer: group.peer(1),
                        ca: ca(1),
                        leaf_spki: Some(test_leaf_pin(1)),
                        endpoints: vec!["127.0.0.1:871".parse().unwrap()],
                    },
                })
                .await;
            assert_eq!(refused.err(), Some(MembershipError::PolicyRefused));
        }
        enrol_control(group.node(0), controller, index).await;
        let learner = SqliteStore::create_replicated_learner(
            group.path(index),
            group.marker(index),
            options(&group, index),
        )
        .await
        .unwrap();
        let revision = group
            .node(0)
            .view()
            .await
            .unwrap()
            .effective
            .revision
            .unwrap();
        let intent = MembershipIntent {
            operation_id: Uuid::from_u128(6_200 + index as u128),
            expected_revision: revision,
            change: MembershipChange::AddLearner {
                peer: group.peer(index),
                ca: ca(index),
                leaf_spki: Some(test_leaf_pin(index)),
                endpoints: vec![format!("127.0.0.1:87{index}").parse().unwrap()],
            },
        };
        group
            .node(0)
            .prepare_membership(intent.clone())
            .await
            .unwrap();
        let admitted = apply_test_membership(group.node(0), intent.operation_id, revision)
            .await
            .unwrap()
            .position
            .index;
        group.nodes[index] = Some(learner);
        group.applied(index, admitted).await;
    }
    let revision = group
        .node(0)
        .view()
        .await
        .unwrap()
        .effective
        .revision
        .unwrap();
    let intent = MembershipIntent {
        operation_id: Uuid::from_u128(6_210),
        expected_revision: revision,
        change: MembershipChange::Transition {
            voters: group.ids(&[0, 1, 2, 3]),
            departing: BTreeMap::new(),
        },
    };
    group
        .node(0)
        .prepare_membership(intent.clone())
        .await
        .unwrap();
    let promoted = apply_test_membership(group.node(0), intent.operation_id, revision)
        .await
        .unwrap()
        .position
        .index;
    for index in 0..4 {
        group.applied(index, promoted).await;
    }
    group
}

/// The node rows of a stopped store.
fn nodes(path: &std::path::Path) -> BTreeMap<Uuid, canaveral_domain::Node> {
    use canaveral_domain::{
        persistence::{Reader as _, Record},
        Collection, Resource,
    };
    let db = rusqlite::Connection::open(path).unwrap();
    let rows = crate::records::Rows::new(&db, None);
    let mut nodes = BTreeMap::new();
    let mut after = None;
    loop {
        let page = rows.objects(Collection::Nodes, after, 128).unwrap();
        let Some((last, _)) = page.last() else {
            return nodes;
        };
        after = Some(last.id);
        for (_, record) in page {
            if let Record::Resource(Resource::Node(node)) = record {
                nodes.insert(node.id, node);
            }
        }
    }
}

fn fences(path: &std::path::Path) -> canaveral_domain::MeshFences {
    let db = rusqlite::Connection::open(path).unwrap();
    canaveral_domain::persistence::mesh_fences(&crate::records::Rows::new(&db, None)).unwrap()
}

/// The ordinary replay policy, without live signing.
struct ReplayPolicy;
impl ConsensusGate for ReplayPolicy {}

/// One survivor's stopped store and what it holds durably.
struct Frozen {
    path: std::path::PathBuf,
    local: StoreMarker,
    membership: crate::raft::Membership,
}

impl Frozen {
    fn read(group: &Group, index: usize) -> Self {
        let path = group.path(index);
        let membership = raft_state(
            &rusqlite::Connection::open(&path).unwrap(),
            crate::raft::MEMBERSHIP,
        )
        .unwrap()
        .unwrap();
        Self {
            path,
            local: group.marker(index),
            membership,
        }
    }

    fn voters(&self) -> BTreeSet<Uuid> {
        let configs = self.membership.get_joint_config();
        assert_eq!(configs.len(), 1, "a stable, not a joint, configuration");
        configs[0].clone()
    }

    fn activation(&self) -> RecoveryLogPosition {
        let id = self.membership.log_id().unwrap();
        let position = LogPosition::from_log_id(&id);
        RecoveryLogPosition {
            term: position.term,
            leader: position.leader,
            index: position.index,
        }
    }
}

/// An approval for the survivors' own committed configuration.
fn approval(
    frozen: &Frozen,
    candidate: Uuid,
    lost: &BTreeSet<Uuid>,
    nonce: u128,
) -> RecoveryApproval {
    RecoveryApproval {
        installation_id: frozen.local.installation_id,
        epoch: frozen.local.epoch,
        new_epoch: frozen.local.epoch + 1,
        candidate,
        activation: frozen.activation(),
        voters: frozen.voters(),
        lost: lost.clone(),
        lost_hosts: BTreeSet::new(),
        created_at: NOW - 10,
        expires_at: NOW + 600,
        nonce: Uuid::from_u128(nonce),
    }
}

fn sign(key: &SigningKey, approval: RecoveryApproval) -> SignedRecoveryApproval {
    let signature = key
        .sign(&canaveral_domain::approval_message(&approval))
        .to_bytes();
    SignedRecoveryApproval {
        approval,
        signature,
    }
}

async fn take(
    frozen: &Frozen,
    signed: &SignedRecoveryApproval,
    candidate: Option<(&Frozen, &Receipt)>,
) -> Result<Receipt, SurrenderError> {
    intake(
        RecoveryEntry::Enabled,
        &frozen.path,
        frozen.local,
        signed.clone(),
        candidate.map(|(candidate, receipt)| CandidateProof {
            authenticated_candidate: candidate.local,
            receipt: receipt.clone(),
        }),
        NOW,
    )
    .await
}

/// The ordinary entry refuses a surrendered old voter and changes nothing.
async fn assert_old_epoch_refused(group: &Group, index: usize) {
    let path = group.path(index);
    let before = std::fs::read(&path).unwrap();
    let options = group.restart_options(index).await;
    assert_eq!(
        SqliteStore::open_replicated(&path, group.marker(index), options)
            .await
            .err(),
        Some(crate::OpenError::RecoverySurrendered)
    );
    assert_eq!(
        Database::open(
            path.clone(),
            OpenMode::Existing(group.marker(index).into()),
            true
        )
        .err(),
        Some(crate::OpenError::RecoverySurrendered)
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// Start the published store of the recovery epoch on a network of its own.
async fn start_epoch(path: &std::path::Path, marker: StoreMarker) -> SqliteStore {
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let options = ReplicationOptions::new(
        network
            .attach(PeerIdentity::from_marker(marker, 1))
            .unwrap(),
    );
    SqliteStore::open_replicated(path, marker, options)
        .await
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn two_of_four_stores_from_real_admissions_approve_one_candidate() {
    let seed = review_seed(620);
    println!("seed {seed}: two of four stores grown through managed admission");
    let mut group = grow(seed).await;
    let leader = group.leader(usize::MAX).await;
    let committed = group.node(leader).view().await.unwrap().committed;
    assert_eq!(committed.voter_sets, vec![group.ids(&[0, 1, 2, 3])]);

    // The operator registers the installation key while the cluster is
    // healthy; a follower forwards it and every store mirrors the record.
    let key = key_pair(31);
    let follower = (leader + 1) % 4;
    assert_eq!(
        group
            .node(follower)
            .propose(register(6_200, &key))
            .await
            .unwrap(),
        canaveral_domain::Outcome::V1(canaveral_domain::Applied::Empty)
    );
    group.converge(leader).await;
    for index in 0..4 {
        group.stop(index).await;
    }

    // Survivors 0 and 1; 2 and 3 are the operator's lost voters.
    let (lower, higher) = (Frozen::read(&group, 0), Frozen::read(&group, 1));
    let lost = group.ids(&[2, 3]);
    let before = nodes(&lower.path);
    for frozen in [&lower, &higher] {
        assert_eq!(frozen.voters(), group.ids(&[0, 1, 2, 3]));
        assert_eq!(frozen.membership, lower.membership);
        // The rows the enrolment wrote: four active control nodes, each
        // with the CA the managed admission trusted and its own mesh key.
        let rows = nodes(&frozen.path);
        assert_eq!(rows, before);
        for index in 0..4 {
            let row = &rows[&group.id(index)];
            assert_eq!(row.cluster.state, canaveral_domain::NodeState::Active);
            assert!(row.cluster.roles.control);
            assert_eq!(row.cluster.control_ca, Some(ca(index)));
            assert_eq!(row.cluster.incarnation, 1);
            if index > 0 {
                assert_eq!(row.cluster.identity.mesh_public_key, mesh_key(index));
            }
        }
        assert!(fences(&frozen.path).revocations.is_empty());
        let local = local_recovery_key(&frozen.path, frozen.local)
            .await
            .unwrap()
            .expect("the applied key record is mirrored locally");
        assert_eq!(
            (local.public_key, local.revision),
            (key.verifying_key().to_bytes(), 1)
        );
    }

    // Simultaneous approvals, one naming each survivor, both signed for
    // the configuration the survivors committed.
    let chosen = sign(&key, approval(&lower, lower.local.node_id, &lost, 801));
    let competing = sign(&key, approval(&higher, higher.local.node_id, &lost, 802));
    let higher_pledge = take(&higher, &competing, None).await.unwrap();
    assert_eq!(higher_pledge.intent.candidate, higher.local.node_id);
    let lower_pledge = take(&lower, &chosen, None).await.unwrap();
    assert_eq!(lower_pledge.intent.candidate, lower.local.node_id);
    // Converged logs: both survivors froze at the same last entry.
    assert_eq!(lower_pledge.last_log, higher_pledge.last_log);

    // D120: the higher survivor converts to the lower candidate.
    let converted = take(&higher, &chosen, Some((&lower, &lower_pledge)))
        .await
        .unwrap();
    assert_eq!(
        converted,
        Receipt {
            intent: lower_pledge.intent.clone(),
            ..higher_pledge.clone()
        }
    );
    // A restart replays the same reply.
    assert_eq!(
        take(&higher, &chosen, Some((&lower, &lower_pledge))).await,
        Ok(converted.clone())
    );

    // Both old voters refuse the ordinary entry.
    assert_old_epoch_refused(&group, 0).await;
    assert_old_epoch_refused(&group, 1).await;

    // The competing intent never proceeds.
    assert_eq!(
        take(&higher, &competing, None).await,
        Err(SurrenderError::ApprovalReplayed)
    );
    assert_eq!(
        take(&lower, &competing, Some((&higher, &higher_pledge))).await,
        Err(SurrenderError::AlreadySurrendered)
    );
    assert_eq!(
        collected_receipts(&higher.path, higher.local).await,
        Err(SurrenderError::ReceiptMismatch)
    );

    // The lower candidate collects once, idempotently.
    let expected = [lower_pledge.clone(), converted.clone()];
    for _ in 0..2 {
        assert_eq!(
            record_receipt(&lower.path, lower.local, higher.local, converted.clone())
                .await
                .unwrap(),
            expected
        );
    }

    // Equal frozen logs select the lower survivor's own image.
    let mut prepared = prepare_seed(
        &lower.path,
        lower.local,
        &lower.path,
        ReplayGate {
            selected: PeerIdentity::from_marker(lower.local, 1),
            policy: Arc::new(ReplayPolicy),
        },
        RecoveryTiming {
            ordinary_wait_ns: 10,
            certified_hold_ns: 20,
            slow_host_ppm: 1_000_000,
            fast_controller_ppm: 1_000_000,
            maintenance_stop_tail_ns: 2,
        },
        0,
    )
    .await
    .unwrap();
    let sample = |elapsed_nanos| {
        Some(RenewalInstant {
            origin: Uuid::from_u128(1),
            elapsed_nanos,
        })
    };
    assert_eq!(prepared.journal(sample(0)).await.unwrap(), None);
    let seeded = prepared.journal(sample(10)).await.unwrap().unwrap();
    assert_eq!(seeded.selected.local, lower.local);

    // The candidate publishes once, under the effect version its log recorded.
    let published = publish(RecoveryEntry::Enabled, &lower.path, lower.local, effect())
        .await
        .unwrap();
    assert_eq!(published.domain_effect, EFFECT);
    assert_eq!(published.marker.epoch, lower.local.epoch + 1);
    assert_eq!(
        publish(RecoveryEntry::Enabled, &lower.path, lower.local, effect()).await,
        Ok(published.clone())
    );
    assert_eq!(
        publish(RecoveryEntry::Enabled, &higher.path, higher.local, effect()).await,
        Err(SurrenderError::ReceiptMismatch)
    );
    let target = publication_target(&lower.path).unwrap();

    // Only the candidate keeps control authority, and both lost voters'
    // enrolled mesh keys are revoked at the one cut of the new roster.
    let after = nodes(&target);
    for index in 0..4 {
        let row = &after[&group.id(index)];
        assert_eq!(row.cluster.roles.control, index == 0, "node {index}");
        assert_eq!(
            row.cluster.control_ca,
            (index == 0).then(|| ca(0)),
            "node {index}"
        );
    }
    let cut: Vec<_> = fences(&target)
        .revocations
        .into_iter()
        .map(|(revision, fence)| {
            assert_eq!(revision.index, published.membership.index);
            (fence.target.node_id, fence.public_key)
        })
        .collect();
    assert_eq!(
        cut,
        vec![(group.id(2), mesh_key(2)), (group.id(3), mesh_key(3))]
    );

    // The sole voter restarts, and keeps the installation key.
    for _ in 0..2 {
        let store = start_epoch(&target, published.marker).await;
        assert!(store.is_sole_voter().await.unwrap());
        store.shutdown().await.unwrap();
    }
    let kept = local_recovery_key(&target, published.marker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.public_key, key.verifying_key().to_bytes());
    assert_old_epoch_refused(&group, 0).await;
    assert_old_epoch_refused(&group, 1).await;
    assert_no_private_material(group.directory.path(), &[&key]);
}
