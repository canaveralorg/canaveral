//! The offline rehearsal's opt-in `rejoin` stage. After the verified
//! publication and its fenced starts, it takes the losing survivor back as
//! its next incarnation on the published work image, through the store's
//! own `Join`, `Promote` and membership paths. The survivor's original image
//! is never opened with authority again.
//!
//! The stage stops at learner admission. The normal learner predicate needs
//! the control role, publication removed it, and neither `Join` nor
//! `Promote` restores it, so no snapshot install or catch-up is claimed.
//!
//! Stand-ins: an in-memory network, a test clock, a committed synthetic
//! timing profile, a synthetic fresh mesh key, certificate fingerprint and
//! disposable CA, an empty cleanup report and caller-asserted
//! authentication of the returning node.

use super::*;
use crate::replication::{
    AuthenticatedRejoin, AuthenticatedRejoinCleanup, ConsensusGate, IssuedRejoinCertificate,
    MembershipChange, MembershipError, MembershipIntent, Peer, RejoinPromotionObservation,
    RejoinPromotionStep, RenewalInstant,
};
use canaveral_domain::{
    eligible_control_learner,
    persistence::{RejoinCertificate, RejoinCleanup, RejoinRequest},
    Actor, Applied, Command, ControlCaIssuer, ErrorCode, ExecutionLossBounds, LossTimingProfile,
    LossTimingProvenance, MeshDrainBounds, Mutation, NodeState, Outcome,
};
use std::sync::Mutex;

const SECOND: u64 = 1_000_000_000;
/// The full drain under the test profile's mesh bounds.
const DRAIN: u64 = 20 * SECOND + 2;
const MESH_KEY: &str = "offline-rehearsal-rejoined-mesh-key";
const WRONG_ENROLMENT: &str = "offline-rehearsal-wrong-enrolment";
const CERTIFICATE: &str = "offline-rehearsal-rejoined-certificate";

/// The renewal gate of the other starts, with a clock the stage sets.
#[derive(Default)]
struct RehearsalGate {
    at: Mutex<Option<RenewalInstant>>,
    // The guest path never falls back to the fixture clock.
    boot: Option<fn() -> Option<RenewalInstant>>,
}

impl RehearsalGate {
    fn set(&self, elapsed_nanos: u64) {
        assert!(self.boot.is_none());
        *self.at.lock().unwrap() = Some(RenewalInstant {
            origin: Uuid::from_u128(1),
            elapsed_nanos,
        });
    }
}

impl ConsensusGate for RehearsalGate {
    // The deployed controls run ordinary renewal. Without its membership
    // mode a retained roster pin refuses every request before eligibility.
    fn lease_aware_membership(&self) -> bool {
        true
    }

    fn renewal_clock(&self) -> Option<RenewalInstant> {
        match self.boot {
            Some(sample) => sample(),
            None => *self.at.lock().unwrap(),
        }
    }

    fn requires_leader_proof(&self, command: &Command) -> bool {
        crate::recovery::tests::grant::RenewalGate.requires_leader_proof(command)
    }

    fn is_renewal(&self, command: &Command) -> bool {
        crate::recovery::tests::grant::RenewalGate.is_renewal(command)
    }

    fn renewal_execution_key(&self, command: &Command) -> Option<Uuid> {
        crate::recovery::tests::grant::RenewalGate.renewal_execution_key(command)
    }

    fn retired_renewal_execution_key(&self, command: &Command) -> Option<Uuid> {
        crate::recovery::tests::grant::RenewalGate.retired_renewal_execution_key(command)
    }
}

/// The external samples bound a trial, not the store's internal drain.
struct GuestWindow {
    start: RenewalInstant,
    last: RenewalInstant,
}

impl GuestWindow {
    fn begin(sample: Option<RenewalInstant>) -> Result<Self, Refusal> {
        let start = sample
            .filter(|s| !s.origin.is_nil())
            .ok_or_else(|| Refusal("missing guest clock".into()))?;
        Ok(Self { start, last: start })
    }
    fn observe(&mut self, sample: Option<RenewalInstant>) -> Result<(), Refusal> {
        let now = sample.ok_or_else(|| Refusal("missing guest clock".into()))?;
        if now.origin != self.start.origin
            || now.elapsed_nanos < self.last.elapsed_nanos
            || now.elapsed_nanos - self.start.elapsed_nanos > 75 * SECOND
        {
            return refuse("guest clock discontinuity or mesh drain timeout");
        }
        self.last = now;
        Ok(())
    }
}

/// The publication's stand-in effect, with the domain's own learner rule.
struct DomainRuleEffect {
    publication: Arc<dyn crate::replication::MembershipDomainEffect>,
    /// A generic policy refusal need not have reached the domain predicate.
    evaluated: Mutex<Option<(NodeActor, bool)>>,
}

impl crate::replication::MembershipDomainEffect for DomainRuleEffect {
    fn version(&self) -> &str {
        self.publication.version()
    }

    fn eligible_learner(
        &self,
        node: Option<&canaveral_domain::Node>,
        peer: &Peer,
        ca: &canaveral_domain::PublicControlCa,
        leaf_spki: Option<&[u8]>,
    ) -> bool {
        let actor = NodeActor {
            node_id: peer.identity.node_id,
            incarnation: peer.identity.incarnation,
        };
        let eligible = eligible_control_learner(node, actor, ca, leaf_spki);
        *self.evaluated.lock().unwrap() = Some((actor, eligible));
        eligible
    }

    fn remove_control_authority(
        &self,
        rows: &mut dyn canaveral_domain::persistence::Transaction,
        identity: PeerIdentity,
        position: LogPosition,
    ) -> StorageResult<()> {
        self.publication
            .remove_control_authority(rows, identity, position)
    }
}

/// What the committed state holds for the returning node before `Join`.
struct Returning {
    previous: NodeActor,
    next: NodeActor,
    enrolment: String,
    /// The committed enrolment key as a leaf public key.
    spki: Vec<u8>,
}

/// The returning node from committed public state only, or the fixed
/// reason it cannot be rehearsed.
fn returning(target: &Path, previous: NodeActor) -> Result<Returning, &'static str> {
    let db = Connection::open(target).map_err(|_| "published-store-unreadable")?;
    let rows = crate::records::Rows::new(&db, None);
    let Some(row) = nodes(target).remove(&previous.node_id) else {
        return Err("no-committed-node");
    };
    if row.cluster.incarnation != previous.incarnation {
        return Err("stale-incarnation");
    }
    if row.cluster.state != NodeState::Active {
        return Err("node-not-active");
    }
    let Some(enrolment) = row.cluster.identity.enrolment_public_key.clone() else {
        return Err("no-committed-enrolment");
    };
    let Ok(spki) = base64::engine::general_purpose::STANDARD.decode(&enrolment) else {
        return Err("enrolment-is-not-a-leaf-key");
    };
    if !crate::replication::valid_pin(&spki) {
        return Err("enrolment-is-not-a-leaf-key");
    }
    // A real node reports the copies it holds. The driver cannot.
    match rows.get(&RecordKey::CapacityLedger(previous.node_id)) {
        Ok(Some(Record::CapacityLedger(ledger))) if !ledger.volume_copies.is_empty() => {
            return Err("node-has-volume-copies");
        }
        Ok(None | Some(Record::CapacityLedger(_))) => {}
        _ => return Err("published-store-unreadable"),
    }
    Ok(Returning {
        previous,
        next: NodeActor {
            incarnation: previous
                .incarnation
                .checked_add(1)
                .ok_or("incarnation-exhausted")?,
            ..previous
        },
        enrolment,
        spki,
    })
}

/// Rehearse the losing survivor's return on the published work image.
pub(super) async fn rehearse(
    published: &VerifiedPublication,
    cut: &Cut,
    expected: &Expected<'_>,
    survivor: &FencedSurvivor,
    report: &mut Report,
) -> Result<(), Refusal> {
    let previous = NodeActor {
        node_id: survivor.identity.node_id,
        incarnation: survivor.identity.incarnation,
    };
    let returning = match returning(&published.target, previous) {
        Ok(returning) => returning,
        Err(reason) => {
            report.put("rejoin", format!("skipped:{reason}"));
            return Ok(());
        }
    };
    let mut session = Session::open(published, cut, expected).await?;
    let limit = crate::STARTUP_TIMEOUT * 4;
    let checked = tokio::time::timeout(limit, session.run(&returning, survivor, report)).await;
    // Shut down even if a check refused or timed out.
    session.close().await?;
    checked.or_else(|_| refuse("the rejoin rehearsal timed out"))?
}

/// The published work image, started under the test clock.
struct Session {
    path: PathBuf,
    marker: StoreMarker,
    incarnation: u64,
    effect: Arc<DomainRuleEffect>,
    gate: Arc<RehearsalGate>,
    store: Option<SqliteStore>,
    /// The current start's network, for a test that adds a member to it.
    network: Option<MemoryNetwork>,
}

impl Session {
    async fn open(
        published: &VerifiedPublication,
        cut: &Cut,
        expected: &Expected<'_>,
    ) -> Result<Self, Refusal> {
        Self::open_with_gate(published, cut, expected, RehearsalGate::default()).await
    }

    async fn open_with_gate(
        published: &VerifiedPublication,
        cut: &Cut,
        expected: &Expected<'_>,
        gate: RehearsalGate,
    ) -> Result<Self, Refusal> {
        let mut session = Self {
            path: published.target.clone(),
            marker: expected.marker,
            incarnation: expected.incarnation,
            effect: Arc::new(DomainRuleEffect {
                publication: publication_effect(cut),
                evaluated: Mutex::default(),
            }),
            gate: Arc::new(gate),
            store: None,
            network: None,
        };
        session.start().await?;
        Ok(session)
    }

    async fn start(&mut self) -> Result<(), Refusal> {
        let network = MemoryNetwork::new(1, Arc::new(TokioClock));
        let transport = network
            .attach(PeerIdentity::from_marker(self.marker, self.incarnation))
            .or_else(|_| refuse("could not attach the isolated test transport"))?;
        let mut options = ReplicationOptions::new(transport);
        options.gate = self.gate.clone();
        options.membership_domain_effect = Some(self.effect.clone());
        let store = tokio::time::timeout(
            crate::STARTUP_TIMEOUT * 2,
            SqliteStore::open_replicated(&self.path, self.marker, options),
        )
        .await
        .or_else(|_| refuse("the rejoin start timed out"))?
        .or_else(|_| refuse("the rejoin start refused the published image"))?;
        self.store = Some(store);
        self.network = Some(network);
        Ok(())
    }

    async fn close(&mut self) -> Result<(), Refusal> {
        if let Some(store) = self.store.take() {
            tokio::time::timeout(crate::STARTUP_TIMEOUT, store.shutdown())
                .await
                .or_else(|_| refuse("the rejoin shutdown timed out"))?
                .or_else(|_| refuse("the rejoin shutdown failed"))?;
        }
        Ok(())
    }

    fn store(&self) -> Result<&SqliteStore, Refusal> {
        match &self.store {
            Some(store) => Ok(store),
            None => refuse("the rejoin store is not started"),
        }
    }

    /// Every domain record.
    fn records(&self) -> Vec<Vec<rusqlite::types::Value>> {
        dump(&self.path).remove("records").unwrap_or_default()
    }

    fn row(&self, node: Uuid) -> Result<canaveral_domain::Node, Refusal> {
        match nodes(&self.path).remove(&node) {
            Some(row) => Ok(row),
            None => refuse("a committed node row is missing"),
        }
    }

    /// The managed addition of the returning incarnation as a learner.
    fn learner_intent(
        &self,
        node: &Returning,
        operation: u128,
        expected_revision: crate::replication::Revision,
    ) -> MembershipIntent {
        let marker = StoreMarker {
            node_id: node.next.node_id,
            ..self.marker
        };
        MembershipIntent {
            operation_id: Uuid::from_u128(operation),
            expected_revision,
            change: MembershipChange::AddLearner {
                peer: Peer {
                    identity: PeerIdentity::from_marker(marker, node.next.incarnation),
                    addresses: Vec::new(),
                },
                ca: learner_ca(),
                endpoints: Vec::new(),
                leaf_spki: Some(node.spki.clone()),
            },
        }
    }

    /// Ask for the returning incarnation as a learner and require the
    /// refusal to leave the domain state and roster as they were.
    async fn refused_admission(&self, node: &Returning, operation: u128) -> Result<(), Refusal> {
        let store = self.store()?;
        let revision = || async {
            store
                .view()
                .await
                .ok()
                .and_then(|view| view.committed.revision)
                .ok_or_else(|| Refusal("the committed roster could not be read".into()))
        };
        let before = (self.records(), revision().await?);
        let intent = self.learner_intent(node, operation, before.1);
        match store.prepare_membership(intent).await {
            Err(MembershipError::PolicyRefused) => {}
            Err(_) => return refuse("learner admission failed for another reason"),
            Ok(_) => return refuse("learner admission was accepted"),
        }
        if (self.records(), revision().await?) != before {
            return refuse("a refused admission changed the domain state or roster");
        }
        Ok(())
    }

    async fn join(&self, node: &Returning, enrolment: &str) -> Result<Outcome, Refusal> {
        self.join_offer(node, None, enrolment, MESH_KEY).await
    }

    /// `Join` with every offered field named.
    async fn join_offer(
        &self,
        node: &Returning,
        epoch: Option<u64>,
        enrolment: &str,
        mesh: &str,
    ) -> Result<Outcome, Refusal> {
        self.store()?
            .rejoin_survivor(AuthenticatedRejoin::from_authenticated(RejoinRequest {
                node: node.previous,
                epoch,
                enrolment_public_key: enrolment.into(),
                mesh_public_key: mesh.into(),
            }))
            .await
            .or_else(|_| refuse("the join could not be proposed"))
    }

    /// The exact, empty cleanup report of the returning incarnation: the
    /// recovered state assigns the node nothing and charges it no volume
    /// copy.
    fn exact_cleanup(
        node: &Returning,
        row: &canaveral_domain::Node,
        joined: &canaveral_domain::MeshFences,
    ) -> RejoinCleanup {
        RejoinCleanup {
            node: node.next,
            mesh_public_key: MESH_KEY.into(),
            enrolment_public_key: node.enrolment.clone(),
            ledger_revision: row.cluster.ledger_revision,
            revocations_through: joined.latest_index().unwrap_or_default(),
            executions: BTreeSet::new(),
            ephemeral: BTreeSet::new(),
            attached: BTreeSet::new(),
            stale_copies: BTreeSet::new(),
        }
    }

    /// A certificate from the recovered leader's recorded control CA.
    fn leader_certificate(&self) -> Result<RejoinCertificate, Refusal> {
        let leader = self.row(self.marker.node_id)?;
        let Some(ca) = leader.cluster.control_ca.as_ref() else {
            return refuse("the recovered leader has no recorded control CA");
        };
        Ok(RejoinCertificate {
            fingerprint: CERTIFICATE.into(),
            issuer: ControlCaIssuer {
                node_id: self.marker.node_id,
                ca_fingerprint: ca.fingerprint().to_owned(),
            },
        })
    }

    /// Commit the qualified test timing profile every promotion needs.
    /// False if the store refused it.
    async fn commit_profile(&self) -> Result<bool, Refusal> {
        let profile = self
            .store()?
            .propose(crate::tests::command(
                Actor::Internal,
                0x7e_0001,
                None,
                Mutation::SetLossTimingProfile {
                    profile: Box::new(test_profile()),
                },
            ))
            .await
            .or_else(|_| refuse("the test timing profile could not be proposed"))?;
        Ok(profile == Applied::Empty.into())
    }

    async fn advance(
        &self,
        sender: NodeActor,
        cleanup: &RejoinCleanup,
        certificate: &RejoinCertificate,
        observation: &mut RejoinPromotionObservation,
    ) -> Result<RejoinPromotionStep, Refusal> {
        self.store()?
            .advance_rejoin_promotion(
                &AuthenticatedRejoinCleanup::from_authenticated(sender, cleanup.clone()),
                &IssuedRejoinCertificate::from_issued(certificate.clone()),
                observation,
            )
            .await
            .or_else(|_| refuse("the promotion could not be attempted"))
    }

    /// One attempt through a full drain on the test clock from `start`,
    /// which must not finish a nanosecond early.
    async fn drained(
        &self,
        cleanup: &RejoinCleanup,
        certificate: &RejoinCertificate,
        start: u64,
    ) -> Result<RejoinPromotionStep, Refusal> {
        let mut observation = RejoinPromotionObservation::default();
        if let Some(sample) = self.gate.boot {
            // Each observation starts afresh. Only the store can end a drain.
            let mut window = GuestWindow::begin(sample())?;
            let first = self
                .advance(cleanup.node, cleanup, certificate, &mut observation)
                .await?;
            if first != RejoinPromotionStep::WaitingForMesh {
                return refuse("the guest did not enter the mesh drain");
            }
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                window.observe(sample())?;
                let step = self
                    .advance(cleanup.node, cleanup, certificate, &mut observation)
                    .await?;
                if step != RejoinPromotionStep::WaitingForMesh {
                    window.observe(sample())?;
                    if step == RejoinPromotionStep::Promoted {
                        println!(
                            "GUEST promotion-observations before_ns={} after_ns={}",
                            window.start.elapsed_nanos, window.last.elapsed_nanos
                        );
                    }
                    return Ok(step);
                }
            }
        }
        for elapsed in [start, start + DRAIN - 1] {
            self.gate.set(elapsed);
            let step = self
                .advance(cleanup.node, cleanup, certificate, &mut observation)
                .await?;
            if step != RejoinPromotionStep::WaitingForMesh {
                return refuse("the promotion did not wait for the full drain");
            }
        }
        self.gate.set(start + DRAIN);
        self.advance(cleanup.node, cleanup, certificate, &mut observation)
            .await
    }

    async fn run(
        &mut self,
        node: &Returning,
        survivor: &FencedSurvivor,
        report: &mut Report,
    ) -> Result<(), Refusal> {
        let id = node.previous.node_id;
        let before = self.records();
        if self.join(node, WRONG_ENROLMENT).await? != rejected(ErrorCode::InvalidCredentials)
            || self.records() != before
        {
            return refuse("a wrong enrolment key was accepted or changed domain records");
        }
        report.put("rejoin_wrong_enrolment", "refused");
        self.refused_admission(node, 1).await?;
        report.put("rejoin_early_admission", "refused");

        let others = self.others(id);
        let fences = fences(&self.path);
        match self.join(node, &node.enrolment).await? {
            Outcome::V1(Applied::Empty) => {}
            outcome if outcome == rejected(ErrorCode::NodeHasReservations) => {
                if self.records() != before {
                    return refuse("a refused join changed the domain state");
                }
                report.put("rejoin", "skipped:node-has-demands");
                return Ok(());
            }
            _ => return refuse("the store refused the join for another reason"),
        }
        let joined = self.fences_after_join(node, &fences)?;
        let row = self.row(id)?;
        if row.cluster.state != NodeState::Joining
            || row.cluster.incarnation != node.next.incarnation
            || row.cluster.identity.mesh_public_key != MESH_KEY
            || row.cluster.roles.control
            || joined.allows(node.next, MESH_KEY)
            || self.others(id) != others
        {
            return refuse("the joined node is not alone in quarantine");
        }
        report.put("rejoin_join", "quarantined");

        self.close().await?;
        self.start().await?;
        if self.row(id)? != row || super::fences(&self.path) != joined {
            return refuse("the quarantine did not survive a restart");
        }
        report.put("rejoin_quarantine_restart", "verified");
        self.refused_admission(node, 2).await?;
        report.put("rejoin_quarantine_admission", "refused");

        if !self.commit_profile().await? {
            report.put("rejoin", "skipped:test-timing-profile-refused");
            return Ok(());
        }

        let cleanup = Self::exact_cleanup(node, &row, &joined);
        let certificate = self.leader_certificate()?;

        let before = self.records();
        self.gate.set(SECOND);
        let mismatched = self
            .advance(
                node.previous,
                &cleanup,
                &certificate,
                &mut RejoinPromotionObservation::default(),
            )
            .await?;
        let stale = RejoinCleanup {
            revocations_through: cleanup.revocations_through.saturating_sub(1),
            ..cleanup.clone()
        };
        let stale = self.drained(&stale, &certificate, 100 * SECOND).await?;
        let wrong = RejoinCleanup {
            enrolment_public_key: WRONG_ENROLMENT.into(),
            ..cleanup.clone()
        };
        let wrong = self.drained(&wrong, &certificate, 200 * SECOND).await?;
        if mismatched != RejoinPromotionStep::SenderMismatch
            || stale != RejoinPromotionStep::Refused(ErrorCode::VersionConflict)
            || wrong != RejoinPromotionStep::Refused(ErrorCode::InvalidCredentials)
            || self.records() != before
        {
            return refuse("wrong cleanup evidence was accepted or changed domain records");
        }
        report.put("rejoin_wrong_cleanup_refusals", 3);

        if self.drained(&cleanup, &certificate, 300 * SECOND).await?
            != RejoinPromotionStep::Promoted
        {
            return refuse("exact cleanup and a full drain did not promote the node");
        }
        let promoted = self.row(id)?;
        let mut closed = joined.clone();
        for fence in closed.revocations.values_mut() {
            if fence.target.node_id == id && fence.cleaned.is_none() {
                fence.cleaned = Some(node.next);
            }
        }
        if promoted.cluster.state != NodeState::Active
            || promoted.cluster.control_ca.is_some()
            || super::fences(&self.path) != closed
            || !closed.allows(node.next, MESH_KEY)
            || self.others(id) != others
        {
            return refuse("the promotion changed more than the returning node's quarantine");
        }
        report.put("rejoin_promotion", "promoted");
        report.put("rejoin_other_revocations", "unchanged");

        // Name the missing predicate from the committed row: the control
        // role alone, shown on an uncommitted copy of it.
        let ca = learner_ca();
        let eligible = |row: &canaveral_domain::Node| {
            eligible_control_learner(Some(row), node.next, &ca, Some(&node.spki))
        };
        let mut with_role = promoted.clone();
        with_role.cluster.roles.control = true;
        if eligible(&promoted) || !eligible(&with_role) {
            return refuse("the control role is not the one missing learner predicate");
        }
        *self.effect.evaluated.lock().unwrap() = None;
        self.refused_admission(node, 3).await?;
        if self.effect.evaluated.lock().unwrap().take() != Some((node.next, false)) {
            return refuse("learner admission did not reach the returning node's domain rule");
        }
        report.put("rejoin_admission", "refused");
        report.put("rejoin_admission_rule", "refused");
        report.put("rejoin_admission_missing", "control-role");

        survivor.check(self.store()?).await?;
        report.put("rejoin_original_image", "still-refused");
        report.put("rejoin_learner", "skipped:control-role-not-restored");
        report.put("rejoin", "incomplete:control-role-not-restored");
        Ok(())
    }

    /// Every node row but the returning one.
    fn others(&self, returning: Uuid) -> BTreeMap<Uuid, canaveral_domain::Node> {
        let mut rows = nodes(&self.path);
        rows.remove(&returning);
        rows
    }

    /// The journal after `Join`: every earlier revocation as it was, except
    /// that one of the returning node's previous incarnation is now marked
    /// for the next, or added with that mark.
    fn fences_after_join(
        &self,
        node: &Returning,
        before: &canaveral_domain::MeshFences,
    ) -> Result<canaveral_domain::MeshFences, Refusal> {
        let after = super::fences(&self.path);
        let own: Vec<_> = after
            .revocations
            .iter()
            .filter(|(_, fence)| fence.target == node.previous)
            .collect();
        let [(at, fence)] = own.as_slice() else {
            return refuse("the join did not leave one revocation of the old incarnation");
        };
        let mut expected = before.clone();
        expected.revocations.insert(**at, (*fence).clone());
        if expected != after
            || fence.recovery_incarnation != Some(node.next.incarnation)
            || fence.cleaned.is_some()
            || before
                .revocations
                .get(at)
                .is_some_and(|old| old.public_key != fence.public_key)
        {
            return refuse("the join changed another revocation");
        }
        Ok(after)
    }
}

/// A disposable learner CA that can sign trust checkpoints, so admission
/// reaches the learner rule rather than refusing the certificate.
fn learner_ca() -> canaveral_domain::PublicControlCa {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let der = params.self_signed(&key).unwrap();
    canaveral_domain::PublicControlCa::from_der(der.der()).unwrap()
}

fn rejected(code: ErrorCode) -> Outcome {
    Applied::Rejected(code).into()
}

/// A synthetic qualified profile, committed only to the disposable image.
fn test_profile() -> LossTimingProfile {
    LossTimingProfile {
        version: 1,
        provenance: LossTimingProvenance::MeasuredNative,
        evidence: "Offline rehearsal stand-in".into(),
        executions: [(
            Uuid::from_u128(1),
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

#[path = "rejoin_control_tests.rs"]
mod control;

#[path = "return_lost_tests.rs"]
pub(super) mod return_lost;

#[path = "rejoin_lab_bridge_tests.rs"]
pub(in crate::recovery::tests::publish) mod lab_bridge;

// ---------------------------------------------------------------------------
// Regular tests on private fixture stores.

/// Two of four survivors whose frozen rows record the same enrolment key,
/// and optionally charge the returning one a volume copy.
async fn enrolled_pair(volume_copy: bool) -> (Survivor, Survivor) {
    let candidate = Survivor::with_snapshot(CANDIDATE, false).await;
    let source = Survivor::with_snapshot(SOURCE, true).await;
    pin_solo_roster(&candidate).await;
    pin_solo_roster(&source).await;
    let activation = candidate.membership().log_id().unwrap();
    plant_roster(&[&candidate, &source], 4, activation);
    let spki = rcgen::PublicKeyData::subject_public_key_info(&rcgen::KeyPair::generate().unwrap());
    let enrolment = base64::engine::general_purpose::STANDARD.encode(spki);
    let id = Uuid::from_u128(SOURCE);
    for survivor in [&candidate, &source] {
        let mut row = nodes(&survivor.path).remove(&id).unwrap();
        row.cluster.identity.enrolment_public_key = Some(enrolment.clone());
        let db = survivor.db();
        let mut rows = crate::records::Rows::new(&db, None);
        if volume_copy {
            let mut ledger = match rows.get(&RecordKey::CapacityLedger(id)).unwrap() {
                Some(Record::CapacityLedger(ledger)) => ledger,
                _ => Default::default(),
            };
            ledger.volume_copies.insert(Uuid::from_u128(9), 1);
            rows.put(
                RecordKey::CapacityLedger(id),
                Record::CapacityLedger(ledger),
            )
            .unwrap();
        }
        rows.put(node_key(id), Record::Resource(Resource::Node(row)))
            .unwrap();
    }
    (candidate, source)
}

async fn rejoin_run(survivors: &[&Survivor]) -> Report {
    let root = Root::new(survivors);
    let (_, digest) = root.derive_and_sign(survivors.len()).await;
    root.run(Stage::Rejoin, &digest).await.unwrap()
}

#[tokio::test]
async fn the_driver_quarantines_and_promotes_the_losing_survivor_but_admits_no_learner() {
    let (candidate, source) = enrolled_pair(false).await;
    let originals = [frozen_bytes(&candidate), frozen_bytes(&source)];
    let result = rejoin_run(&[&candidate, &source]).await;

    for (key, value) in [
        ("stage", "rejoin"),
        ("survivor_0_renewal_roster_pinned", "true"),
        ("survivor_1_renewal_roster_pinned", "true"),
        ("readback", "verified"),
        ("first_start", "verified"),
        ("restart", "verified"),
        ("rejoin_wrong_enrolment", "refused"),
        ("rejoin_early_admission", "refused"),
        ("rejoin_join", "quarantined"),
        ("rejoin_quarantine_restart", "verified"),
        ("rejoin_quarantine_admission", "refused"),
        ("rejoin_wrong_cleanup_refusals", "3"),
        ("rejoin_promotion", "promoted"),
        ("rejoin_other_revocations", "unchanged"),
        ("rejoin_admission", "refused"),
        ("rejoin_admission_rule", "refused"),
        ("rejoin_admission_missing", "control-role"),
        ("rejoin_original_image", "still-refused"),
        ("rejoin_learner", "skipped:control-role-not-restored"),
        ("rejoin", "incomplete:control-role-not-restored"),
        ("inputs_unchanged", "true"),
    ] {
        assert_eq!(result.get(key), Some(value), "{key}");
    }
    assert_eq!([frozen_bytes(&candidate), frozen_bytes(&source)], originals);
    let printed = format!("{:?}", result.0);
    for id in [candidate.local.node_id, source.local.node_id] {
        assert!(!printed.contains(&id.to_string()));
    }
    for secret in [MESH_KEY, CERTIFICATE] {
        assert!(!printed.contains(secret));
    }
}

#[tokio::test]
async fn the_driver_skips_a_rejoin_it_cannot_rehearse_from_committed_state() {
    // No committed enrolment key.
    let candidate = Survivor::with_snapshot(CANDIDATE, false).await;
    let source = Survivor::with_snapshot(SOURCE, true).await;
    let activation = candidate.membership().log_id().unwrap();
    plant_roster(&[&candidate, &source], 4, activation);
    let missing = rejoin_run(&[&candidate, &source]).await;
    assert_eq!(missing.get("restart"), Some("verified"));
    assert_eq!(
        missing.get("rejoin"),
        Some("skipped:no-committed-enrolment")
    );
    assert_eq!(missing.get("rejoin_join"), None);

    // A decodable string can still be an invalid leaf pin. A valid key
    // cannot make a stale or exhausted incarnation eligible, either.
    let id = Uuid::from_u128(SOURCE);
    let mut row = nodes(&source.path).remove(&id).unwrap();
    let write = |row: &canaveral_domain::Node| {
        let db = source.db();
        crate::records::Rows::new(&db, None)
            .put(node_key(id), Record::Resource(Resource::Node(row.clone())))
            .unwrap();
    };
    row.cluster.identity.enrolment_public_key =
        Some(base64::engine::general_purpose::STANDARD.encode([1, 2, 3]));
    write(&row);
    assert_eq!(
        returning(&source.path, actor(&row)).err(),
        Some("enrolment-is-not-a-leaf-key")
    );
    let previous = actor(&row);
    let spki = rcgen::PublicKeyData::subject_public_key_info(&rcgen::KeyPair::generate().unwrap());
    row.cluster.identity.enrolment_public_key =
        Some(base64::engine::general_purpose::STANDARD.encode(spki));
    row.cluster.incarnation = u64::MAX;
    write(&row);
    assert_eq!(
        returning(&source.path, previous).err(),
        Some("stale-incarnation")
    );
    assert_eq!(
        returning(&source.path, actor(&row)).err(),
        Some("incarnation-exhausted")
    );

    // A volume copy whose presence on the node the driver cannot report.
    let (candidate, source) = enrolled_pair(true).await;
    let held = rejoin_run(&[&candidate, &source]).await;
    assert_eq!(held.get("rejoin"), Some("skipped:node-has-volume-copies"));
    assert_eq!(held.get("rejoin_join"), None);

    // No publication, so nothing to return to.
    let (candidate, source) = enrolled_pair(false).await;
    source.extend(source.applied().committed_leader_id().term + 1);
    let unpublished = rejoin_run(&[&candidate, &source]).await;
    assert_eq!(
        unpublished.get("rejoin"),
        Some("skipped:publication-skipped")
    );

    // One of two has no other survivor.
    let lone = lone_with_retained_history().await;
    let lone = rejoin_run(&[&lone]).await;
    assert_eq!(lone.get("rejoin"), Some("skipped:no-other-survivor"));
}
