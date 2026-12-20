//! Keyed protected grants across Publish and Start (D123): a renewal the
//! old epoch's leader confirmed for a protected execution stays a keyed
//! hold of that epoch. Publication refuses one that no member of the new
//! epoch could restore, and a gated member of the new epoch installs a real
//! one from the new leader's snapshot.

use super::intake::{approval, operator_key, sign, NOW};
use super::*;
use crate::replication::{ConsensusGate, MembershipDomainEffect};
use canaveral_domain::{
    testing::ProtectedSequence, Applied, Command, LeasePosition, Mutation, Store as _,
};
use std::path::Path;

const CANDIDATE: u128 = 1;
/// The member that joins the recovery epoch.
const JOINER: u128 = 9;

/// The daemon's renewal policy: a protected renewal needs its leader's
/// proof and is keyed by the admission-ledger execution it renews.
pub(super) struct RenewalGate;

pub(super) fn renewal(command: &Command) -> Option<&canaveral_domain::LeaseRenewal> {
    let Command::V2(body) = command;
    match &body.mutation {
        Mutation::RenewProtectedExecution { renewal, .. } => Some(renewal),
        _ => None,
    }
}

impl ConsensusGate for RenewalGate {
    fn requires_leader_proof(&self, command: &Command) -> bool {
        renewal(command).is_some()
    }

    fn is_renewal(&self, command: &Command) -> bool {
        renewal(command).is_some()
    }

    fn renewal_execution_key(&self, command: &Command) -> Option<Uuid> {
        renewal(command).map(|renewal| renewal.execution.execution_generation)
    }

    fn retired_renewal_execution_key(&self, command: &Command) -> Option<Uuid> {
        let Command::V2(body) = command;
        match body.mutation {
            Mutation::RetireProtectedExecution {
                execution_generation,
            } => Some(execution_generation),
            _ => None,
        }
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

fn options(network: &MemoryNetwork, marker: StoreMarker) -> ReplicationOptions {
    let mut options = ReplicationOptions::new(
        network
            .attach(PeerIdentity::from_marker(marker, 1))
            .unwrap(),
    );
    options.gate = Arc::new(RenewalGate);
    options
}

/// A stopped replicated store whose leader admitted one protected
/// execution and confirmed its renewal through the leader-command path,
/// so its renewal history holds one real keyed grant.
pub(super) struct Survivor {
    pub(super) _directory: tempfile::TempDir,
    pub(super) path: PathBuf,
    pub(super) local: StoreMarker,
}

impl Survivor {
    async fn renewed() -> (Self, ProtectedSequence) {
        Self::renewed_with(false).await
    }

    /// With `dispatch`, the installation is created with protected host
    /// failover and its leader then activates VM dispatch through the
    /// ordinary path, so the store also carries the initial epoch's real
    /// dispatch capability for its exact voter.
    async fn renewed_with(dispatch: bool) -> (Self, ProtectedSequence) {
        Self::renewed_as(CANDIDATE, dispatch).await
    }

    /// [`Self::renewed_with`] as the installation of node `node`.
    pub(super) async fn renewed_as(node: u128, dispatch: bool) -> (Self, ProtectedSequence) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.db");
        let local = StoreMarker {
            installation_id: Uuid::from_u128(10),
            node_id: Uuid::from_u128(node),
            epoch: canaveral_domain::INITIAL_EPOCH,
        };
        let network = MemoryNetwork::new(1, Arc::new(TokioClock));
        let store = SqliteStore::create_replicated(
            &path,
            OpenOptions {
                installation_id: Some(local.installation_id),
                node_id: Some(local.node_id),
            },
            options(&network, local),
        )
        .await
        .unwrap();
        crate::tests::bootstrap_with_failover(&store, dispatch).await;
        let vm = crate::tests::placed_vm(&store, 31).await;
        let authority = store.leader_command_authority().await.unwrap();
        store
            .pin_renewal_roster(authority.membership)
            .await
            .unwrap();
        let sequence = ProtectedSequence::new(
            local.installation_id,
            &vm,
            Uuid::from_u128(32),
            LeasePosition {
                term: 1,
                index: 51,
                leader: local.node_id,
            },
        );
        assert_eq!(
            store
                .propose(sequence.admit(10, Uuid::from_u128(33)))
                .await
                .unwrap(),
            Applied::Empty.into()
        );
        let receipt = store
            .propose_leader_command(authority, sequence.renew(10, Uuid::from_u128(34)))
            .await
            .unwrap();
        assert_eq!(receipt.outcome, Applied::Empty.into());
        if dispatch {
            assert!(store.enable_vm_dispatch().await.unwrap());
        }
        store.shutdown().await.unwrap();
        Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT INTO recovery_public_key (singleton, public_key, revision) VALUES (1, ?1, 1)
                 ON CONFLICT (singleton) DO UPDATE SET public_key = excluded.public_key",
                [operator_key().verifying_key().to_bytes().as_slice()],
            )
            .unwrap();
        let survivor = Self {
            _directory: directory,
            path,
            local,
        };
        (survivor, sequence)
    }

    /// An independent copy of this closed store, with a target of its own.
    fn copy(&self) -> Self {
        let mut wal = self.path.as_os_str().to_owned();
        wal.push("-wal");
        assert!(!Path::new(&wal).exists());
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.db");
        std::fs::copy(&self.path, &path).unwrap();
        Self {
            _directory: directory,
            path,
            local: self.local,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(&self.path).unwrap()
    }
}

/// The lone survivor of two freezes, pledges and seeds its own log under
/// the renewal policy.
async fn seed(candidate: &Survivor) {
    let db = Connection::open(&candidate.path).unwrap();
    let activation = raft_state::<Membership>(&db, raft::MEMBERSHIP)
        .unwrap()
        .unwrap()
        .log_id()
        .unwrap();
    let intent = Intent {
        approval_id: Uuid::from_u128(77),
        installation_id: candidate.local.installation_id,
        epoch: canaveral_domain::INITIAL_EPOCH,
        candidate: candidate.local.node_id,
        activation: LogPosition::from_log_id(&activation),
        voters: [CANDIDATE, 2].map(Uuid::from_u128).into(),
        fenced: BTreeSet::from([Uuid::from_u128(2)]),
        fenced_hosts: BTreeSet::new(),
    };
    save_raft_state(
        &db,
        raft::MEMBERSHIP,
        &stored_membership(activation, vec![intent.voters.clone()]),
    )
    .unwrap();
    drop(db);
    intake(
        RecoveryEntry::Enabled,
        &candidate.path,
        candidate.local,
        sign(approval(&intent)),
        None,
        NOW,
    )
    .await
    .unwrap();
    let mut prepared = prepare_seed(
        &candidate.path,
        candidate.local,
        &candidate.path,
        ReplayGate {
            selected: PeerIdentity::from_marker(candidate.local, 1),
            policy: Arc::new(RenewalGate),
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
        .unwrap();
}

/// Publish the seeded log as the sole voter of the next epoch.
async fn publish_to(candidate: &Survivor) -> Result<PublishReceipt, SurrenderError> {
    publish(
        RecoveryEntry::Enabled,
        &candidate.path,
        candidate.local,
        Arc::new(ControlEffect),
    )
    .await
}

/// The keyed renewal confirmations a store retains, by execution, as JSON.
pub(super) fn keyed_grants(db: &Connection) -> BTreeMap<Uuid, serde_json::Value> {
    let mut statement = db
        .prepare("SELECT execution_id, grant FROM renewal_confirmations")
        .unwrap();
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })
        .unwrap()
        .map(|row| {
            let (key, grant) = row.unwrap();
            (
                Uuid::from_slice(&key).unwrap(),
                serde_json::from_slice(&grant).unwrap(),
            )
        })
        .collect();
    rows
}

/// The epoch of the execution a grant's protected renewal names.
pub(super) fn execution_epoch(value: &mut serde_json::Value) -> &mut serde_json::Value {
    fn find(value: &mut serde_json::Value) -> Option<&mut serde_json::Value> {
        match value {
            serde_json::Value::Object(map) => {
                if map
                    .get("execution")
                    .is_some_and(|execution| execution.get("epoch").is_some())
                {
                    return map.get_mut("execution")?.get_mut("epoch");
                }
                map.values_mut().find_map(find)
            }
            serde_json::Value::Array(items) => items.iter_mut().find_map(find),
            _ => None,
        }
    }
    find(value).expect("a protected renewal names its execution")
}

/// The term the grant's protected renewal names as its committing term.
pub(super) fn committing_term(value: &mut serde_json::Value) -> &mut serde_json::Value {
    fn find(value: &mut serde_json::Value) -> Option<&mut serde_json::Value> {
        match value {
            serde_json::Value::Object(map) => {
                if map.contains_key("committingTerm") {
                    return map.get_mut("committingTerm");
                }
                map.values_mut().find_map(find)
            }
            serde_json::Value::Array(items) => items.iter_mut().find_map(find),
            _ => None,
        }
    }
    find(value).expect("a protected renewal names its committing term")
}

#[tokio::test]
async fn a_real_keyed_protected_grant_survives_publication_and_installs_on_a_gated_member() {
    let (candidate, sequence) = Survivor::renewed().await;
    let frozen = keyed_grants(&Connection::open(&candidate.path).unwrap());
    let key = sequence.execution_generation();
    assert_eq!(frozen.keys().copied().collect::<Vec<_>>(), vec![key]);
    let grant = &frozen[&key];
    assert_eq!(grant["authority"]["leader"]["epoch"], 1);
    assert_eq!(*execution_epoch(&mut grant.clone()), 1);

    // Publication keeps the keyed grant exactly as the old leader wrote it.
    seed(&candidate).await;
    let receipt = publish_to(&candidate).await.unwrap();
    let marker = receipt.marker;
    assert_eq!(marker.epoch, 2);
    let path = publication_target(&candidate.path).unwrap();
    assert_eq!(keyed_grants(&Connection::open(&path).unwrap()), frozen);

    // A member of the recovery epoch, still at the publication, that holds
    // no confirmation of its own.
    let joiner = StoreMarker {
        node_id: Uuid::from_u128(JOINER),
        ..marker
    };
    let joiner_directory = tempfile::tempdir().unwrap();
    let joiner_path = joiner_directory.path().join("store.db");
    std::fs::copy(&path, &joiner_path).unwrap();
    let db = Connection::open(&joiner_path).unwrap();
    db.execute(
        "UPDATE identity SET node_id = ?1 WHERE singleton = 1",
        [joiner.node_id.as_bytes().as_slice()],
    )
    .unwrap();
    db.execute("DELETE FROM renewal_confirmations", []).unwrap();
    drop(db);

    // The recovery epoch starts under the renewal policy, and the leader's
    // snapshot reads the keyed grant out of its replayed state.
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let store = SqliteStore::open_replicated(&path, marker, options(&network, marker))
        .await
        .unwrap();
    let mut image = snapshot::build(&store.database).await.unwrap();
    store.shutdown().await.unwrap();
    let limits = crate::SnapshotLimits::default();
    snapshot::validate(&mut image.snapshot, joiner, limits).unwrap();

    // An image whose old leader renews an execution of the new epoch is
    // refused, as is one whose grant names the new epoch's leader.
    let key_field = key.to_string();
    for (case, edit) in [
        (
            "execution of the next epoch",
            &(|header: &mut serde_json::Value| {
                *execution_epoch(&mut header["renewals"]["active"][&key_field]) = 2.into();
            }) as &dyn Fn(&mut serde_json::Value),
        ),
        ("grant retagged to the next epoch", &|header| {
            header["renewals"]["active"][&key_field]["authority"]["leader"]["epoch"] = 2.into();
        }),
    ] {
        let mut forged = snapshot::rewrite_test_header(&mut image.snapshot, joiner, edit);
        assert_eq!(
            snapshot::validate(&mut forged, joiner, limits)
                .err()
                .unwrap()
                .to_string(),
            "invalid snapshot renewal history",
            "{case}"
        );
    }

    // The gated member installs the snapshot and restores the keyed grant
    // against the inventory and ledger it carries, at the old epoch.
    let receiver = Database::open(joiner_path, OpenMode::Existing(joiner.into()), true).unwrap();
    receiver.set_gate(PeerIdentity::from_marker(joiner, 1), Arc::new(RenewalGate));
    snapshot::install(&receiver, image.meta, image.snapshot)
        .await
        .unwrap();
    let restored = receiver
        .run(|handle| Ok(keyed_grants(&handle.connection)))
        .await
        .unwrap();
    assert_eq!(restored, frozen);
    let command: Command = serde_json::from_value(restored[&key]["command"].clone()).unwrap();
    assert_eq!(renewal(&command), Some(&sequence.renewal));
    receiver.close().await.unwrap();
}

#[tokio::test]
async fn publication_refuses_a_keyed_protected_grant_no_new_member_could_restore() {
    let (survivor, sequence) = Survivor::renewed().await;
    let key = sequence.execution_generation();
    type Forge = fn(&Connection, Uuid);
    let cases: [(&str, Forge); 3] = [
        // The old leader of epoch 1 confirming an execution of epoch 2.
        ("execution of the next epoch", |db, key| {
            let mut grant = keyed_grants(db).remove(&key).unwrap();
            *execution_epoch(&mut grant) = 2.into();
            save_grant(db, key, &grant);
        }),
        // A committing term the ledger never recorded for this renewal.
        ("term the ledger never recorded", |db, key| {
            let mut grant = keyed_grants(db).remove(&key).unwrap();
            *committing_term(&mut grant) = 9.into();
            save_grant(db, key, &grant);
        }),
        // The grant filed under an execution the inventory does not hold.
        ("keyed under another execution", |db, key| {
            db.execute(
                "UPDATE renewal_confirmations SET execution_id = ?1 WHERE execution_id = ?2",
                params![
                    Uuid::from_u128(0xBAD).as_bytes().as_slice(),
                    key.as_bytes().as_slice()
                ],
            )
            .unwrap();
        }),
    ];
    for (case, forge) in cases {
        let candidate = survivor.copy();
        forge(&Connection::open(&candidate.path).unwrap(), key);
        seed(&candidate).await;
        let frozen = candidate.bytes();
        assert_eq!(
            publish_to(&candidate).await,
            Err(SurrenderError::InheritedStateInvalid),
            "{case}"
        );
        // No store is published and the frozen store is unchanged.
        let directory = candidate.path.parent().unwrap().join(TARGET_DIRECTORY);
        assert!(directory.symlink_metadata().is_err(), "{case}");
        assert_eq!(candidate.bytes(), frozen, "{case}");
    }
}

#[path = "dispatch_tests.rs"]
pub(super) mod dispatch;

pub(super) fn save_grant(db: &Connection, key: Uuid, grant: &serde_json::Value) {
    db.execute(
        "UPDATE renewal_confirmations SET grant = ?1 WHERE execution_id = ?2",
        params![
            serde_json::to_vec(grant).unwrap(),
            key.as_bytes().as_slice()
        ],
    )
    .unwrap();
}
