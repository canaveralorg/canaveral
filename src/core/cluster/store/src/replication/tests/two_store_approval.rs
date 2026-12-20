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
//! four separate store files. Each of the four reads back the same key and
//! committed configuration. Two survive: the manifest the operator approves
//! comes from their own committed voter configuration, each of the four
//! mirrored keys verifies both signed approvals offline, each survivor
//! takes in its own approval, and the higher survivor converts to the lower
//! candidate, which publishes once and boots the recovery epoch under its
//! own node ID. Nothing in the survivors' roster, membership, node rows or
//! key is planted.
//!
//! The default test signs with a deterministic fixture key in process. The
//! ignored CLI test runs the same proof with approvals signed by an
//! explicitly provided build of this repository's `canaveral` CLI, through
//! the ordinary `recovery-key approve` command, with a disposable key
//! generated for the run and the survivors' wall clock.
//!
//! Stand-ins: the test-only [`RecoveryEntry::Enabled`] gate, the fixture or
//! disposable key in place of the operator's offline key, fixture control
//! CAs, leaf pins, mesh keys and certificate fingerprints, the in-memory
//! network and test gate of the replication fixture, the fixture domain
//! effect, the seed's clock samples, and caller-asserted authentication of
//! the survivors to each other in place of an authenticated link. All four
//! stores run in one process.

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
        let local = Database::open(
            path.clone(),
            OpenMode::Existing(group.marker(index).into()),
            true,
        )
        .unwrap()
        .marker();
        assert_eq!(local, group.marker(index));
        let membership = raft_state(
            &rusqlite::Connection::open(&path).unwrap(),
            crate::raft::MEMBERSHIP,
        )
        .unwrap()
        .unwrap();
        Self {
            path,
            local,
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

/// What the survivors' committed state lets the operator approve: the
/// stable voter roster and its activation entry, read from a stopped store,
/// with the candidate and the lost voters the operator names. It is the
/// manifest `canaveral recovery-key approve` signs.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Manifest {
    installation_id: Uuid,
    epoch: u64,
    candidate: Uuid,
    activation: RecoveryLogPosition,
    voters: BTreeSet<Uuid>,
    lost: BTreeSet<Uuid>,
}

impl Manifest {
    fn of(frozen: &Frozen, candidate: Uuid, lost: &BTreeSet<Uuid>) -> Self {
        Self {
            installation_id: frozen.local.installation_id,
            epoch: frozen.local.epoch,
            candidate,
            activation: frozen.activation(),
            voters: frozen.voters(),
            lost: lost.clone(),
        }
    }

    /// The manifest as the CLI reads it.
    #[cfg(unix)]
    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "installationId": self.installation_id,
            "epoch": self.epoch,
            "candidate": self.candidate,
            "activation": self.activation,
            "voters": self.voters,
            "lost": self.lost,
            "lostHosts": [],
        })
    }

    /// The approval the fixture key signs, at the fixed clock.
    fn approval(&self, nonce: u128) -> RecoveryApproval {
        RecoveryApproval {
            installation_id: self.installation_id,
            epoch: self.epoch,
            new_epoch: self.epoch + 1,
            candidate: self.candidate,
            activation: self.activation,
            voters: self.voters.clone(),
            lost: self.lost.clone(),
            lost_hosts: BTreeSet::new(),
            created_at: NOW - 10,
            expires_at: NOW + 600,
            nonce: Uuid::from_u128(nonce),
        }
    }

    /// Whether `approval` binds exactly this manifest and the next epoch.
    fn bound_by(&self, approval: &RecoveryApproval) -> bool {
        approval.installation_id == self.installation_id
            && approval.epoch == self.epoch
            && approval.new_epoch == self.epoch + 1
            && approval.candidate == self.candidate
            && approval.activation == self.activation
            && approval.voters == self.voters
            && approval.lost == self.lost
            && approval.lost_hosts.is_empty()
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

/// Who signs the operator's approvals.
enum Approver {
    /// The fixture key, in process, at the fixed clock [`NOW`].
    Fixture,
    /// An explicitly provided build of this repository's `canaveral` CLI,
    /// with a disposable key generated for the run, at the wall clock.
    #[cfg(unix)]
    Cli(cli::Binary),
}

impl Approver {
    fn key(&self) -> SigningKey {
        match self {
            Self::Fixture => key_pair(31),
            #[cfg(unix)]
            Self::Cli(_) => cli::disposable_key(),
        }
    }

    /// One signed approval for each manifest, and the survivors' clock, in
    /// Unix seconds, at which they take them in.
    fn sign(
        &self,
        key: &SigningKey,
        manifests: &[&Manifest],
    ) -> (Vec<SignedRecoveryApproval>, u64) {
        match self {
            Self::Fixture => (
                manifests
                    .iter()
                    .zip(801..)
                    .map(|(manifest, nonce)| sign(key, manifest.approval(nonce)))
                    .collect(),
                NOW,
            ),
            #[cfg(unix)]
            Self::Cli(binary) => binary.approve(key, manifests),
        }
    }

    /// Assert equality. Only the fixture's synthetic approvals and receipts
    /// may appear in a failure message.
    #[track_caller]
    fn same<T: PartialEq + std::fmt::Debug>(&self, left: &T, right: &T, what: &str) {
        match self {
            Self::Fixture => assert_eq!(left, right, "{what}"),
            #[cfg(unix)]
            Self::Cli(_) => assert!(left == right, "{what} differs"),
        }
    }
}

async fn take(
    frozen: &Frozen,
    signed: &SignedRecoveryApproval,
    candidate: Option<(&Frozen, &Receipt)>,
    now: u64,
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
        now,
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

/// Proof 8 on two of four stores grown through real admission, taking in the
/// approvals `approver` signs for the survivors' committed manifest.
async fn approve_one_candidate(seed: u64, approver: Approver) {
    let mut group = grow(seed).await;
    let leader = group.leader(usize::MAX).await;
    let committed = group.node(leader).view().await.unwrap().committed;
    assert_eq!(committed.voter_sets, vec![group.ids(&[0, 1, 2, 3])]);

    // The operator registers the installation key while the cluster is
    // healthy; a follower forwards it and every store mirrors the record.
    let key = approver.key();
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

    // Each of the four stopped stores holds the same committed roster, the
    // rows the enrolment wrote and its own mirror of the key.
    let stores: Vec<_> = (0..4).map(|index| Frozen::read(&group, index)).collect();
    let before = nodes(&stores[0].path);
    let mut mirrors = Vec::new();
    for (store, frozen) in stores.iter().enumerate() {
        assert_eq!(frozen.voters(), group.ids(&[0, 1, 2, 3]), "store {store}");
        assert_eq!(frozen.membership, stores[0].membership, "store {store}");
        // Four active control nodes, each with the CA the managed admission
        // trusted and its own mesh key.
        let rows = nodes(&frozen.path);
        assert_eq!(rows, before, "store {store}");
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
            .unwrap_or_else(|| panic!("store {store} mirrors no recovery key"));
        assert!(
            (local.public_key, local.revision) == (key.verifying_key().to_bytes(), 1),
            "store {store} mirrors another recovery key"
        );
        mirrors.push(local.public_key);
    }

    // Survivors 0 and 1; 2 and 3 are the operator's lost voters. The
    // manifests come from each survivor's own committed state and differ
    // only in the candidate.
    let (lower, higher) = (&stores[0], &stores[1]);
    let lost = group.ids(&[2, 3]);
    let chosen_manifest = Manifest::of(lower, lower.local.node_id, &lost);
    let competing_manifest = Manifest::of(higher, higher.local.node_id, &lost);
    assert_eq!(
        Manifest {
            candidate: lower.local.node_id,
            ..competing_manifest.clone()
        },
        chosen_manifest
    );

    // Simultaneous approvals, one naming each survivor.
    let (signed, now) = approver.sign(&key, &[&chosen_manifest, &competing_manifest]);
    let Ok([chosen, competing]) = <[_; 2]>::try_from(signed) else {
        panic!("one approval for each manifest");
    };
    assert!(chosen.approval.nonce != competing.approval.nonce);
    // Offline: every store's mirrored key verifies each approval exactly as
    // signed, and none verifies it with the candidate changed.
    for (signed, manifest) in [
        (&chosen, &chosen_manifest),
        (&competing, &competing_manifest),
    ] {
        assert!(
            manifest.bound_by(&signed.approval),
            "the approval for {} binds another manifest",
            manifest.candidate
        );
        assert_eq!(
            signed.approval.window(now),
            canaveral_domain::ApprovalWindow::Valid
        );
        let mut altered = signed.clone();
        altered.approval.candidate = group.id(2);
        for (store, mirror) in mirrors.iter().enumerate() {
            assert!(
                canaveral_domain::verify_approval(mirror, signed),
                "store {store}'s mirrored key refuses the approval"
            );
            assert!(
                !canaveral_domain::verify_approval(mirror, &altered),
                "store {store}'s mirrored key accepts an altered approval"
            );
        }
    }

    let higher_pledge = take(higher, &competing, None, now).await.unwrap();
    assert_eq!(higher_pledge.intent.candidate, higher.local.node_id);
    let lower_pledge = take(lower, &chosen, None, now).await.unwrap();
    assert_eq!(lower_pledge.intent.candidate, lower.local.node_id);
    // Converged logs: both survivors froze at the same last entry.
    assert_eq!(lower_pledge.last_log, higher_pledge.last_log);

    // D120: the higher survivor converts to the lower candidate.
    let converted = take(higher, &chosen, Some((lower, &lower_pledge)), now)
        .await
        .unwrap();
    approver.same(
        &converted,
        &Receipt {
            intent: lower_pledge.intent.clone(),
            ..higher_pledge.clone()
        },
        "the converted receipt",
    );
    // A restart replays the same reply.
    approver.same(
        &take(higher, &chosen, Some((lower, &lower_pledge)), now).await,
        &Ok(converted.clone()),
        "the replayed conversion",
    );

    // Both old voters refuse the ordinary entry.
    assert_old_epoch_refused(&group, 0).await;
    assert_old_epoch_refused(&group, 1).await;

    // The competing intent never proceeds.
    approver.same(
        &take(higher, &competing, None, now).await,
        &Err(SurrenderError::ApprovalReplayed),
        "the competing approval on the converted survivor",
    );
    approver.same(
        &take(lower, &competing, Some((higher, &higher_pledge)), now).await,
        &Err(SurrenderError::AlreadySurrendered),
        "a conversion of the candidate",
    );
    approver.same(
        &collected_receipts(&higher.path, higher.local).await,
        &Err(SurrenderError::ReceiptMismatch),
        "collection on the converted survivor",
    );

    // The lower candidate collects once, idempotently.
    let expected = [lower_pledge.clone(), converted.clone()];
    for _ in 0..2 {
        approver.same(
            &record_receipt(&lower.path, lower.local, higher.local, converted.clone())
                .await
                .unwrap(),
            &expected,
            "the collected receipts",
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
    assert!(prepared.journal(sample(0)).await.unwrap().is_none());
    let seeded = prepared.journal(sample(10)).await.unwrap().unwrap();
    assert_eq!(seeded.selected.local, lower.local);

    // The candidate publishes once, under the effect version its log
    // recorded, and the recovery epoch boots under the approved candidate.
    let published = publish(RecoveryEntry::Enabled, &lower.path, lower.local, effect())
        .await
        .unwrap();
    assert_eq!(published.domain_effect, EFFECT);
    assert_eq!(published.marker.epoch, lower.local.epoch + 1);
    assert_eq!(
        published.marker.installation_id,
        chosen.approval.installation_id
    );
    assert_eq!(published.marker.node_id, chosen.approval.candidate);
    assert_eq!(published.seed.boot_node_id, chosen.approval.candidate);
    assert_eq!(
        published.seed.selected.intent.candidate,
        chosen.approval.candidate
    );
    assert!(published.seed.selected.intent.approval_id == chosen.approval.nonce);
    approver.same(
        &publish(RecoveryEntry::Enabled, &lower.path, lower.local, effect()).await,
        &Ok(published.clone()),
        "a second publication",
    );
    assert!(matches!(
        publish(RecoveryEntry::Enabled, &higher.path, higher.local, effect()).await,
        Err(SurrenderError::ReceiptMismatch)
    ));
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

    // The sole voter restarts under the candidate's ID, and keeps the
    // installation key.
    for _ in 0..2 {
        let store = start_epoch(&target, published.marker).await;
        assert!(store.is_sole_voter().await.unwrap());
        assert_eq!(store.identity().node_id, chosen.approval.candidate);
        store.shutdown().await.unwrap();
    }
    let kept = local_recovery_key(&target, published.marker)
        .await
        .unwrap()
        .unwrap();
    assert!(kept.public_key == key.verifying_key().to_bytes());
    assert_old_epoch_refused(&group, 0).await;
    assert_old_epoch_refused(&group, 1).await;
    assert_no_private_material(group.directory.path(), &[&key]);
}

#[tokio::test(start_paused = true)]
async fn two_of_four_stores_from_real_admissions_approve_one_candidate() {
    let seed = review_seed(620);
    println!("seed {seed}: two of four stores grown through managed admission");
    approve_one_candidate(seed, Approver::Fixture).await;
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
#[ignore = "requires CANAVERAL_TEST_CLI, the absolute path of a canaveral CLI matching this checkout's version"]
async fn two_of_four_stores_approve_one_candidate_signed_by_the_cli() {
    let binary = cli::Binary::provided();
    let seed = review_seed(621);
    println!("seed {seed}: two of four stores approved through the provided CLI");
    approve_one_candidate(seed, Approver::Cli(binary)).await;
}

/// The operator's side of the ignored test: the provided CLI signs each
/// manifest with `recovery-key approve`, offline, as on the operator's
/// machine. Every file it reads or writes is in a private temporary
/// directory, each run is bounded and its child is killed and reaped if the
/// test fails, and nothing it prints is echoed except a refusal.
#[cfg(unix)]
mod cli {
    use super::{assert_no_private_material, Manifest};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use canaveral_domain::SignedRecoveryApproval;
    use ed25519_dalek::SigningKey;
    use std::{
        ffi::OsStr,
        fs,
        io::Write as _,
        os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
        path::{Path, PathBuf},
        process::{Child, Command, Output, Stdio},
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };
    use uuid::Uuid;

    const VARIABLE: &str = "CANAVERAL_TEST_CLI";
    /// The longest one CLI run may take before it is killed.
    const RUN_LIMIT: Duration = Duration::from_secs(30);
    const LIFETIME_MINUTES: u64 = 5;

    /// A key pair generated for one run and never written outside the
    /// private directory.
    pub(super) fn disposable_key() -> SigningKey {
        let mut seed = [0; 32];
        seed[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        seed[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        let key = SigningKey::from_bytes(&seed);
        seed.fill(0);
        key
    }

    pub(super) struct Binary {
        path: PathBuf,
        /// The manifests, the disposable key file and what the CLI printed.
        directory: tempfile::TempDir,
    }

    impl Binary {
        /// The CLI the variable names. Anything but an absolute path to an
        /// executable regular file that reports this checkout's version is
        /// refused; nothing is looked up on `PATH`.
        pub(super) fn provided() -> Self {
            let path = PathBuf::from(std::env::var_os(VARIABLE).unwrap_or_else(|| {
                panic!("set {VARIABLE} to the absolute path of a canaveral CLI built from this checkout")
            }));
            assert!(path.is_absolute(), "{VARIABLE} must be an absolute path");
            let metadata = fs::metadata(&path)
                .unwrap_or_else(|error| panic!("{VARIABLE} names no readable file: {error}"));
            assert!(
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
                "{VARIABLE} must name an executable file"
            );
            let directory = tempfile::Builder::new()
                .prefix("canaveral-approval-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let mode = fs::metadata(directory.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "the scratch directory must be private");
            let binary = Self { path, directory };
            let version = binary.run("version", &[OsStr::new("--version")]);
            assert!(
                version.status.success(),
                "the provided CLI reported no version"
            );
            assert_eq!(
                String::from_utf8_lossy(&version.stdout),
                format!("canaveral {}\n", env!("CARGO_PKG_VERSION")),
                "the provided CLI reports a different version"
            );
            binary
        }

        /// Sign each manifest with a key file for `key` that exists only
        /// while the CLI runs.
        pub(super) fn approve(
            &self,
            key: &SigningKey,
            manifests: &[&Manifest],
        ) -> (Vec<SignedRecoveryApproval>, u64) {
            let key_file = self.directory.path().join("recovery.key");
            write_private(
                &key_file,
                format!(
                    "# Disposable test recovery key.\ninstallation: {}\nfingerprint: {}\nprivate-key: {}\n",
                    manifests[0].installation_id,
                    canaveral_domain::recovery_key_fingerprint(&key.verifying_key().to_bytes()),
                    URL_SAFE_NO_PAD.encode(key.to_bytes()),
                )
                .as_bytes(),
            );
            let lifetime = LIFETIME_MINUTES.to_string();
            let signed = manifests
                .iter()
                .enumerate()
                .map(|(index, manifest)| {
                    let manifest_file =
                        self.directory.path().join(format!("manifest-{index}.json"));
                    write_private(&manifest_file, manifest.json().to_string().as_bytes());
                    let output = self.run(
                        &format!("approve-{index}"),
                        &[
                            OsStr::new("recovery-key"),
                            OsStr::new("approve"),
                            OsStr::new("--key-file"),
                            key_file.as_os_str(),
                            OsStr::new("--manifest"),
                            manifest_file.as_os_str(),
                            OsStr::new("--expires-in-minutes"),
                            OsStr::new(&lifetime),
                        ],
                    );
                    // A refusal signs nothing, so its message is safe to show.
                    assert!(
                        output.status.success(),
                        "the provided CLI refused manifest {index} ({}): {}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr)
                    );
                    assert!(
                        String::from_utf8_lossy(&output.stderr)
                            .contains("powered off or disconnected"),
                        "the CLI did not state the risk of a wrong lost list"
                    );
                    let signed = SignedRecoveryApproval::from_json(&output.stdout)
                        .expect("the CLI printed an approval a survivor accepts");
                    assert_eq!(
                        signed.approval.expires_at - signed.approval.created_at,
                        LIFETIME_MINUTES * 60
                    );
                    signed
                })
                .collect();
            fs::remove_file(&key_file).unwrap();
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            // Neither what the CLI printed nor anything else left behind
            // holds the private key.
            assert_no_private_material(self.directory.path(), &[key]);
            (signed, now)
        }

        /// Run the CLI with an empty environment in the private directory,
        /// its output going to files there, for at most [`RUN_LIMIT`].
        fn run(&self, label: &str, args: &[&OsStr]) -> Output {
            let stdout = self.directory.path().join(format!("{label}.stdout"));
            let stderr = self.directory.path().join(format!("{label}.stderr"));
            let child = Command::new(&self.path)
                .args(args)
                .env_clear()
                .current_dir(self.directory.path())
                .stdin(Stdio::null())
                .stdout(create_private(&stdout))
                .stderr(create_private(&stderr))
                .spawn()
                .expect("could not start the provided CLI");
            let mut child = Reaped(child);
            let deadline = Instant::now() + RUN_LIMIT;
            let status = loop {
                if let Some(status) = child.0.try_wait().expect("could not wait for the CLI") {
                    break status;
                }
                assert!(
                    Instant::now() < deadline,
                    "the provided CLI did not exit within {RUN_LIMIT:?}"
                );
                std::thread::sleep(Duration::from_millis(10));
            };
            Output {
                status,
                stdout: fs::read(&stdout).unwrap(),
                stderr: fs::read(&stderr).unwrap(),
            }
        }
    }

    /// Kills and reaps its own child, and only it, if the test fails while
    /// the child runs.
    struct Reaped(Child);

    impl Drop for Reaped {
        fn drop(&mut self) {
            if let Ok(None) = self.0.try_wait() {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    fn create_private(path: &Path) -> fs::File {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap()
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        let mut file = create_private(path);
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
    }
}
