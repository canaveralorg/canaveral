//! Gate 3: the published store keeps the selected survivor's renewal
//! cutoff, promise reservations and loss anchor, all measured on that
//! survivor's clock. Starting the recovery epoch must never shorten one of
//! them, whatever clock origin the candidate's controlled clock reports,
//! including an origin a cloned or restored machine reused.

use super::intake::{approval, operator_key, sign, NOW};
use super::*;
use crate::replication::{
    loss_history::{anchored_authority, save_test_anchor},
    renewal::{
        origin_bound_cutoff, origin_bound_journal, save_origin_bound_cutoff,
        save_origin_bound_journal, OriginBoundCutoff, OriginBoundJournal,
    },
    ConsensusGate, LeaderCommandAuthority, LossSubject, MembershipDomainEffect, PromiseRequest,
    PromiseScope, RenewalCutoff,
};
use std::{path::Path, sync::Mutex};

const CANDIDATE: u128 = 1;
const SOURCE: u128 = 2;
/// The origin of the selected survivor's clock when it froze.
const ORIGIN: u128 = 0x51;
/// Its elapsed reading at the copied cutoff and watermark.
const CUT: u64 = 5_000_000_000;
/// The original hold of the copied promise reservation.
const HOLD: u64 = 2_000_000_000;
const HOUR: u64 = 3_600_000_000_000;

fn at(origin: u128, elapsed_nanos: u64) -> RenewalInstant {
    RenewalInstant {
        origin: Uuid::from_u128(origin),
        elapsed_nanos,
    }
}

/// The candidate's suspend-counting clock, set by each test.
#[derive(Default)]
struct ClockGate(Mutex<Option<RenewalInstant>>);

impl ClockGate {
    fn set(&self, now: RenewalInstant) {
        *self.0.lock().unwrap() = Some(now);
    }
}

impl ConsensusGate for ClockGate {
    fn renewal_clock(&self) -> Option<RenewalInstant> {
        *self.0.lock().unwrap()
    }
}

/// Cluster's control-role effect, so publication can drop old issuers.
struct ControlEffect;

impl MembershipDomainEffect for ControlEffect {
    fn version(&self) -> &str {
        "test-control-role/1"
    }

    fn eligible_learner(
        &self,
        _: Option<&canaveral_domain::Node>,
        _: &crate::replication::Peer,
        _: &canaveral_domain::PublicControlCa,
        _: Option<&[u8]>,
    ) -> bool {
        true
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

/// A replicated store that ran its own installation, stopped with the
/// operator's recovery key registered.
struct Survivor {
    _directory: tempfile::TempDir,
    path: PathBuf,
    local: StoreMarker,
}

impl Survivor {
    async fn new(node: u128) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.db");
        let local = StoreMarker {
            installation_id: Uuid::from_u128(10),
            node_id: Uuid::from_u128(node),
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
        store.shutdown().await.unwrap();
        let survivor = Self {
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
        survivor
    }

    fn db(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    fn activation(&self) -> LogId {
        raft_state::<Membership>(&self.db(), raft::MEMBERSHIP)
            .unwrap()
            .unwrap()
            .log_id()
            .unwrap()
    }

    fn applied(&self) -> LogId {
        raft::last_applied(&self.db()).unwrap().unwrap()
    }

    fn freeze(&self, activation: LogId, voters: &BTreeSet<Uuid>) {
        save_raft_state(
            &self.db(),
            raft::MEMBERSHIP,
            &stored_membership(activation, vec![voters.clone()]),
        )
        .unwrap();
    }

    /// Append an unapplied entry, which makes this log the longer one.
    fn extend(&self, term: u64) {
        let id = position(term, self.local.node_id.as_u128(), self.applied().index + 1);
        self.db()
            .execute(
                "INSERT INTO raft_log (position, entry) VALUES (?1, ?2)",
                params![
                    sql_index(id.index).unwrap(),
                    encode(&Entry {
                        log_id: id,
                        payload: Payload::Blank,
                    })
                    .unwrap()
                ],
            )
            .unwrap();
    }

    /// The origin-bound local state a survivor keeps when it freezes: a
    /// renewal floor stamped at `CUT`, one promise reservation and a loss
    /// anchor of its old-epoch leadership.
    fn hold(&self, generation: Option<(Uuid, u64)>) -> (LogPosition, LeaderCommandAuthority) {
        let db = self.db();
        let applied = self.applied();
        let floor = LogPosition::from_log_id(&applied);
        save_origin_bound_cutoff(&db, floor, Some(at(ORIGIN, CUT)), None).unwrap();
        let leader = PeerIdentity::from_marker(self.local, 1);
        let request = PromiseRequest {
            target: LossSubject {
                node_id: Uuid::from_u128(30),
                incarnation: 1,
            },
            execution: None,
            scope: PromiseScope::Legacy(vec![leader]),
            challenge: Uuid::from_u128(31),
            sent: at(0x77, 9),
            duration_nanos: canaveral_domain::LEASE_DURATION_NS,
        };
        // Started just before the watermark: by the survivor's clock the
        // hold ends at CUT + HOLD - 1.
        save_origin_bound_journal(&db, request, CUT - 1, HOLD, at(ORIGIN, CUT), generation)
            .unwrap();
        let authority = LeaderCommandAuthority {
            leader,
            term: applied.committed_leader_id().term,
            membership: crate::replication::Revision::from_log_id(self.activation()),
        };
        save_test_anchor(&db, authority, at(ORIGIN, CUT)).unwrap();
        (floor, authority)
    }
}

/// A published store of the recovery epoch and what its source copied.
struct Published {
    _survivors: Vec<Survivor>,
    path: PathBuf,
    marker: StoreMarker,
    floor: LogPosition,
    authority: LeaderCommandAuthority,
}

async fn pledge(candidate: &Survivor, source: Option<&Survivor>, intent: &Intent) {
    let signed = sign(approval(intent));
    let own = intake(
        RecoveryEntry::Enabled,
        &candidate.path,
        candidate.local,
        signed.clone(),
        None,
        NOW,
    )
    .await
    .unwrap();
    if let Some(source) = source {
        let receipt = intake(
            RecoveryEntry::Enabled,
            &source.path,
            source.local,
            signed,
            Some(CandidateProof {
                authenticated_candidate: candidate.local,
                receipt: own,
            }),
            NOW,
        )
        .await
        .unwrap();
        record_receipt(&candidate.path, candidate.local, source.local, receipt)
            .await
            .unwrap();
    }
}

async fn seed(candidate: &Survivor, selected: &Survivor) -> SeedReceipt {
    let mut prepared = prepare_seed(
        &candidate.path,
        candidate.local,
        &selected.path,
        ReplayGate {
            selected: PeerIdentity::from_marker(selected.local, 1),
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
    assert_eq!(prepared.journal(clock_sample(1, 0)).await.unwrap(), None);
    prepared
        .journal(clock_sample(1, 10))
        .await
        .unwrap()
        .unwrap()
}

fn intent(voters: u128, lost: impl IntoIterator<Item = u128>, activation: LogId) -> Intent {
    Intent {
        approval_id: Uuid::from_u128(77),
        installation_id: Uuid::from_u128(10),
        epoch: canaveral_domain::INITIAL_EPOCH,
        candidate: Uuid::from_u128(CANDIDATE),
        activation: LogPosition::from_log_id(&activation),
        voters: (1..=voters).map(Uuid::from_u128).collect(),
        fenced: lost.into_iter().map(Uuid::from_u128).collect(),
        fenced_hosts: BTreeSet::new(),
    }
}

async fn finish(
    survivors: Vec<Survivor>,
    holds: (LogPosition, LeaderCommandAuthority),
) -> Published {
    let candidate = &survivors[0];
    let receipt = publish(
        RecoveryEntry::Enabled,
        &candidate.path,
        candidate.local,
        Arc::new(ControlEffect),
    )
    .await
    .unwrap();
    let path = publication_target(&candidate.path).unwrap();
    Published {
        _survivors: survivors,
        path,
        marker: receipt.marker,
        floor: holds.0,
        authority: holds.1,
    }
}

/// Two survivors of four. The other survivor's log is longer, so the
/// candidate publishes that survivor's image and local state (D123).
async fn from_another_survivor(generation: Option<(Uuid, u64)>) -> Published {
    let candidate = Survivor::new(CANDIDATE).await;
    let source = Survivor::new(SOURCE).await;
    let activation = candidate.activation();
    let intent = intent(4, [3, 4], activation);
    candidate.freeze(activation, &intent.voters);
    source.freeze(activation, &intent.voters);
    source.extend(candidate.applied().committed_leader_id().term + 1);
    let holds = source.hold(generation);
    pledge(&candidate, Some(&source), &intent).await;
    let selected = seed(&candidate, &source).await;
    assert_eq!(selected.selected.local, source.local);
    assert_eq!(selected.boot_node_id, candidate.local.node_id);
    finish(vec![candidate, source], holds).await
}

/// The lone survivor of two publishes its own log and local state.
async fn from_a_lone_survivor() -> Published {
    let candidate = Survivor::new(CANDIDATE).await;
    let activation = candidate.activation();
    let intent = intent(2, [2], activation);
    candidate.freeze(activation, &intent.voters);
    let holds = candidate.hold(Some((Uuid::from_u128(0xE1), 3)));
    pledge(&candidate, None, &intent).await;
    assert_eq!(
        seed(&candidate, &candidate).await.selected.local,
        candidate.local
    );
    finish(vec![candidate], holds).await
}

/// An independent copy of a closed published store, so each case starts
/// from the same copied state.
fn copy(path: &Path) -> (tempfile::TempDir, PathBuf) {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    assert!(!Path::new(&wal).exists());
    let directory = tempfile::tempdir().unwrap();
    let copy = directory.path().join("store.db");
    std::fs::copy(path, &copy).unwrap();
    (directory, copy)
}

async fn start(path: &Path, marker: StoreMarker, gate: &Arc<ClockGate>) -> SqliteStore {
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
    store
}

fn cutoff_state(path: &Path) -> OriginBoundCutoff {
    origin_bound_cutoff(&Connection::open(path).unwrap()).unwrap()
}

fn journal(path: &Path) -> OriginBoundJournal {
    origin_bound_journal(&Connection::open(path).unwrap()).unwrap()
}

/// Start a copy of `published` on a candidate clock first reading `first`.
/// The copied cutoff is never admitted: the first sample stamps a fresh one,
/// which later starts on the same unbroken clock keep, and a new origin
/// restarts again.
async fn assert_fresh_cutoff(published: &Published, case: &str, first: RenewalInstant) {
    let (_directory, path) = copy(&published.path);
    // Publication copied the selected survivor's samples unchanged.
    assert_eq!(
        cutoff_state(&path),
        (Some(published.floor), Some(at(ORIGIN, CUT)), None),
        "{case}"
    );
    let gate = Arc::new(ClockGate::default());
    gate.set(first);
    let store = start(&path, published.marker, &gate).await;
    let fresh = Some(RenewalCutoff {
        through: published.floor,
        at: first,
    });
    assert_eq!(store.renewal_cutoff().await.unwrap(), fresh, "{case}");
    store.shutdown().await.unwrap();

    // A restart on the candidate's own unbroken clock keeps its own cutoff.
    // Only the publication's first start forgets.
    gate.set(RenewalInstant {
        elapsed_nanos: first.elapsed_nanos + HOUR,
        ..first
    });
    let store = start(&path, published.marker, &gate).await;
    assert_eq!(store.renewal_cutoff().await.unwrap(), fresh, "{case}");
    store.shutdown().await.unwrap();

    // A reboot of the candidate restarts the wait again, as for any store.
    let reboot = at(0xB2, 3);
    gate.set(reboot);
    let store = start(&path, published.marker, &gate).await;
    assert_eq!(
        store.renewal_cutoff().await.unwrap(),
        Some(RenewalCutoff {
            through: published.floor,
            at: reboot,
        }),
        "{case}"
    );
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_copied_renewal_cutoff_restarts_in_full_on_the_candidates_clock() {
    let published = from_another_survivor(Some((Uuid::from_u128(0xE1), 3))).await;
    for (case, first) in [
        ("another origin", at(0xC1, 7)),
        // A cloned or restored machine reporting the source's origin: by
        // that origin the copied cutoff is an hour old.
        ("reused origin, ahead", at(ORIGIN, CUT + HOUR)),
        // Behind the copied reading: catching up to it must not pay either.
        ("reused origin, behind", at(ORIGIN, CUT / 2)),
    ] {
        assert_fresh_cutoff(&published, case, first).await;
    }
}

#[tokio::test]
async fn a_lone_survivors_own_cutoff_also_restarts_in_full() {
    let published = from_a_lone_survivor().await;
    // Even the same machine with the same boot origin earns no credit: the
    // published store is a new store, and its first start forgets.
    assert_fresh_cutoff(&published, "same origin, ahead", at(ORIGIN, CUT + HOUR)).await;
}

/// An unavailable clock and a nil boot ID both leave the publication
/// fenced until the first usable sample on the candidate.
#[tokio::test]
async fn first_recovery_start_without_a_clock_origin_keeps_every_wait_unpaid() {
    let published = from_another_survivor(None).await;
    for initial in [None, Some(at(0, CUT + HOUR))] {
        let (_directory, path) = copy(&published.path);
        let gate = Arc::new(ClockGate::default());
        if let Some(sample) = initial {
            gate.set(sample);
        }
        let store = start(&path, published.marker, &gate).await;
        assert_eq!(store.renewal_cutoff().await.unwrap(), None, "{initial:?}");
        assert_eq!(cutoff_state(&path), (Some(published.floor), None, None));
        store.refresh_promise_reservations().await.unwrap();
        assert_eq!(journal(&path), (vec![(CUT - 1, HOLD)], None, true));
        let first = at(ORIGIN, CUT + 2 * HOUR);
        gate.set(first);
        assert_eq!(
            store.renewal_cutoff().await.unwrap(),
            Some(RenewalCutoff {
                through: published.floor,
                at: first
            })
        );
        store.refresh_promise_reservations().await.unwrap();
        assert_eq!(
            journal(&path),
            (vec![(first.elapsed_nanos, HOLD)], Some(first), false)
        );
        store.shutdown().await.unwrap();
    }
}

/// Each copied reservation keeps its full original hold, restarted from the
/// candidate's first qualified sample, and again after every restart.
#[tokio::test]
async fn copied_promise_reservations_hold_in_full_from_the_candidates_first_sample() {
    for (case, generation) in [
        ("with a clock session", Some((Uuid::from_u128(0xE1), 3))),
        ("from a journal before clock sessions", None),
    ] {
        let published = from_another_survivor(generation).await;
        for (origin, first) in [(0xC1, 7), (ORIGIN, CUT + HOUR), (ORIGIN, CUT / 2)] {
            let (_directory, path) = copy(&published.path);
            let path = path.as_path();
            assert_eq!(
                journal(path),
                (vec![(CUT - 1, HOLD)], Some(at(ORIGIN, CUT)), false),
                "{case}"
            );
            let gate = Arc::new(ClockGate::default());
            gate.set(at(origin, first));
            let store = start(path, published.marker, &gate).await;
            assert_eq!(journal(path), (vec![(CUT - 1, HOLD)], None, true), "{case}");
            store.refresh_promise_reservations().await.unwrap();
            assert_eq!(
                journal(path),
                (vec![(first, HOLD)], Some(at(origin, first)), false),
                "{case}"
            );
            gate.set(at(origin, first + HOLD - 1));
            store.refresh_promise_reservations().await.unwrap();
            assert_eq!(journal(path).0, [(first, HOLD)], "{case}");
            store.shutdown().await.unwrap();

            // A restart loses clock continuity: the hold restarts in full.
            let restarted = first + HOLD - 1;
            let store = start(path, published.marker, &gate).await;
            store.refresh_promise_reservations().await.unwrap();
            assert_eq!(journal(path).0, [(restarted, HOLD)], "{case}");
            gate.set(at(origin, restarted + HOLD - 1));
            store.refresh_promise_reservations().await.unwrap();
            assert_eq!(journal(path).0, [(restarted, HOLD)], "{case}");
            gate.set(at(origin, restarted + HOLD));
            store.refresh_promise_reservations().await.unwrap();
            assert!(journal(path).0.is_empty(), "{case}");
            store.shutdown().await.unwrap();
        }
    }
}

/// The copied loss anchor names the old epoch's leadership, which no
/// recovery-epoch authority can match, and the first start discards it.
#[tokio::test]
async fn a_copied_loss_anchor_names_the_old_epoch_and_never_survives_start() {
    let published = from_another_survivor(None).await;
    let path = &published.path;
    let copied = anchored_authority(&Connection::open(path).unwrap()).unwrap();
    assert_eq!(copied, Some(published.authority));
    assert_ne!(published.authority.leader.epoch, published.marker.epoch);
    assert_ne!(published.authority.leader.node_id, published.marker.node_id);
    let gate = Arc::new(ClockGate::default());
    gate.set(at(ORIGIN, CUT + HOUR));
    let store = start(path, published.marker, &gate).await;
    assert_eq!(
        anchored_authority(&Connection::open(path).unwrap()).unwrap(),
        None
    );
    store.shutdown().await.unwrap();
}
