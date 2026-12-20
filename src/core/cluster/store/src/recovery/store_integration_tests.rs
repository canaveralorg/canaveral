//! Store-only integration of recovery by approval, end to end on actual
//! replicated storage: two survivors of four publish a recovery epoch that
//! revokes both lost voters' mesh keys at one cut, and the lost voter in
//! slot 1 returns through `Join`, stays quarantined, is promoted only after
//! exact cleanup and a qualified mesh exclusion, and is then added under the
//! same node ID as an empty learner that takes the epoch through Raft and
//! a snapshot and catches up across a restart. Slot 0's revocation stays
//! open throughout. The same cut runs once more from a selected image that
//! carries a real keyed protected grant and the initial epoch's real VM
//! dispatch capability, replayed under the renewal policy: the slot-1
//! learner then needs the epoch's own, fresh dispatch certification.
//! There, before and after the restart, a report from and commands
//! addressed to slot 1's earlier incarnation are refused, and the same
//! commands for the rejoined one apply (proof 8).
//!
//! Stand-ins, as in the other recovery tests: the test-only
//! [`RecoveryEntry::Enabled`] gate, the fixture recovery key and signed
//! approval, the frozen roster and node rows the fixture plants into the
//! survivors, the fixture domain effect, an in-memory network, the leader's
//! test clock gate and caller-asserted authentication of the returning
//! node's keys, cleanup report and certificate, and the in-memory network's
//! switch that makes a voter's transport unable to carry dispatch. The
//! leader's receive path is handed the forwarding sender's identity
//! directly, standing in for its TLS authentication. The qualified
//! timing profile is committed through an ordinary Raft entry, not planted.

use super::*;
use crate::recovery::tests::grant::{
    dispatch::{dispatch, inherited, on_disk},
    keyed_grants, renewal, RenewalGate, Survivor as Renewed,
};
use crate::replication::{forwarded_by, MembershipChange, MembershipError, MembershipIntent, Peer};
use canaveral_domain::{testing::ProtectedSequence, PlacementHold};

/// The lost voter whose revocation takes slot 0 of the cut.
const SLOT_0: u128 = 3;
/// The lost voter whose revocation takes slot 1. The frozen rows name its
/// incarnation 2, newer than the roster's.
const SLOT_1: u128 = 4;
const LEAF: u128 = 0x1eaf;

fn slot_1(incarnation: u64) -> NodeActor {
    NodeActor {
        node_id: Uuid::from_u128(SLOT_1),
        incarnation,
    }
}

/// The published two-of-four epoch, led by the candidate as sole voter on
/// a clock the test sets, with the fixture domain effect provisioned.
struct Epoch {
    _candidate: Survivor,
    _source: Survivor,
    network: MemoryNetwork,
    path: PathBuf,
    marker: StoreMarker,
    cut: u64,
    gate: Arc<ClockGate>,
    /// The leader's policy: the clock gate alone, or with the renewal
    /// policy and lease-aware membership.
    policy: Arc<dyn ConsensusGate>,
    leader: SqliteStore,
}

/// Voter 4 was enrolled with an enrolment key it can prove again.
fn enrolled(row: &mut Node) {
    if row.id == Uuid::from_u128(SLOT_1) {
        row.cluster.identity.enrolment_public_key = Some(ENROLMENT.into());
    }
}

/// The daemon's renewal policy with lease-aware membership, read on a test
/// clock. The seed replay, the leader and the learner classify renewals
/// the same way.
struct RenewalClock(Arc<ClockGate>);

impl ConsensusGate for RenewalClock {
    fn lease_aware_membership(&self) -> bool {
        true
    }

    fn renewal_clock(&self) -> Option<RenewalInstant> {
        self.0.renewal_clock()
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

/// The holds of the old epoch a member keeps: the keyed grants, the
/// renewal history and the initial epoch's dispatch capability.
type Holds = (
    BTreeMap<Uuid, serde_json::Value>,
    serde_json::Value,
    serde_json::Value,
);

/// What the other survivor's frozen store held before the recovery.
struct Frozen {
    sequence: ProtectedSequence,
    grants: BTreeMap<Uuid, serde_json::Value>,
    initial: serde_json::Value,
}

impl Epoch {
    async fn new() -> Self {
        let (candidate, source, _) = trusted_pair_rows(enrolled).await;
        let gate = Arc::new(ClockGate::default());
        Self::published(candidate, source, gate.clone(), gate).await
    }

    /// The same cut, where the other survivor's store, the selected image,
    /// is node 2's own installation with protected host failover: its leader
    /// confirmed a real keyed protected grant and activated VM dispatch for
    /// its exact voter. The candidate seeds it under the renewal policy and
    /// leads the epoch under it, with lease-aware membership.
    async fn renewed() -> (Self, Frozen) {
        let (store, sequence) = Renewed::renewed_as(SOURCE, true).await;
        let db = Connection::open(&store.path).unwrap();
        let grants = keyed_grants(&db);
        assert_eq!(
            grants.keys().copied().collect::<Vec<_>>(),
            vec![sequence.execution_generation()]
        );
        let (initial, own) = dispatch(&db);
        let old_voter = PeerIdentity::from_marker(store.local, 1);
        assert_eq!(
            initial["peers"],
            serde_json::json!({ old_voter.node_id.to_string(): old_voter })
        );
        assert!(own.is_null());
        drop(db);
        let source = Survivor {
            _directory: store._directory,
            path: store.path,
            local: store.local,
        };
        let (candidate, source, _) =
            trusted_pair_from(source, Arc::new(RenewalGate), enrolled).await;
        let gate = Arc::new(ClockGate::default());
        let policy = Arc::new(RenewalClock(gate.clone()));
        let epoch = Self::published(candidate, source, gate, policy).await;
        let frozen = Frozen {
            sequence,
            grants,
            initial,
        };
        (epoch, frozen)
    }

    async fn published(
        candidate: Survivor,
        source: Survivor,
        gate: Arc<ClockGate>,
        policy: Arc<dyn ConsensusGate>,
    ) -> Self {
        let receipt = publish_to(&candidate).await.unwrap();
        assert_eq!(receipt.seed.selected.local, source.local);
        let path = target(&candidate);
        let network = MemoryNetwork::new(11, Arc::new(TokioClock));
        let leader = lead(&network, &path, receipt.marker, &policy).await;
        assert!(leader.is_sole_voter().await.unwrap());
        Self {
            _candidate: candidate,
            _source: source,
            network,
            path,
            marker: receipt.marker,
            cut: receipt.membership.index,
            gate,
            policy,
            leader,
        }
    }

    async fn restart(mut self) -> Self {
        self.leader.shutdown().await.unwrap();
        self.leader = lead(&self.network, &self.path, self.marker, &self.policy).await;
        self
    }

    async fn holds(&self) -> Holds {
        on_disk(&self.leader, inherited).await
    }

    async fn dispatch(&self) -> (serde_json::Value, serde_json::Value) {
        on_disk(&self.leader, dispatch).await
    }

    async fn revision(&self) -> Revision {
        self.leader
            .view()
            .await
            .unwrap()
            .committed
            .revision
            .unwrap()
    }

    fn leader_peer(&self) -> Peer {
        Peer {
            identity: PeerIdentity::from_marker(self.marker, 1),
            addresses: Vec::new(),
        }
    }

    async fn fences(&self) -> MeshFences {
        fences(&self.leader).await
    }

    fn request(&self) -> RejoinRequest {
        RejoinRequest {
            node: slot_1(2),
            epoch: None,
            enrolment_public_key: ENROLMENT.into(),
            mesh_public_key: FRESH.into(),
        }
    }

    async fn cleanup(&self, node: NodeActor) -> RejoinCleanup {
        RejoinCleanup {
            node,
            mesh_public_key: FRESH.into(),
            enrolment_public_key: ENROLMENT.into(),
            ledger_revision: row(&self.leader, node.node_id)
                .await
                .cluster
                .ledger_revision,
            revocations_through: self.cut,
            executions: BTreeSet::new(),
            ephemeral: BTreeSet::new(),
            attached: BTreeSet::new(),
            stale_copies: BTreeSet::new(),
        }
    }

    async fn certificate(&self) -> RejoinCertificate {
        RejoinCertificate {
            fingerprint: "leaf-rejoined-slot-1".into(),
            issuer: ControlCaIssuer {
                node_id: self.marker.node_id,
                ca_fingerprint: control_row(&self.leader)
                    .await
                    .cluster
                    .control_ca
                    .unwrap()
                    .fingerprint()
                    .to_owned(),
            },
        }
    }

    /// One leader-local promotion attempt through a full drain on the
    /// leader's own clock, sampled after it read the revocations.
    async fn promote(
        &self,
        cleanup: &RejoinCleanup,
        certificate: &RejoinCertificate,
        start: u64,
    ) -> RejoinPromotionStep {
        let mut observation = RejoinPromotionObservation::default();
        self.gate.set(start);
        assert_eq!(
            self.advance(cleanup, certificate, &mut observation).await,
            RejoinPromotionStep::WaitingForMesh
        );
        self.gate.set(start + DRAIN - 1);
        assert_eq!(
            self.advance(cleanup, certificate, &mut observation).await,
            RejoinPromotionStep::WaitingForMesh
        );
        self.gate.set(start + DRAIN);
        self.advance(cleanup, certificate, &mut observation).await
    }

    async fn advance(
        &self,
        cleanup: &RejoinCleanup,
        certificate: &RejoinCertificate,
        observation: &mut RejoinPromotionObservation,
    ) -> RejoinPromotionStep {
        self.leader
            .advance_rejoin_promotion(
                &AuthenticatedRejoinCleanup::from_authenticated(cleanup.node, cleanup.clone()),
                &IssuedRejoinCertificate::from_issued(certificate.clone()),
                observation,
            )
            .await
            .unwrap()
    }

    /// Ask the leader to admit `peer` as a learner through the managed,
    /// operator-authorized membership path.
    async fn admit(&self, peer: Peer, operation: u128) -> Result<(), MembershipError> {
        let (operation, revision) = self.prepare(peer, operation).await?;
        self.apply(operation, revision).await
    }

    /// Prepare the managed addition of `peer` as a learner at the committed
    /// revision, and name the operation to apply.
    async fn prepare(
        &self,
        peer: Peer,
        operation: u128,
    ) -> Result<(Uuid, Revision), MembershipError> {
        let revision = self.leader.view().await?.committed.revision.unwrap();
        let intent = MembershipIntent {
            operation_id: Uuid::from_u128(operation),
            expected_revision: revision,
            change: MembershipChange::AddLearner {
                peer,
                ca: checkpoint_ca(),
                endpoints: Vec::new(),
                leaf_spki: Some(rcgen::PublicKeyData::subject_public_key_info(
                    &rcgen::KeyPair::generate().unwrap(),
                )),
            },
        };
        self.leader.prepare_membership(intent.clone()).await?;
        Ok((intent.operation_id, revision))
    }

    async fn apply(&self, operation: Uuid, revision: Revision) -> Result<(), MembershipError> {
        self.leader
            .apply_membership(operation, revision)
            .await
            .map(|_| ())
    }

    fn records(&self) -> Vec<Vec<rusqlite::types::Value>> {
        dump(&self.path).remove("records").unwrap()
    }
}

/// A learner CA that can sign trust checkpoints, as admission requires.
fn checkpoint_ca() -> PublicControlCa {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    PublicControlCa::from_der(params.self_signed(&key).unwrap().der()).unwrap()
}

async fn lead(
    network: &MemoryNetwork,
    path: &Path,
    marker: StoreMarker,
    policy: &Arc<dyn ConsensusGate>,
) -> SqliteStore {
    let mut options = reattach(network, PeerIdentity::from_marker(marker, 1)).await;
    options.gate = policy.clone();
    options.membership_domain_effect = Some(effect());
    SqliteStore::open_replicated(path, marker, options)
        .await
        .unwrap()
}

/// Slot 0's revocation as publication wrote it: open, and never marked by
/// a rejoin.
fn assert_slot_0(fences: &MeshFences, cut: u64) {
    assert_eq!(
        fences.revocations[&MeshRevision {
            index: cut,
            slot: 0
        }],
        fence(SLOT_0, 1, "mesh-key-3")
    );
    assert!(!fences.allows(
        NodeActor {
            node_id: Uuid::from_u128(SLOT_0),
            incarnation: 1,
        },
        "mesh-key-3"
    ));
}

/// Slot 1's earlier incarnation, 2, against the rejoined one, 3, once the
/// learner of incarnation 3 holds the epoch: the same commands, at the same
/// leader, epoch, roster and learner role, differing only in the incarnation.
///
/// The old machine's own report, forwarded under its identity at the
/// current epoch, is refused by the leader's receive path, and the rejoined
/// member cannot forward it as its predecessor either. Committed as the
/// leader's own entries, the report, the scheduler's placement hold and an
/// operator's reconfiguration addressed to incarnation 2 each apply as
/// `StaleIncarnation`. None of it writes a record or moves the roster. The
/// same commands for incarnation 3 then apply, the report both through the
/// same receive path and through the learner's own forwarding, and the
/// learner applies all of it. `seq` keeps each round's operations distinct.
async fn earlier_incarnation_commands_are_refused(
    e: &Epoch,
    learner: &SqliteStore,
    learner_path: &Path,
    rejoined: PeerIdentity,
    seq: u64,
) {
    let (old, new) = (slot_1(2), slot_1(3));
    assert_eq!(
        (rejoined.node_id, rejoined.incarnation, rejoined.epoch),
        (new.node_id, new.incarnation, e.marker.epoch)
    );
    let predecessor = PeerIdentity {
        incarnation: old.incarnation,
        ..rejoined
    };
    let leader = actor(&control_row(&e.leader).await);
    let revision = e.revision().await;
    let before = row(&e.leader, Uuid::from_u128(SLOT_1)).await;
    assert_eq!(actor(&before), new);
    assert_eq!(before.cluster.state, NodeState::Active);
    let report = |node: NodeActor, seq, later| {
        let mut inventory = before.inventory.clone();
        inventory.reported_at += later;
        command(
            Actor::Node(node),
            seq,
            None,
            Mutation::ReportInventory {
                node_id: node.node_id,
                incarnation: node.incarnation,
                inventory,
            },
        )
    };
    let draining = !before.cluster.placement.draining;
    let hold = |node, seq, at: &Node| {
        command(
            Actor::Node(leader),
            seq,
            None,
            Mutation::SetPlacementHold {
                node,
                expected_revision: at.cluster.ledger_revision,
                hold: PlacementHold {
                    fenced: false,
                    draining,
                },
            },
        )
    };
    let name = format!("rejoined-{seq}");
    let configure = |node, seq, at: &Node| {
        command(
            operator(),
            seq,
            Some(at.version),
            Mutation::ConfigureNode {
                node,
                name: Some(name.clone()),
                roles: None,
                budgets: None,
                tenancy: None,
            },
        )
    };

    let records = e.records();
    let refused = |result: std::io::Result<Outcome>| {
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    };
    refused(forwarded_by(&e.leader, predecessor, report(old, seq, 1)).await);
    refused(forwarded_by(&e.leader, rejoined, report(old, seq + 1, 1)).await);
    assert_eq!(
        learner.propose(report(old, seq + 2, 1)).await,
        Err(StoreError::Unavailable)
    );
    for command in [
        report(old, seq + 3, 1),
        hold(old, seq + 4, &before),
        configure(old, seq + 5, &before),
    ] {
        assert_eq!(
            e.leader.propose(command).await.unwrap(),
            rejected(ErrorCode::StaleIncarnation)
        );
    }
    assert_eq!(e.records(), records);
    assert_eq!(e.revision().await, revision);
    assert_eq!(row(&e.leader, Uuid::from_u128(SLOT_1)).await, before);

    let applied = |outcome: Outcome| {
        assert!(
            matches!(outcome, Outcome::V1(Applied::Resource(_))),
            "{outcome:?}"
        );
    };
    applied(
        forwarded_by(&e.leader, rejoined, report(new, seq + 6, 1))
            .await
            .unwrap(),
    );
    applied(learner.propose(report(new, seq + 7, 2)).await.unwrap());
    let reported = row(&e.leader, Uuid::from_u128(SLOT_1)).await;
    assert_eq!(
        reported.inventory.reported_at,
        before.inventory.reported_at + 2
    );
    applied(
        e.leader
            .propose(hold(new, seq + 8, &reported))
            .await
            .unwrap(),
    );
    let held = row(&e.leader, Uuid::from_u128(SLOT_1)).await;
    assert_eq!(held.cluster.placement.draining, draining);
    applied(
        e.leader
            .propose(configure(new, seq + 9, &held))
            .await
            .unwrap(),
    );
    let after = row(&e.leader, Uuid::from_u128(SLOT_1)).await;
    assert_eq!(after.name, name);
    assert_eq!(actor(&after), new);
    assert_eq!(after.cluster.state, NodeState::Active);
    assert_eq!(e.revision().await, revision);

    let through = e.leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(learner, through).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");
    let slot = Uuid::from_u128(SLOT_1);
    assert_eq!(nodes(learner_path)[&slot], nodes(&e.path)[&slot]);
}

#[tokio::test]
async fn slot_1_of_a_two_of_four_cut_rejoins_is_promoted_then_learns_the_epoch_across_restart() {
    let mut e = Epoch::new().await;
    let cut = e.cut;
    let slot_1_at = MeshRevision {
        index: cut,
        slot: 1,
    };
    let published = e.fences().await;
    assert_eq!(published.revocations.len(), 2);
    assert_slot_0(&published, cut);
    assert_eq!(
        published.revocations[&slot_1_at],
        fence(SLOT_1, 2, "mesh-key-4")
    );
    let returning = row(&e.leader, Uuid::from_u128(SLOT_1)).await;
    assert_eq!(actor(&returning), slot_1(2));
    assert!(!returning.cluster.roles.control);
    assert_eq!(returning.cluster.control_ca, None);

    let learner_marker = StoreMarker {
        node_id: Uuid::from_u128(SLOT_1),
        ..e.marker
    };
    let learner_identity = PeerIdentity::from_marker(learner_marker, 3);
    let learner_peer = Peer {
        identity: learner_identity,
        addresses: Vec::new(),
    };

    // Out of order, before the join: no membership may depend on the
    // revoked key, and a promotion of the next incarnation is stale.
    assert_eq!(
        e.admit(learner_peer.clone(), LEAF).await,
        Err(MembershipError::PolicyRefused)
    );
    let certificate = e.certificate().await;
    let early = e.cleanup(slot_1(3)).await;
    e.gate.set(SECOND);
    assert_eq!(
        e.advance(
            &early,
            &certificate,
            &mut RejoinPromotionObservation::default()
        )
        .await,
        RejoinPromotionStep::UnqualifiedProfile
    );

    // The qualified profile is an ordinary committed entry on the leader.
    assert_eq!(
        e.leader
            .propose(command(
                Actor::Internal,
                9_500,
                None,
                Mutation::SetLossTimingProfile {
                    profile: Box::new(qualified()),
                },
            ))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let before = e.records();
    assert_eq!(
        e.promote(&early, &certificate, SECOND).await,
        RejoinPromotionStep::Refused(ErrorCode::StaleIncarnation)
    );
    assert_eq!(e.records(), before);

    // Join marks slot 1's existing revocation for the next incarnation and
    // keeps it in quarantine; slot 0 is untouched.
    assert_eq!(
        e.leader
            .rejoin_survivor(AuthenticatedRejoin::from_authenticated(e.request()))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let joined = row(&e.leader, Uuid::from_u128(SLOT_1)).await;
    assert_eq!(actor(&joined), slot_1(3));
    assert_eq!(joined.cluster.state, NodeState::Joining);
    assert_eq!(joined.cluster.identity.mesh_public_key, FRESH);
    let journal = e.fences().await;
    assert_eq!(journal.revocations.len(), 2);
    assert_slot_0(&journal, cut);
    assert_eq!(
        journal.revocations[&slot_1_at],
        MeshRevocation {
            recovery_incarnation: Some(3),
            ..fence(SLOT_1, 2, "mesh-key-4")
        }
    );
    assert!(!journal.allows(slot_1(3), FRESH));
    assert_eq!(
        e.admit(learner_peer.clone(), LEAF + 1).await,
        Err(MembershipError::PolicyRefused)
    );

    // The quarantine survives a leader restart.
    e = e.restart().await;
    assert_eq!(
        row(&e.leader, Uuid::from_u128(SLOT_1)).await.cluster.state,
        NodeState::Joining
    );

    // A report that has not applied the cut is stale, and a proof for slot
    // 0's revocation does not close slot 1's. Neither writes anything.
    let cleanup = e.cleanup(slot_1(3)).await;
    let mut stale = cleanup.clone();
    stale.revocations_through = cut - 1;
    let before = e.records();
    assert_eq!(
        e.promote(&stale, &certificate, 10 * SECOND).await,
        RejoinPromotionStep::Refused(ErrorCode::VersionConflict)
    );
    let drained = MeshProof::Drained {
        start: RenewalInstant {
            origin: Uuid::from_u128(ORIGIN),
            elapsed_nanos: SECOND,
        },
        end: RenewalInstant {
            origin: Uuid::from_u128(ORIGIN),
            elapsed_nanos: SECOND + DRAIN,
        },
    };
    let slot_0_fence = &journal.revocations[&MeshRevision {
        index: cut,
        slot: 0,
    }];
    assert_eq!(
        e.leader
            .propose_rejoin_entry(MeshFenceCommand::PromoteRejoined(Box::new(
                PromoteCommand {
                    authority: e.leader.leader_command_authority().await.unwrap(),
                    cleanup: cleanup.clone(),
                    certificate: certificate.clone(),
                    profile_version: 1,
                    closes: vec![ClosedRevocation {
                        revocation: cut,
                        target: slot_0_fence.target,
                        public_key: slot_0_fence.public_key.clone(),
                        mesh: drained,
                    }],
                }
            )))
            .await
            .unwrap(),
        rejected(ErrorCode::VersionConflict)
    );
    assert_eq!(e.records(), before);

    // Exact cleanup and a full drain under the committed bounds promote it,
    // closing slot 1 only.
    assert_eq!(
        e.promote(&cleanup, &certificate, 100 * SECOND).await,
        RejoinPromotionStep::Promoted
    );
    let promoted = row(&e.leader, Uuid::from_u128(SLOT_1)).await;
    assert_eq!(promoted.cluster.state, NodeState::Active);
    let journal = e.fences().await;
    assert_eq!(journal.revocations[&slot_1_at].cleaned, Some(slot_1(3)));
    assert!(journal.allows(slot_1(3), FRESH));
    assert!(!journal.allows(slot_1(3), "mesh-key-4"));
    assert_slot_0(&journal, cut);

    // The same node ID joins as an empty learner of the recovery epoch and
    // takes it from the leader through Raft and a snapshot.
    let directory = tempfile::tempdir().unwrap();
    let learner_path = directory.path().join("store.db");
    let mut options = reattach(&e.network, learner_identity).await;
    options.seed_peers = vec![e.leader_peer()];
    options.membership_domain_effect = Some(effect());
    let learner = crate::recovery::create_learner(
        RecoveryEntry::Enabled,
        &learner_path,
        learner_marker,
        options,
    )
    .await
    .unwrap();
    e.admit(learner_peer.clone(), LEAF + 2).await.unwrap();
    e.leader.propose(crate::tests::edit(1)).await.unwrap();
    let through = e.leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(&learner, through).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");
    assert!(!learner.is_sole_voter().await.unwrap());
    learner.shutdown().await.unwrap();
    assert_eq!(recovery_learner_key(&learner_path), None);
    assert_eq!(committed_epoch(&learner_path), e.marker.epoch);
    let installed = raft_state::<snapshot::Meta>(
        &Connection::open(&learner_path).unwrap(),
        snapshot::SNAPSHOT_META,
    )
    .unwrap()
    .and_then(|meta| meta.last_log_id)
    .unwrap();
    assert!(installed.index >= cut);
    let learned = super::super::fences(&learner_path);
    assert_eq!(learned, journal);
    assert_eq!(nodes(&learner_path)[&Uuid::from_u128(SLOT_1)], promoted);

    // Across a restart of both, it catches up again and keeps slot 0 open.
    e = e.restart().await;
    let mut options = reattach(&e.network, learner_identity).await;
    options.seed_peers = vec![e.leader_peer()];
    options.membership_domain_effect = Some(effect());
    let learner = SqliteStore::open_replicated(&learner_path, learner_marker, options)
        .await
        .unwrap();
    assert!(learner.health().await.unwrap().last_applied >= Some(through));
    e.leader.propose(crate::tests::edit(2)).await.unwrap();
    let through = e.leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(&learner, through).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");
    learner.shutdown().await.unwrap();
    let learned = super::super::fences(&learner_path);
    assert_slot_0(&learned, cut);
    assert_eq!(learned.revocations[&slot_1_at].cleaned, Some(slot_1(3)));
    e.leader.shutdown().await.unwrap();
}

/// The two-of-four cut and the lone survivor's inherited obligations
/// together. The other survivor's image carries a real keyed protected
/// grant and the initial epoch's real dispatch capability, which names
/// only that survivor's identity of epoch 1. The candidate replays it under
/// the renewal policy and publishes both revocations at one cut. Slot 1
/// rejoins and is promoted under lease-aware membership; the epoch's first
/// membership entry then needs a capability of the epoch's own, so while
/// the sole voter cannot negotiate dispatch the learner is refused and
/// nothing commits. Once it can, the epoch certifies exactly its voter and
/// a genuinely empty, gated learner under slot 1's node ID takes the epoch
/// from a snapshot. The keyed grant, both capabilities and both cut slots
/// stay exactly as written across a restart of both. Before and after
/// that restart, commands for slot 1's earlier incarnation change nothing
/// and the same commands for the rejoined one apply.
#[tokio::test]
async fn slot_1_of_a_two_of_four_cut_learns_a_keyed_grant_under_fresh_dispatch_across_restart() {
    let (mut e, frozen) = Epoch::renewed().await;
    let cut = e.cut;
    let slot_1_at = MeshRevision {
        index: cut,
        slot: 1,
    };
    let key = frozen.sequence.execution_generation();

    // Publication kept the replayed grant and capability exactly, and
    // revoked both lost voters at one cut.
    let published = e.fences().await;
    assert_eq!(published.revocations.len(), 2);
    assert_slot_0(&published, cut);
    assert_eq!(
        published.revocations[&slot_1_at],
        fence(SLOT_1, 2, "mesh-key-4")
    );
    let holds = e.holds().await;
    assert_eq!(holds.0, frozen.grants);
    assert_eq!(holds.2, frozen.initial);
    assert_eq!(
        e.dispatch().await,
        (frozen.initial.clone(), serde_json::Value::Null)
    );
    // The inherited capability certifies no voter of this epoch.
    assert!(!e.leader.vm_dispatch_enabled().await.unwrap());

    let learner_marker = StoreMarker {
        node_id: Uuid::from_u128(SLOT_1),
        ..e.marker
    };
    let learner_identity = PeerIdentity::from_marker(learner_marker, 3);
    let learner_peer = Peer {
        identity: learner_identity,
        addresses: Vec::new(),
    };

    // Before the join no membership may depend on the revoked key.
    assert_eq!(
        e.admit(learner_peer.clone(), LEAF).await,
        Err(MembershipError::PolicyRefused)
    );
    assert_eq!(
        e.dispatch().await,
        (frozen.initial.clone(), serde_json::Value::Null)
    );

    // Join, quarantine across a leader restart, then exact cleanup and a
    // full drain under committed bounds promote slot 1 only.
    assert_eq!(
        e.leader
            .propose(command(
                Actor::Internal,
                9_500,
                None,
                Mutation::SetLossTimingProfile {
                    profile: Box::new(qualified()),
                },
            ))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    assert_eq!(
        e.leader
            .rejoin_survivor(AuthenticatedRejoin::from_authenticated(e.request()))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    e = e.restart().await;
    assert_eq!(
        row(&e.leader, Uuid::from_u128(SLOT_1)).await.cluster.state,
        NodeState::Joining
    );
    assert_eq!(
        e.admit(learner_peer.clone(), LEAF + 1).await,
        Err(MembershipError::PolicyRefused)
    );
    let cleanup = e.cleanup(slot_1(3)).await;
    let certificate = e.certificate().await;
    assert_eq!(
        e.promote(&cleanup, &certificate, 100 * SECOND).await,
        RejoinPromotionStep::Promoted
    );
    let promoted = row(&e.leader, Uuid::from_u128(SLOT_1)).await;
    assert_eq!(promoted.cluster.state, NodeState::Active);
    let journal = e.fences().await;
    assert_eq!(journal.revocations[&slot_1_at].cleaned, Some(slot_1(3)));
    assert_slot_0(&journal, cut);
    // Neither the rejoin nor the refusals touched an inherited hold, and the
    // epoch still has no capability of its own.
    assert_eq!(e.holds().await, holds);
    assert_eq!(
        e.dispatch().await,
        (frozen.initial.clone(), serde_json::Value::Null)
    );

    // A genuinely empty, gated learner under slot 1's node ID.
    let directory = tempfile::tempdir().unwrap();
    let learner_path = directory.path().join("store.db");
    let learner_options = |mut options: ReplicationOptions, leader: Peer| {
        options.gate = Arc::new(RenewalClock(Arc::new(ClockGate::default())));
        options.seed_peers = vec![leader];
        options.membership_domain_effect = Some(effect());
        options
    };
    let learner = crate::recovery::create_learner(
        RecoveryEntry::Enabled,
        &learner_path,
        learner_marker,
        learner_options(
            reattach(&e.network, learner_identity).await,
            e.leader_peer(),
        ),
    )
    .await
    .unwrap();

    // The epoch's first membership entry cannot rely on the inherited
    // capability: while the sole voter's own transport cannot carry
    // dispatch, applying the prepared learner is refused and no membership
    // or capability commits.
    let revision = e.revision().await;
    let (operation, prepared) = e.prepare(learner_peer.clone(), LEAF + 2).await.unwrap();
    assert_eq!(prepared, revision);
    e.network.set_legacy_vm_peer(e.marker.node_id, true);
    assert_eq!(
        e.apply(operation, revision).await,
        Err(MembershipError::PolicyRefused)
    );
    assert_eq!(e.revision().await, revision);
    assert_eq!(
        e.dispatch().await,
        (frozen.initial.clone(), serde_json::Value::Null)
    );
    assert!(!e.leader.vm_dispatch_enabled().await.unwrap());

    // Retried once the voter can negotiate, the epoch certifies exactly its
    // own voter before the learner's entry and leaves the inherited
    // capability alone.
    e.network.set_legacy_vm_peer(e.marker.node_id, false);
    e.apply(operation, revision).await.unwrap();
    let added = e.revision().await;
    let (kept, own) = e.dispatch().await;
    assert_eq!(kept, frozen.initial);
    let leader_identity = PeerIdentity::from_marker(e.marker, 1);
    assert_eq!(own.as_object().unwrap().len(), 1);
    assert_eq!(
        own["2"]["peers"],
        serde_json::json!({ e.marker.node_id.to_string(): leader_identity })
    );
    let first = own["2"]["first"]["index"].as_u64().unwrap();
    assert!(first > revision.index && first < added.index);
    assert!(e.leader.vm_dispatch_enabled().await.unwrap());

    // Raft sends the learner the epoch's snapshot. It restores the keyed
    // grant at the old epoch and holds both capabilities and both slots.
    e.leader.propose(crate::tests::edit(1)).await.unwrap();
    let through = e.leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(&learner, through).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");
    assert!(!learner.is_sole_voter().await.unwrap());
    assert_eq!(on_disk(&learner, inherited).await, holds);
    assert_eq!(
        on_disk(&learner, dispatch).await,
        (frozen.initial.clone(), own.clone())
    );
    let restored = on_disk(&learner, keyed_grants).await;
    let renewed: Command = serde_json::from_value(restored[&key]["command"].clone()).unwrap();
    assert_eq!(renewal(&renewed), Some(&frozen.sequence.renewal));

    // With the snapshot installed and incarnation 2 excluded, nothing
    // addressed to incarnation 2 reaches incarnation 3; the same commands
    // for incarnation 3 apply.
    earlier_incarnation_commands_are_refused(&e, &learner, &learner_path, learner_identity, 9_600)
        .await;
    let current = row(&e.leader, Uuid::from_u128(SLOT_1)).await;
    learner.shutdown().await.unwrap();
    assert_eq!(recovery_learner_key(&learner_path), None);
    let installed = raft_state::<snapshot::Meta>(
        &Connection::open(&learner_path).unwrap(),
        snapshot::SNAPSHOT_META,
    )
    .unwrap()
    .and_then(|meta| meta.last_log_id)
    .unwrap();
    assert!(installed.index >= cut);
    assert_eq!(super::super::fences(&learner_path), e.fences().await);
    assert_eq!(nodes(&learner_path)[&Uuid::from_u128(SLOT_1)], current);

    // Across a restart of both, every hold, the epoch's own certification
    // and both slots stay as written, and the learner catches up again.
    e = e.restart().await;
    assert_eq!(e.holds().await, holds);
    assert_eq!(e.dispatch().await, (frozen.initial.clone(), own.clone()));
    assert!(e.leader.vm_dispatch_enabled().await.unwrap());
    let learner = SqliteStore::open_replicated(
        &learner_path,
        learner_marker,
        learner_options(
            reattach(&e.network, learner_identity).await,
            e.leader_peer(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(on_disk(&learner, inherited).await, holds);
    e.leader.propose(crate::tests::edit(2)).await.unwrap();
    let through = e.leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(&learner, through).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");
    assert_eq!(
        on_disk(&learner, dispatch).await,
        (frozen.initial.clone(), own)
    );
    // The refusal is no volatile state: it holds again after the restart.
    earlier_incarnation_commands_are_refused(&e, &learner, &learner_path, learner_identity, 9_700)
        .await;
    learner.shutdown().await.unwrap();
    let learned = super::super::fences(&learner_path);
    assert_eq!(learned.revocations.len(), 2);
    assert_slot_0(&learned, cut);
    assert_eq!(learned.revocations[&slot_1_at].cleaned, Some(slot_1(3)));
    assert_eq!(
        keyed_grants(&Connection::open(&learner_path).unwrap()),
        frozen.grants
    );
    e.leader.shutdown().await.unwrap();
}
