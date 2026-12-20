//! Committed survivor rejoin (D32) on actual replicated storage: a host
//! enrolled in the initial epoch returns to the published recovery epoch
//! through `Join`, stays quarantined until `Promote` commits with mesh
//! exclusion for every revocation it closes, and nothing reaches a store of
//! the initial epoch.

use super::*;
use crate::replication::{
    mesh_fencing::MeshFenceCommand,
    rejoin::{ClosedRevocation, MeshProof, PromoteCommand, RejoinCommand},
    AuthenticatedRejoin, AuthenticatedRejoinCleanup, ConsensusGate, IssuedRejoinCertificate,
    LeaderCommandAuthority, RejoinPromotionObservation, RejoinPromotionStep, RenewalInstant,
};
use crate::tests::{command, initialise, operator};
use canaveral_domain::{
    persistence::{RejoinCertificate, RejoinCleanup, RejoinRequest},
    Actor, Applied, Command, ControlCaIssuer, ErrorCode, ExecutionLossBounds, HostRole,
    LossTimingProfile, LossTimingProvenance, MeshDrainBounds, MeshFences, Mutation, NodeActor,
    NodeRoles, NodeState, Outcome,
};
use std::sync::Mutex;

const HOST: u128 = 50;
const ENROLMENT: &str = "enrolment-returning-host";
const FRESH: &str = "fresh-recovery-mesh-key";
const ORIGIN: u128 = 0x61;
const SECOND: u64 = 1_000_000_000;
/// The full drain under the fixture bounds: one mesh grant and two
/// nanoseconds of allowance.
const DRAIN: u64 = 20 * SECOND + 2;

/// The leader's suspend-counting clock, set by each test.
#[derive(Default)]
struct ClockGate(Mutex<Option<RenewalInstant>>);

impl ClockGate {
    fn set(&self, elapsed_nanos: u64) {
        *self.0.lock().unwrap() = Some(RenewalInstant {
            origin: Uuid::from_u128(ORIGIN),
            elapsed_nanos,
        });
    }
}

impl ConsensusGate for ClockGate {
    fn renewal_clock(&self) -> Option<RenewalInstant> {
        *self.0.lock().unwrap()
    }
}

fn host(incarnation: u64) -> NodeActor {
    NodeActor {
        node_id: Uuid::from_u128(HOST),
        incarnation,
    }
}

/// Ordinary token enrolment and activation of `HOST` with its recorded
/// enrolment key.
async fn enrol(store: &SqliteStore, incarnation: u64, key: &str, seq: u64) {
    let node = host(incarnation);
    let token_id = Uuid::from_u128(u128::from(seq));
    let verifier =
        serde_json::from_value(serde_json::to_value([token_id.into_bytes(); 2].concat()).unwrap())
            .unwrap();
    let controller = NodeActor {
        node_id: store.identity().node_id,
        incarnation: 1,
    };
    let authority = control_row(store).await.cluster.control_ca.unwrap();
    assert!(matches!(
        store
            .propose(command(
                operator(),
                seq,
                None,
                Mutation::CreateJoinToken {
                    id: token_id,
                    verifier,
                    ttl_seconds: Some(60),
                    name: None,
                    roles: Some(NodeRoles {
                        control: false,
                        host: [HostRole::Vm].into(),
                    }),
                },
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Resource(_))
    ));
    let Command::V2(initial) = initialise(store.identity());
    let Mutation::Initialise { inventory, .. } = initial.mutation else {
        unreachable!();
    };
    assert!(matches!(
        store
            .propose(command(
                Actor::Join(verifier),
                seq + 1,
                None,
                Mutation::EnrolNode {
                    node_id: node.node_id,
                    previous_incarnation: incarnation.checked_sub(1).filter(|p| *p != 0),
                    name: "Returning host".into(),
                    inventory,
                    mesh_public_key: key.into(),
                    enrolment_public_key: Some(ENROLMENT.into()),
                    endpoints: Vec::new(),
                },
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Resource(_))
    ));
    assert!(matches!(
        store
            .propose(command(
                Actor::Node(controller),
                seq + 2,
                None,
                Mutation::ActivateNode {
                    node,
                    certificate_fingerprint: format!("leaf-{seq}"),
                    certificate_issuer: ControlCaIssuer {
                        node_id: controller.node_id,
                        ca_fingerprint: authority.fingerprint().to_owned(),
                    },
                    control_ca: None,
                },
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Resource(_))
    ));
}

async fn control_row(store: &SqliteStore) -> Node {
    row(store, store.identity().node_id).await
}

async fn row(store: &SqliteStore, id: Uuid) -> Node {
    store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .nodes
        .into_iter()
        .find(|node| node.id == id)
        .unwrap()
}

async fn fences(store: &SqliteStore) -> MeshFences {
    store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .mesh_fences
}

/// A live replicated store of the initial epoch with a control CA and
/// `HOST` enrolled. With `reenrolled`, `HOST` was revoked, removed and
/// enrolled again, so incarnation 1's revocation stays open.
async fn initial_epoch(
    reenrolled: bool,
) -> (
    tempfile::TempDir,
    PathBuf,
    StoreMarker,
    MemoryNetwork,
    SqliteStore,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let local = StoreMarker {
        installation_id: Uuid::from_u128(10),
        node_id: Uuid::from_u128(CANDIDATE),
        epoch: canaveral_domain::INITIAL_EPOCH,
    };
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let options =
        ReplicationOptions::new(network.attach(PeerIdentity::from_marker(local, 1)).unwrap());
    let store = SqliteStore::create_replicated(
        &path,
        OpenOptions {
            installation_id: Some(local.installation_id),
            node_id: Some(local.node_id),
        },
        options,
    )
    .await
    .unwrap();
    crate::tests::bootstrap(&store).await;
    let controller = NodeActor {
        node_id: local.node_id,
        incarnation: 1,
    };
    assert!(matches!(
        store
            .propose(command(
                Actor::Node(controller),
                9_000,
                None,
                Mutation::PublishControlCa {
                    node: controller,
                    ca: control_ca(),
                    enrolment_public_key: None,
                },
            ))
            .await
            .unwrap(),
        Outcome::V1(Applied::Resource(_))
    ));
    enrol(&store, 1, "old-mesh-key-1", 9_010).await;
    if reenrolled {
        assert_eq!(
            store.revoke_mesh(host(1)).await.unwrap(),
            Applied::Empty.into()
        );
        let version = row(&store, host(1).node_id).await.version;
        assert_eq!(
            store
                .propose(command(
                    operator(),
                    9_020,
                    Some(version),
                    Mutation::RemoveNode {
                        node: host(1),
                        force: false,
                    },
                ))
                .await
                .unwrap(),
            Applied::Empty.into()
        );
        enrol(&store, 2, "old-mesh-key-2", 9_030).await;
    }
    (directory, path, local, network, store)
}

/// The published recovery epoch, led by the candidate on a clock the test
/// sets, with `HOST` an initial-epoch survivor at `returning`.
struct Recovered {
    _survivor: Survivor,
    _network: MemoryNetwork,
    path: PathBuf,
    marker: StoreMarker,
    gate: Arc<ClockGate>,
    store: SqliteStore,
    returning: NodeActor,
}

impl Recovered {
    async fn new(reenrolled: bool) -> Self {
        let (directory, path, local, _network, store) = initial_epoch(reenrolled).await;
        store.shutdown().await.unwrap();
        let survivor = Survivor {
            _directory: directory,
            path,
            local,
        };
        survivor
            .db()
            .execute(
                "INSERT INTO recovery_public_key (singleton, public_key, revision) VALUES (1, ?1, 1)
                 ON CONFLICT (singleton) DO UPDATE SET public_key = excluded.public_key",
                [operator_key().verifying_key().to_bytes().as_slice()],
            )
            .unwrap();
        let activation = survivor.membership().log_id().unwrap();
        let intent = intent(2, [2], activation);
        survivor.freeze(activation, &intent.voters);
        pledge(&survivor, None, &intent).await;
        seed(&survivor, &survivor).await;
        let receipt = publish_to(&survivor).await.unwrap();
        assert_eq!(receipt.marker.epoch, 2);
        let path = target(&survivor);
        let gate = Arc::new(ClockGate::default());
        let (network, store) = start_on(&path, receipt.marker, &gate).await;
        Self {
            _survivor: survivor,
            _network: network,
            path,
            marker: receipt.marker,
            gate,
            store,
            returning: host(if reenrolled { 2 } else { 1 }),
        }
    }

    async fn restart(self) -> Self {
        let Self {
            _survivor,
            _network,
            path,
            marker,
            gate,
            store,
            returning,
        } = self;
        store.shutdown().await.unwrap();
        drop(_network);
        let (network, store) = start_on(&path, marker, &gate).await;
        Self {
            _survivor,
            _network: network,
            path,
            marker,
            gate,
            store,
            returning,
        }
    }

    fn next(&self) -> NodeActor {
        NodeActor {
            incarnation: self.returning.incarnation + 1,
            ..self.returning
        }
    }

    fn request(&self) -> RejoinRequest {
        RejoinRequest {
            node: self.returning,
            epoch: None,
            enrolment_public_key: ENROLMENT.into(),
            mesh_public_key: FRESH.into(),
        }
    }

    async fn join(&self) -> Outcome {
        self.store
            .rejoin_survivor(AuthenticatedRejoin::from_authenticated(self.request()))
            .await
            .unwrap()
    }

    async fn cleanup(&self) -> RejoinCleanup {
        let node = row(&self.store, self.returning.node_id).await;
        RejoinCleanup {
            node: self.next(),
            mesh_public_key: FRESH.into(),
            enrolment_public_key: ENROLMENT.into(),
            ledger_revision: node.cluster.ledger_revision,
            revocations_through: fences(&self.store)
                .await
                .revocations
                .keys()
                .next_back()
                .unwrap()
                .index,
            executions: BTreeSet::new(),
            ephemeral: BTreeSet::new(),
            attached: BTreeSet::new(),
            stale_copies: BTreeSet::new(),
        }
    }

    async fn certificate(&self) -> RejoinCertificate {
        RejoinCertificate {
            fingerprint: "leaf-rejoined".into(),
            issuer: ControlCaIssuer {
                node_id: self.marker.node_id,
                ca_fingerprint: control_row(&self.store)
                    .await
                    .cluster
                    .control_ca
                    .unwrap()
                    .fingerprint()
                    .to_owned(),
            },
        }
    }

    async fn advance(
        &self,
        cleanup: &RejoinCleanup,
        certificate: &RejoinCertificate,
        observation: &mut RejoinPromotionObservation,
    ) -> RejoinPromotionStep {
        self.store
            .advance_rejoin_promotion(
                &AuthenticatedRejoinCleanup::from_authenticated(cleanup.node, cleanup.clone()),
                &IssuedRejoinCertificate::from_issued(certificate.clone()),
                observation,
            )
            .await
            .unwrap()
    }

    /// Commit the committed timing profile.
    async fn profile(&self, profile: Option<LossTimingProfile>) {
        self.store
            .database
            .run(move |handle| {
                let tx = handle
                    .connection
                    .transaction()
                    .map_err(crate::database::sql_error)?;
                let mut rows = crate::records::Rows::new(&tx, None);
                match profile {
                    Some(profile) => rows.put(
                        RecordKey::LossTimingProfile,
                        Record::LossTimingProfile(Box::new(profile)),
                    )?,
                    None => rows.put(RecordKey::LossTimingProfile, Record::Pruned)?,
                }
                tx.commit().map_err(crate::database::sql_error)
            })
            .await
            .unwrap();
    }

    /// The domain records, for comparing before and after a refusal.
    fn records(&self) -> Vec<Vec<rusqlite::types::Value>> {
        dump(&self.path).remove("records").unwrap()
    }

    async fn authority(&self) -> LeaderCommandAuthority {
        self.store.leader_command_authority().await.unwrap()
    }
}

async fn start_on(
    path: &Path,
    marker: StoreMarker,
    gate: &Arc<ClockGate>,
) -> (MemoryNetwork, SqliteStore) {
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let mut options = ReplicationOptions::new(
        network
            .attach(PeerIdentity::from_marker(marker, 1))
            .unwrap(),
    );
    options.gate = gate.clone();
    let store = SqliteStore::open_replicated(path, marker, options)
        .await
        .unwrap();
    assert!(store.is_sole_voter().await.unwrap());
    (network, store)
}

fn qualified() -> LossTimingProfile {
    LossTimingProfile {
        version: 1,
        provenance: LossTimingProvenance::MeasuredNative,
        evidence: "Rejoin fixture".into(),
        executions: [(
            Uuid::from_u128(77_001),
            ExecutionLossBounds {
                slow_host_ppm: 1_000_000,
                fast_controller_ppm: 1_000_000,
                stop_host_ns: 1,
                lost_host_ns: 1,
                initiation_real_ns: 1,
                controller_error_ns: 1,
            },
        )]
        .into_iter()
        .collect(),
        mesh_drain: Some(MeshDrainBounds {
            slow_survivor_ppm: 1_000_000,
            fast_observer_ppm: 1_000_000,
            survivor_clock_loss_ns: 1,
            observer_error_ns: 1,
        }),
    }
}

fn rejected(code: ErrorCode) -> Outcome {
    Applied::Rejected(code).into()
}

/// Drain from `start` and promote; returns the step after the full drain.
async fn drain_and_promote(
    r: &Recovered,
    cleanup: &RejoinCleanup,
    certificate: &RejoinCertificate,
    start: u64,
) -> RejoinPromotionStep {
    let mut observation = RejoinPromotionObservation::default();
    r.gate.set(start);
    assert_eq!(
        r.advance(cleanup, certificate, &mut observation).await,
        RejoinPromotionStep::WaitingForMesh
    );
    r.gate.set(start + DRAIN - 1);
    assert_eq!(
        r.advance(cleanup, certificate, &mut observation).await,
        RejoinPromotionStep::WaitingForMesh
    );
    r.gate.set(start + DRAIN);
    r.advance(cleanup, certificate, &mut observation).await
}

#[tokio::test]
async fn a_committed_rejoin_stays_quarantined_until_promotion_after_a_full_drain() {
    let mut r = Recovered::new(false).await;
    r.profile(Some(qualified())).await;
    let old_key = row(&r.store, HOST_ID)
        .await
        .cluster
        .identity
        .mesh_public_key;

    assert_eq!(r.join().await, Applied::Empty.into());
    let node = row(&r.store, HOST_ID).await;
    assert_eq!(node.cluster.incarnation, r.next().incarnation);
    assert_eq!(node.cluster.state, NodeState::Joining);
    assert_eq!(node.cluster.identity.mesh_public_key, FRESH);
    assert_eq!(node.cluster.identity.certificate_fingerprint, None);
    // The revocation is keyed by the committing entry's actual position.
    let applied = applied_index(&r.store).await;
    let journal = fences(&r.store).await;
    let (&revision, fence) = journal.revocations.iter().next_back().unwrap();
    assert_eq!(revision.index, applied);
    assert_eq!(fence.target, r.returning);
    assert_eq!(fence.public_key, old_key);
    assert_eq!(fence.recovery_incarnation, Some(r.next().incarnation));
    assert!(!journal.allows(r.returning, &old_key));
    assert!(!journal.allows(r.next(), FRESH));

    // The same request again commits and changes nothing.
    let before = r.records();
    assert_eq!(r.join().await, Applied::Empty.into());
    assert_eq!(r.records(), before);

    // Quarantine: ordinary activation of the returning incarnation refuses.
    let certificate = r.certificate().await;
    assert_eq!(
        r.store
            .propose(command(
                Actor::Node(NodeActor {
                    node_id: r.marker.node_id,
                    incarnation: 1,
                }),
                9_100,
                None,
                Mutation::ActivateNode {
                    node: r.next(),
                    certificate_fingerprint: "leaf-ordinary".into(),
                    certificate_issuer: certificate.issuer.clone(),
                    control_ca: None,
                },
            ))
            .await
            .unwrap(),
        rejected(ErrorCode::Forbidden)
    );

    // The quarantine survives a restart.
    r = r.restart().await;
    assert_eq!(
        row(&r.store, HOST_ID).await.cluster.state,
        NodeState::Joining
    );

    let cleanup = r.cleanup().await;
    // A report that still holds an attached volume refuses and changes
    // nothing, after the full drain.
    let mut dirty = cleanup.clone();
    dirty.attached.insert(Uuid::from_u128(88));
    let before = r.records();
    assert_eq!(
        drain_and_promote(&r, &dirty, &certificate, SECOND).await,
        RejoinPromotionStep::Refused(ErrorCode::NodeHasReservations)
    );
    assert_eq!(r.records(), before);

    assert_eq!(
        drain_and_promote(&r, &cleanup, &certificate, 100 * SECOND).await,
        RejoinPromotionStep::Promoted
    );
    let node = row(&r.store, HOST_ID).await;
    assert_eq!(node.cluster.state, NodeState::Active);
    assert_eq!(
        node.cluster.identity.certificate_fingerprint.as_deref(),
        Some("leaf-rejoined")
    );
    let journal = fences(&r.store).await;
    assert_eq!(journal.revocations[&revision].cleaned, Some(r.next()));
    assert!(journal.allows(r.next(), FRESH));
    assert!(!journal.allows(r.next(), &old_key));

    // Rerunning needs no new drain: nothing is left to close.
    let before = r.records();
    let mut observation = RejoinPromotionObservation::default();
    assert_eq!(
        r.advance(&cleanup, &certificate, &mut observation).await,
        RejoinPromotionStep::Promoted
    );
    assert_eq!(r.records(), before);
    r = r.restart().await;
    assert_eq!(
        row(&r.store, HOST_ID).await.cluster.state,
        NodeState::Active
    );
    r.store.shutdown().await.unwrap();
}

const HOST_ID: Uuid = Uuid::from_u128(HOST);

async fn applied_index(store: &SqliteStore) -> u64 {
    store
        .database
        .run(|handle| crate::raft::last_applied(&handle.connection))
        .await
        .unwrap()
        .unwrap()
        .index
}

#[tokio::test]
async fn promotion_needs_exclusion_for_every_revocation_it_closes() {
    let r = Recovered::new(true).await;
    r.profile(Some(qualified())).await;
    assert_eq!(r.join().await, Applied::Empty.into());
    let cleanup = r.cleanup().await;
    let certificate = r.certificate().await;
    let journal = fences(&r.store).await;
    let open: Vec<_> = journal
        .revocations
        .iter()
        .filter(|(_, fence)| fence.target.node_id == HOST_ID && fence.cleaned.is_none())
        .map(|(&index, fence)| (index, fence.clone()))
        .collect();
    // Incarnation 1's ordinary revocation and incarnation 2's recovery one.
    assert_eq!(
        open.iter().map(|(_, f)| f.target).collect::<Vec<_>>(),
        [host(1), host(2)]
    );
    assert_eq!(open[0].1.recovery_incarnation, None);
    assert_eq!(open[1].1.recovery_incarnation, Some(3));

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
    let closes = |proofs: &[(usize, MeshProof)]| {
        proofs
            .iter()
            .map(|(at, mesh)| {
                let (index, fence) = &open[*at];
                ClosedRevocation {
                    revocation: index.index,
                    target: fence.target,
                    public_key: fence.public_key.clone(),
                    mesh: mesh.clone(),
                }
            })
            .collect()
    };
    let authority = r.authority().await;
    let promote = |closes, profile_version| {
        MeshFenceCommand::PromoteRejoined(Box::new(PromoteCommand {
            authority,
            cleanup: cleanup.clone(),
            certificate: certificate.clone(),
            profile_version,
            closes,
        }))
    };
    let before = r.records();
    let refusals = [
        // No proof at all, or one for only one of the two revocations.
        (promote(closes(&[]), 1), ErrorCode::VersionConflict),
        (
            promote(closes(&[(1, drained.clone())]), 1),
            ErrorCode::VersionConflict,
        ),
        (
            promote(closes(&[(0, drained.clone())]), 1),
            ErrorCode::VersionConflict,
        ),
        // Read-back is claimed, but an incarnation above one is recorded.
        (
            promote(
                closes(&[(0, drained.clone()), (1, MeshProof::Acknowledged)]),
                1,
            ),
            ErrorCode::VersionConflict,
        ),
        // A drain one nanosecond short.
        (
            promote(
                closes(&[
                    (0, drained.clone()),
                    (
                        1,
                        MeshProof::Drained {
                            start: RenewalInstant {
                                origin: Uuid::from_u128(ORIGIN),
                                elapsed_nanos: SECOND,
                            },
                            end: RenewalInstant {
                                origin: Uuid::from_u128(ORIGIN),
                                elapsed_nanos: SECOND + DRAIN - 1,
                            },
                        },
                    ),
                ]),
                1,
            ),
            ErrorCode::VersionConflict,
        ),
        // A drain across two clock origins.
        (
            promote(
                closes(&[
                    (0, drained.clone()),
                    (
                        1,
                        MeshProof::Drained {
                            start: RenewalInstant {
                                origin: Uuid::from_u128(ORIGIN),
                                elapsed_nanos: SECOND,
                            },
                            end: RenewalInstant {
                                origin: Uuid::from_u128(ORIGIN + 1),
                                elapsed_nanos: SECOND + DRAIN,
                            },
                        },
                    ),
                ]),
                1,
            ),
            ErrorCode::VersionConflict,
        ),
        // Bounds of a profile version that is not the committed one.
        (
            promote(closes(&[(0, drained.clone()), (1, drained.clone())]), 2),
            ErrorCode::PreconditionRequired,
        ),
    ];
    for (command, code) in refusals {
        assert_eq!(
            r.store.propose_rejoin_entry(command).await.unwrap(),
            rejected(code)
        );
    }
    // A proof bound to another key or incarnation than the one recorded.
    let mut wrong: Vec<ClosedRevocation> = closes(&[(0, drained.clone()), (1, drained.clone())]);
    wrong[1].public_key = "another-key".into();
    let mut stale_target: Vec<ClosedRevocation> =
        closes(&[(0, drained.clone()), (1, drained.clone())]);
    stale_target[0].target = host(2);
    // The same proofs out of journal order, or one revocation twice.
    let mut reordered: Vec<ClosedRevocation> =
        closes(&[(0, drained.clone()), (1, drained.clone())]);
    reordered.reverse();
    let twice: Vec<ClosedRevocation> = closes(&[(1, drained.clone()), (1, drained.clone())]);
    for closes in [wrong, stale_target, reordered, twice] {
        assert_eq!(
            r.store
                .propose_rejoin_entry(promote(closes, 1))
                .await
                .unwrap(),
            rejected(ErrorCode::VersionConflict)
        );
    }
    assert_eq!(r.records(), before);
    assert_eq!(
        row(&r.store, HOST_ID).await.cluster.state,
        NodeState::Joining
    );

    // The driver drains once from after both revocations and closes both.
    assert_eq!(
        drain_and_promote(&r, &cleanup, &certificate, SECOND).await,
        RejoinPromotionStep::Promoted
    );
    let journal = fences(&r.store).await;
    for (index, _) in &open {
        assert_eq!(journal.revocations[index].cleaned, Some(r.next()));
    }
    assert!(journal.allows(r.next(), FRESH));
    // The same proofs again find nothing open and refuse without writing.
    let before = r.records();
    assert_eq!(
        r.store
            .propose_rejoin_entry(promote(
                closes(&[(0, drained.clone()), (1, drained.clone())]),
                1
            ))
            .await
            .unwrap(),
        rejected(ErrorCode::VersionConflict)
    );
    assert_eq!(r.records(), before);
    r.store.shutdown().await.unwrap();
}

#[tokio::test]
async fn promotion_waits_for_qualified_bounds_and_a_continuous_clock() {
    let r = Recovered::new(false).await;
    assert_eq!(r.join().await, Applied::Empty.into());
    let cleanup = r.cleanup().await;
    let certificate = r.certificate().await;
    let mut observation = RejoinPromotionObservation::default();
    r.gate.set(SECOND);
    // No committed profile.
    assert_eq!(
        r.advance(&cleanup, &certificate, &mut observation).await,
        RejoinPromotionStep::UnqualifiedProfile
    );
    // Lab-measured bounds outside a lab installation do not qualify.
    r.profile(Some(LossTimingProfile {
        provenance: LossTimingProvenance::MeasuredLab,
        ..qualified()
    }))
    .await;
    assert_eq!(
        r.advance(&cleanup, &certificate, &mut observation).await,
        RejoinPromotionStep::UnqualifiedProfile
    );
    // Qualified, but without mesh drain bounds.
    r.profile(Some(LossTimingProfile {
        mesh_drain: None,
        ..qualified()
    }))
    .await;
    assert_eq!(
        r.advance(&cleanup, &certificate, &mut observation).await,
        RejoinPromotionStep::MeshBoundsUnavailable
    );
    r.profile(Some(qualified())).await;
    assert_eq!(
        r.advance(&cleanup, &certificate, &mut observation).await,
        RejoinPromotionStep::WaitingForMesh
    );
    // A new clock origin restarts the drain.
    *r.gate.0.lock().unwrap() = Some(RenewalInstant {
        origin: Uuid::from_u128(ORIGIN + 1),
        elapsed_nanos: SECOND + DRAIN,
    });
    assert_eq!(
        r.advance(&cleanup, &certificate, &mut observation).await,
        RejoinPromotionStep::WaitingForMesh
    );
    // A missing clock forgets the start.
    *r.gate.0.lock().unwrap() = None;
    assert_eq!(
        r.advance(&cleanup, &certificate, &mut observation).await,
        RejoinPromotionStep::WaitingForMesh
    );
    assert_eq!(
        row(&r.store, HOST_ID).await.cluster.state,
        NodeState::Joining
    );
    r.store.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_authority_epoch_actor_or_sender_is_refused() {
    let r = Recovered::new(false).await;
    r.profile(Some(qualified())).await;
    let authority = r.authority().await;
    let request = r.request();
    let join = |authority| {
        MeshFenceCommand::Rejoin(Box::new(RejoinCommand {
            authority,
            request: request.clone(),
        }))
    };
    let mut old_epoch = authority;
    old_epoch.leader.epoch = canaveral_domain::INITIAL_EPOCH;
    let mut other_installation = authority;
    other_installation.leader.installation_id = Uuid::from_u128(11);
    let mut old_term = authority;
    old_term.term -= 1;
    let mut other_leader = authority;
    other_leader.leader.node_id = Uuid::from_u128(SOURCE);
    let mut old_roster = authority;
    old_roster.membership.index -= 1;
    let mut old_incarnation = authority;
    old_incarnation.leader.incarnation += 1;
    let before = r.records();
    for forged in [
        old_epoch,
        other_installation,
        old_term,
        other_leader,
        old_roster,
        old_incarnation,
    ] {
        assert_eq!(
            r.store.propose_rejoin_entry(join(forged)).await.unwrap(),
            rejected(ErrorCode::Forbidden),
            "{forged:?}"
        );
    }
    // The candidate is a Raft member and never rejoins.
    let mut member = request.clone();
    member.node = NodeActor {
        node_id: r.marker.node_id,
        incarnation: 1,
    };
    assert_eq!(
        r.store
            .rejoin_survivor(AuthenticatedRejoin::from_authenticated(member))
            .await
            .unwrap(),
        rejected(ErrorCode::Forbidden)
    );
    // An offer of the current epoch catches up instead, and a wrong
    // enrolment key is refused.
    let mut current = request.clone();
    current.epoch = Some(r.marker.epoch);
    let mut wrong_key = request.clone();
    wrong_key.enrolment_public_key = "another-enrolment".into();
    for (request, code) in [
        (current, ErrorCode::Forbidden),
        (wrong_key, ErrorCode::InvalidCredentials),
    ] {
        assert_eq!(
            r.store
                .rejoin_survivor(AuthenticatedRejoin::from_authenticated(request))
                .await
                .unwrap(),
            rejected(code)
        );
    }
    assert_eq!(r.records(), before);

    assert_eq!(r.join().await, Applied::Empty.into());
    let cleanup = r.cleanup().await;
    let certificate = r.certificate().await;
    // A rejoin naming the earlier incarnation again is stale.
    let mut again = request.clone();
    again.mesh_public_key = "other-fresh-key".into();
    assert_eq!(
        r.store
            .rejoin_survivor(AuthenticatedRejoin::from_authenticated(again))
            .await
            .unwrap(),
        rejected(ErrorCode::StaleIncarnation)
    );
    // A report from another sender is never proposed.
    let mut observation = RejoinPromotionObservation::default();
    assert_eq!(
        r.store
            .advance_rejoin_promotion(
                &AuthenticatedRejoinCleanup::from_authenticated(r.returning, cleanup.clone()),
                &IssuedRejoinCertificate::from_issued(certificate.clone()),
                &mut observation,
            )
            .await
            .unwrap(),
        RejoinPromotionStep::SenderMismatch
    );
    let before = r.records();
    // A report naming the earlier incarnation is stale.
    // It closes nothing, so it needs no drain and still writes nothing.
    let mut stale = cleanup.clone();
    stale.node = r.returning;
    assert_eq!(
        r.advance(&stale, &certificate, &mut observation).await,
        RejoinPromotionStep::Refused(ErrorCode::StaleIncarnation)
    );
    // A certificate from a CA other than the committing leader's.
    let mut foreign = certificate.clone();
    foreign.issuer.node_id = Uuid::from_u128(SOURCE);
    assert_eq!(
        drain_and_promote(&r, &cleanup, &foreign, 100 * SECOND).await,
        RejoinPromotionStep::Refused(ErrorCode::UntrustedCertificateIssuer)
    );
    let mut forged_ca = certificate.clone();
    forged_ca.issuer.ca_fingerprint = "forged-ca".into();
    assert_eq!(
        drain_and_promote(&r, &cleanup, &forged_ca, 200 * SECOND).await,
        RejoinPromotionStep::Refused(ErrorCode::UntrustedCertificateIssuer)
    );
    // A promotion committed under an old epoch's authority.
    let journal = fences(&r.store).await;
    let (&revision, fence) = journal.revocations.iter().next_back().unwrap();
    assert_eq!(
        r.store
            .propose_rejoin_entry(MeshFenceCommand::PromoteRejoined(Box::new(
                PromoteCommand {
                    authority: old_epoch,
                    cleanup: cleanup.clone(),
                    certificate: certificate.clone(),
                    profile_version: 1,
                    closes: vec![ClosedRevocation {
                        revocation: revision.index,
                        target: fence.target,
                        public_key: fence.public_key.clone(),
                        mesh: MeshProof::Drained {
                            start: RenewalInstant {
                                origin: Uuid::from_u128(ORIGIN),
                                elapsed_nanos: SECOND,
                            },
                            end: RenewalInstant {
                                origin: Uuid::from_u128(ORIGIN),
                                elapsed_nanos: SECOND + DRAIN,
                            },
                        },
                    }],
                }
            )))
            .await
            .unwrap(),
        rejected(ErrorCode::Forbidden)
    );
    assert_eq!(r.records(), before);
    r.store.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_initial_epoch_store_never_proposes_or_applies_a_rejoin() {
    let (_directory, path, local, _network, store) = initial_epoch(false).await;
    let applied = applied_index(&store).await;
    let request = RejoinRequest {
        node: host(1),
        epoch: None,
        enrolment_public_key: ENROLMENT.into(),
        mesh_public_key: FRESH.into(),
    };
    assert_eq!(
        store
            .rejoin_survivor(AuthenticatedRejoin::from_authenticated(request.clone()))
            .await
            .unwrap(),
        rejected(ErrorCode::Forbidden)
    );
    let cleanup = RejoinCleanup {
        node: host(2),
        mesh_public_key: FRESH.into(),
        enrolment_public_key: ENROLMENT.into(),
        ledger_revision: 1,
        revocations_through: 0,
        executions: BTreeSet::new(),
        ephemeral: BTreeSet::new(),
        attached: BTreeSet::new(),
        stale_copies: BTreeSet::new(),
    };
    let certificate = RejoinCertificate {
        fingerprint: "leaf-rejoined".into(),
        issuer: ControlCaIssuer {
            node_id: local.node_id,
            ca_fingerprint: "ca".into(),
        },
    };
    assert_eq!(
        store
            .advance_rejoin_promotion(
                &AuthenticatedRejoinCleanup::from_authenticated(host(2), cleanup.clone()),
                &IssuedRejoinCertificate::from_issued(certificate.clone()),
                &mut RejoinPromotionObservation::default(),
            )
            .await
            .unwrap(),
        RejoinPromotionStep::InitialEpoch
    );
    // Nothing was appended.
    assert_eq!(applied_index(&store).await, applied);

    // Even a forced entry with the leader's own authority is refused at
    // apply on the initial epoch and writes nothing.
    let before = dump(&path).remove("records").unwrap();
    let authority = store.leader_command_authority().await.unwrap();
    assert_eq!(
        store
            .propose_rejoin_entry(MeshFenceCommand::Rejoin(Box::new(RejoinCommand {
                authority,
                request,
            })))
            .await
            .unwrap(),
        rejected(ErrorCode::Forbidden)
    );
    assert_eq!(
        store
            .propose_rejoin_entry(MeshFenceCommand::PromoteRejoined(Box::new(
                PromoteCommand {
                    authority,
                    cleanup,
                    certificate,
                    profile_version: 1,
                    closes: Vec::new(),
                }
            )))
            .await
            .unwrap(),
        rejected(ErrorCode::Forbidden)
    );
    assert_eq!(dump(&path).remove("records").unwrap(), before);
    store.shutdown().await.unwrap();
}

#[path = "store_integration_tests.rs"]
mod store_integration;
