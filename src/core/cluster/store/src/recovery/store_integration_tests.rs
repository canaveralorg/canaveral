//! Store-only integration of recovery by approval, end to end on actual
//! replicated storage: two survivors of four publish a recovery epoch that
//! revokes both lost voters' mesh keys at one cut, and the lost voter in
//! slot 1 returns through `Join`, stays quarantined, is promoted only after
//! exact cleanup and a qualified mesh exclusion, and is then added under the
//! same node ID as an empty learner that takes the epoch through Raft and
//! a snapshot and catches up across a restart. Slot 0's revocation stays
//! open throughout.
//!
//! Stand-ins, as in the other recovery tests: the test-only
//! [`RecoveryEntry::Enabled`] gate, the fixture recovery key and signed
//! approval, the frozen roster and node rows the fixture plants into the
//! survivors, the fixture domain effect, an in-memory network, the leader's
//! test clock gate and caller-asserted authentication of the returning
//! node's keys, cleanup report and certificate. The publication carries no
//! VM dispatch history. The qualified timing profile is committed through
//! an ordinary Raft entry, not planted.

use super::*;
use crate::replication::{MembershipChange, MembershipError, MembershipIntent, Peer};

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
    leader: SqliteStore,
}

impl Epoch {
    async fn new() -> Self {
        // Voter 4 was enrolled with an enrolment key it can prove again.
        let (candidate, source, _) = trusted_pair_rows(|row| {
            if row.id == Uuid::from_u128(SLOT_1) {
                row.cluster.identity.enrolment_public_key = Some(ENROLMENT.into());
            }
        })
        .await;
        let receipt = publish_to(&candidate).await.unwrap();
        let path = target(&candidate);
        let network = MemoryNetwork::new(11, Arc::new(TokioClock));
        let gate = Arc::new(ClockGate::default());
        let leader = lead(&network, &path, receipt.marker, &gate).await;
        assert!(leader.is_sole_voter().await.unwrap());
        Self {
            _candidate: candidate,
            _source: source,
            network,
            path,
            marker: receipt.marker,
            cut: receipt.membership.index,
            gate,
            leader,
        }
    }

    async fn restart(mut self) -> Self {
        self.leader.shutdown().await.unwrap();
        self.leader = lead(&self.network, &self.path, self.marker, &self.gate).await;
        self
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
        self.leader
            .apply_membership(intent.operation_id, revision)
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
    gate: &Arc<ClockGate>,
) -> SqliteStore {
    let mut options = reattach(network, PeerIdentity::from_marker(marker, 1)).await;
    options.gate = gate.clone();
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
