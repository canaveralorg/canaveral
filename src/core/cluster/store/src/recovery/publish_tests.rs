//! Publish and Start (D123): the candidate boots the selected image under
//! its own node ID as the sole voter of the new epoch, and the frozen
//! stores stay exactly as they were.

use super::intake::{approval, dump, operator_key, sign, NOW};
use super::*;
use crate::recovery::publish::witness;
use crate::replication::{control_state, save_control_state, ControlState, MembershipDomainEffect};
use canaveral_domain::{
    persistence::{mesh_fences, Reader as _, Record, RecordKey, Transaction as _},
    Collection, MeshFences, MeshReadBack, MeshRevision, MeshRevocation, Node, NodeActor, Object,
    PublicControlCa, Resource, Store as _, Subject,
};
use std::path::Path;

const CANDIDATE: u128 = 1;
const SOURCE: u128 = 2;
const EFFECT: &str = "test-control-role/1";

/// The daemon's control-role effect under a version: Cluster's own rule
/// clears the control role and the recorded CA of the exact incarnation.
struct ControlEffect(&'static str);

impl MembershipDomainEffect for ControlEffect {
    fn version(&self) -> &str {
        self.0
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

/// An effect that projects nothing, or fails, under the right version.
struct BrokenEffect {
    fail: bool,
}

impl MembershipDomainEffect for BrokenEffect {
    fn version(&self) -> &str {
        EFFECT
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
        _: &mut dyn canaveral_domain::persistence::Transaction,
        _: PeerIdentity,
        _: LogPosition,
    ) -> StorageResult<()> {
        if self.fail {
            Err(StoreError::Unavailable)
        } else {
            Ok(())
        }
    }
}

fn effect() -> Arc<dyn MembershipDomainEffect> {
    Arc::new(ControlEffect(EFFECT))
}

/// A replicated store that ran its own installation, frozen on a stable
/// roster with the operator's recovery key registered.
struct Survivor {
    _directory: tempfile::TempDir,
    path: PathBuf,
    local: StoreMarker,
}

impl Survivor {
    async fn new(node: u128) -> Self {
        Self::with_snapshot(node, false).await
    }

    /// With `snapshot`, the store builds a snapshot and purges the log it
    /// covers, so its frozen receipt names a snapshot base.
    async fn with_snapshot(node: u128, snapshot: bool) -> Self {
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
        if snapshot {
            store.raft.trigger().snapshot().await.unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while store.health().await.unwrap().snapshot_last_index.is_none() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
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
        if snapshot {
            let db = survivor.db();
            let base = raft_state::<snapshot::Meta>(&db, snapshot::SNAPSHOT_META)
                .unwrap()
                .unwrap()
                .last_log_id
                .unwrap();
            db.execute(
                "DELETE FROM raft_log WHERE position <= ?1",
                [sql_index(base.index).unwrap()],
            )
            .unwrap();
            save_raft_state(&db, raft::PURGED, &base).unwrap();
        }
        survivor
    }

    fn db(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    fn membership(&self) -> Membership {
        raft_state(&self.db(), raft::MEMBERSHIP).unwrap().unwrap()
    }

    /// Replace the applied roster, keeping the store's own data and log.
    fn freeze(&self, activation: LogId, voters: &BTreeSet<Uuid>) {
        save_raft_state(
            &self.db(),
            raft::MEMBERSHIP,
            &stored_membership(activation, vec![voters.clone()]),
        )
        .unwrap();
    }

    fn applied(&self) -> LogId {
        raft::last_applied(&self.db()).unwrap().unwrap()
    }

    /// Append an unapplied entry, which the seed replays.
    fn extend(&self, term: u64) -> LogId {
        let applied = self.applied();
        let id = position(term, self.local.node_id.as_u128(), applied.index + 1);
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
        id
    }

    fn records(&self) -> Vec<Vec<rusqlite::types::Value>> {
        records(&self.path)
    }
}

/// Every domain record except the committed epoch, which the seed moves.
fn records(path: &Path) -> Vec<Vec<rusqlite::types::Value>> {
    let epoch = rusqlite::types::Value::Blob(
        encode(&canaveral_domain::persistence::RecordKey::InstallationEpoch).unwrap(),
    );
    let mut rows = dump(path).remove("records").unwrap();
    rows.retain(|row| row[0] != epoch);
    rows
}

fn committed_epoch(path: &Path) -> u64 {
    canaveral_domain::persistence::installation_epoch(&crate::records::Rows::new(
        &Connection::open(path).unwrap(),
        None,
    ))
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

/// Two survivors of four: the candidate's own log is shorter than the
/// other survivor's, which therefore supplies the selected image.
async fn pair() -> (Survivor, Survivor, Intent) {
    let candidate = Survivor::new(CANDIDATE).await;
    let source = Survivor::with_snapshot(SOURCE, true).await;
    let activation = candidate.membership().log_id().unwrap();
    let intent = intent(4, [3, 4], activation);
    candidate.freeze(activation, &intent.voters);
    source.freeze(activation, &intent.voters);
    source.extend(candidate.applied().committed_leader_id().term + 1);
    (candidate, source, intent)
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
    seed_under(candidate, selected, Arc::new(ReplayPolicy)).await
}

/// [`seed`], replaying the selected log under `policy`.
async fn seed_under(
    candidate: &Survivor,
    selected: &Survivor,
    policy: Arc<dyn crate::replication::ConsensusGate>,
) -> SeedReceipt {
    let mut prepared = prepare_seed(
        &candidate.path,
        candidate.local,
        &selected.path,
        ReplayGate {
            selected: PeerIdentity::from_marker(selected.local, 1),
            policy,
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

/// A recovery ready to publish, with the candidate's frozen store seeded
/// from the other survivor's log.
async fn seeded_pair() -> (Survivor, Survivor, SeedReceipt) {
    let (candidate, source, intent) = pair().await;
    pledge(&candidate, Some(&source), &intent).await;
    let seed = seed(&candidate, &source).await;
    (candidate, source, seed)
}

/// The candidate's one fixed publication target.
fn target(candidate: &Survivor) -> PathBuf {
    let path = publication_target(&candidate.path).unwrap();
    assert_eq!(
        path,
        std::fs::canonicalize(candidate.path.parent().unwrap())
            .unwrap()
            .join(TARGET_DIRECTORY)
            .join(TARGET_NAME)
    );
    path
}

/// Whether the candidate's directory holds a publication directory at all.
fn targeted(candidate: &Survivor) -> bool {
    candidate
        .path
        .parent()
        .unwrap()
        .join(TARGET_DIRECTORY)
        .symlink_metadata()
        .is_ok()
}

async fn publish_to(candidate: &Survivor) -> Result<PublishReceipt, SurrenderError> {
    publish(
        RecoveryEntry::Enabled,
        &candidate.path,
        candidate.local,
        effect(),
    )
    .await
}

/// An independent copy of a frozen store in a directory of its own. A copy
/// is another store file, so it has a target of its own; tests use copies
/// to compare publications of the same frozen state.
fn copy_survivor(survivor: &Survivor) -> Survivor {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    std::fs::write(&path, frozen_bytes(survivor)).unwrap();
    Survivor {
        _directory: directory,
        path,
        local: survivor.local,
    }
}

async fn start(path: &Path, marker: StoreMarker) -> (MemoryNetwork, SqliteStore) {
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let options = ReplicationOptions::new(
        network
            .attach(PeerIdentity::from_marker(marker, 1))
            .unwrap(),
    );
    let store = SqliteStore::open_replicated(path, marker, options)
        .await
        .unwrap();
    (network, store)
}

/// Raw bytes of a frozen store, after its last close checkpointed the WAL.
fn frozen_bytes(survivor: &Survivor) -> Vec<u8> {
    assert!(!sibling_exists(&survivor.path, "-wal"));
    std::fs::read(&survivor.path).unwrap()
}

fn sibling_exists(path: &Path, suffix: &str) -> bool {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    Path::new(&name).exists()
}

fn entries(directory: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn node_key(id: Uuid) -> RecordKey {
    RecordKey::Subject(Subject::Object(Object {
        collection: Collection::Nodes,
        id,
    }))
}

/// Every node row of a store.
fn nodes(path: &Path) -> BTreeMap<Uuid, Node> {
    let db = Connection::open(path).unwrap();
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

/// Every domain record except the committed epoch and the named nodes.
fn records_except(path: &Path, ids: &[Uuid]) -> Vec<Vec<rusqlite::types::Value>> {
    let keys: Vec<_> = ids
        .iter()
        .map(|id| rusqlite::types::Value::Blob(encode(&node_key(*id)).unwrap()))
        .collect();
    let mut rows = records(path);
    rows.retain(|row| !keys.contains(&row[0]));
    rows
}

/// [`records_except`] without the mesh fencing journal either.
fn records_except_fences(path: &Path, ids: &[Uuid]) -> Vec<Vec<rusqlite::types::Value>> {
    let fences = rusqlite::types::Value::Blob(encode(&RecordKey::MeshFences).unwrap());
    let mut rows = records_except(path, ids);
    rows.retain(|row| row[0] != fences);
    rows
}

/// The committed mesh fencing journal of a store.
fn fences(path: &Path) -> MeshFences {
    mesh_fences(&crate::records::Rows::new(
        &Connection::open(path).unwrap(),
        None,
    ))
    .unwrap()
}

fn actor(node: &Node) -> NodeActor {
    NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    }
}

fn fence(node: u128, incarnation: u64, key: &str) -> MeshRevocation {
    MeshRevocation {
        target: NodeActor {
            node_id: Uuid::from_u128(node),
            incarnation,
        },
        public_key: key.to_owned(),
        cleaned: None,
        recovery_incarnation: None,
    }
}

/// D34: the published nodes are the replayed ones, with exactly `revoked`
/// stripped of the control role and CA as Cluster's rule does it.
fn assert_authority(path: &Path, before: &BTreeMap<Uuid, Node>, revoked: &[Uuid]) {
    let after = nodes(path);
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>()
    );
    for (id, node) in before {
        let mut expected = node.clone();
        if revoked.contains(id) {
            assert!(node.cluster.roles.control || node.cluster.control_ca.is_some());
            expected.cluster.roles.control = false;
            expected.cluster.control_ca = None;
            expected.version += 1;
        }
        assert_eq!(after[id], expected, "{id}");
    }
}

/// The authorities a joining node would be given, as the control API
/// builds them from the node rows.
fn join_authorities(installation_id: Uuid, nodes: &[Node]) -> Vec<PublicControlCa> {
    canaveral_domain::JoinMaterial::from_nodes(installation_id, nodes).authorities
}

fn control_ca() -> PublicControlCa {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    PublicControlCa::from_der(params.self_signed(&key).unwrap().der()).unwrap()
}

fn snapshot_bytes(path: &Path) -> Vec<u8> {
    let db = Connection::open(path).unwrap();
    let mut statement = db
        .prepare("SELECT data FROM snapshot_chunks ORDER BY position")
        .unwrap();
    let chunks = statement
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .unwrap();
    chunks.flat_map(Result::unwrap).collect()
}

fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// Two survivors of four on a trusted roster. Every voter and the learner
/// hold a CA. The selected image's domain grants control authority to each
/// of them, to voter 4 under a newer incarnation than the roster names and
/// to node 6, which the roster does not name; host 7 has no control role.
async fn trusted_pair() -> (Survivor, Survivor, BTreeMap<Uuid, PublicControlCa>) {
    trusted_pair_with(|_| {}).await
}

/// [`trusted_pair`] with the candidate's node row in the selected image
/// changed by `candidate_row` before the seed.
async fn trusted_pair_with(
    candidate_row: impl Fn(&mut Node),
) -> (Survivor, Survivor, BTreeMap<Uuid, PublicControlCa>) {
    trusted_pair_rows(|row| {
        if row.id == Uuid::from_u128(CANDIDATE) {
            candidate_row(row);
        }
    })
    .await
}

async fn trusted_pair_rows(
    prepare: impl Fn(&mut Node),
) -> (Survivor, Survivor, BTreeMap<Uuid, PublicControlCa>) {
    let source = Survivor::with_snapshot(SOURCE, true).await;
    trusted_pair_from(source, Arc::new(ReplayPolicy), prepare).await
}

/// [`trusted_pair_rows`] with `source` as the other survivor, whose log
/// the candidate seeds under `policy`.
async fn trusted_pair_from(
    source: Survivor,
    policy: Arc<dyn crate::replication::ConsensusGate>,
    prepare: impl Fn(&mut Node),
) -> (Survivor, Survivor, BTreeMap<Uuid, PublicControlCa>) {
    let candidate = Survivor::new(CANDIDATE).await;
    let activation = candidate.membership().log_id().unwrap();
    let intent = intent(4, [3, 4], activation);
    let cas: BTreeMap<_, _> = (1..=6)
        .map(|node| (Uuid::from_u128(node), control_ca()))
        .collect();
    let members: BTreeMap<_, _> = (1..=5)
        .map(|node| {
            let id = Uuid::from_u128(node);
            let mut member = raft::Member::new(id);
            member.ca = Some(cas[&id].clone());
            (id, member)
        })
        .collect();
    let roster = Membership::new(
        Some(activation),
        raft::Voters::new(vec![intent.voters.clone()], members).unwrap(),
    );
    let template = nodes(&source.path).remove(&source.local.node_id).unwrap();
    assert_eq!(template.cluster.incarnation, 1);
    for survivor in [&candidate, &source] {
        save_raft_state(&survivor.db(), raft::MEMBERSHIP, &roster).unwrap();
    }
    let db = source.db();
    let mut rows = crate::records::Rows::new(&db, None);
    for node in 1..=7 {
        let id = Uuid::from_u128(node);
        let mut row = template.clone();
        row.id = id;
        row.name = format!("Node {node}");
        row.cluster.roles.control = node <= 6;
        row.cluster.control_ca = cas.get(&id).cloned();
        row.cluster.identity.mesh_public_key = format!("mesh-key-{node}");
        if node == 4 {
            row.cluster.incarnation = 2;
        }
        prepare(&mut row);
        rows.put(node_key(id), Record::Resource(Resource::Node(row)))
            .unwrap();
    }
    drop(db);
    source.extend(candidate.applied().committed_leader_id().term + 1);
    pledge(&candidate, Some(&source), &intent).await;
    seed_under(&candidate, &source, policy).await;
    (candidate, source, cas)
}

/// Leave the stale files an interrupted conversion of the staging database
/// could leave: a write-ahead log with a committed transaction that would
/// remove the publication record, its index and a journal.
fn plant_stale_sidecars(target: &Path) {
    let staging = crate::recovery::publish::sibling(target, ".publish");
    let scratch = tempfile::tempdir().unwrap();
    let copy = scratch.path().join("copy.db");
    std::fs::copy(&staging, &copy).unwrap();
    let db = Connection::open(&copy).unwrap();
    let mode: String = db
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    db.execute_batch("PRAGMA wal_autocheckpoint=0").unwrap();
    db.execute(
        "DELETE FROM raft_state WHERE key = ?1",
        [crate::recovery::publish::PUBLICATION],
    )
    .unwrap();
    for suffix in ["-wal", "-shm"] {
        std::fs::copy(
            crate::recovery::publish::sibling(&copy, suffix),
            crate::recovery::publish::sibling(&staging, suffix),
        )
        .unwrap();
    }
    drop(db);
    std::fs::write(
        crate::recovery::publish::sibling(&staging, "-journal"),
        b"stale",
    )
    .unwrap();
}

#[tokio::test]
async fn the_candidate_boots_another_survivors_image_under_its_own_id_as_sole_voter() {
    let (candidate, source, seed) = seeded_pair().await;
    assert_eq!(
        seed.selected.local, source.local,
        "the other survivor's log is longer"
    );
    assert_eq!(seed.boot_node_id, candidate.local.node_id, "D123");
    assert!(seed.selected.snapshot_base.is_some());
    let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
    let replayed = records_except(&source.path, &[source.local.node_id]);
    let replayed_nodes = nodes(&source.path);
    assert_ne!(source.records(), candidate.records());

    let path = target(&candidate);
    let receipt = publish_to(&candidate).await.unwrap();
    let marker = StoreMarker {
        epoch: candidate.local.epoch + 1,
        ..candidate.local
    };
    assert_eq!(receipt.marker, marker);
    assert_eq!(receipt.seed, seed);
    assert_eq!(receipt.membership.leader, marker.node_id);
    assert_eq!(receipt.membership.index, seed.selected.last_log.index + 1);
    assert!(receipt.membership.term > seed.selected.last_log.term);

    // The published image keeps the selected survivor's replayed state and
    // none of its local recovery journal or old-epoch snapshot. The source
    // voter's own row loses the control role it held in the old epoch (D34).
    let published = dump(&path);
    assert_eq!(records_except(&path, &[source.local.node_id]), replayed);
    assert_authority(&path, &replayed_nodes, &[source.local.node_id]);
    assert_eq!(committed_epoch(&path), marker.epoch);
    for table in [
        "recovery_surrender",
        "recovery_seed_chunks",
        "recovery_approval",
        "recovery_approval_refusal",
        "snapshot_chunks",
    ] {
        assert!(published[table].is_empty(), "{table}");
    }
    let db = Connection::open(&path).unwrap();
    let membership: Membership = raft_state(&db, raft::MEMBERSHIP).unwrap().unwrap();
    assert_eq!(
        membership.get_joint_config().as_slice(),
        [BTreeSet::from([marker.node_id])]
    );
    let applied = raft::last_applied(&db).unwrap().unwrap();
    assert_eq!(LogPosition::from_log_id(&applied), receipt.membership);
    assert_eq!(membership.log_id(), &Some(applied));
    assert!(control_state(&db)
        .unwrap()
        .valid_snapshot(marker, applied, &membership));
    drop(db);

    let (_network, store) = start(&path, marker).await;
    assert_eq!(store.marker(), marker);
    assert!(store.is_sole_voter().await.unwrap());
    let (role, term) = store.local_raft_role_term().unwrap();
    assert_eq!(role, "leader");
    assert!(term >= receipt.membership.term);
    // The new epoch commits through Raft under the candidate's own ID.
    store
        .propose(crate::tests::initialise(store.identity()))
        .await
        .unwrap();
    let health = store.health().await.unwrap();
    let progress = health.last_applied.unwrap();
    assert!(progress > receipt.membership.index);
    // The old epoch's snapshot was dropped; Raft rebuilt one covering the
    // purged log from the replayed state at start.
    assert!(health.snapshot_last_index >= Some(receipt.membership.index));
    store.shutdown().await.unwrap();
    let (_network, store) = start(&path, marker).await;
    assert!(store.health().await.unwrap().last_applied.unwrap() >= progress);
    store.shutdown().await.unwrap();

    // Nothing touched either frozen store, and both still refuse Raft.
    assert_eq!((frozen_bytes(&candidate), frozen_bytes(&source)), frozen);
    for survivor in [&candidate, &source] {
        let network = MemoryNetwork::new(1, Arc::new(TokioClock));
        let options = ReplicationOptions::new(
            network
                .attach(PeerIdentity::from_marker(survivor.local, 1))
                .unwrap(),
        );
        assert_eq!(
            SqliteStore::open_replicated(&survivor.path, survivor.local, options)
                .await
                .err(),
            Some(OpenError::RecoverySurrendered)
        );
    }
}

#[tokio::test]
async fn a_lone_survivor_of_two_publishes_its_own_log() {
    let candidate = Survivor::new(CANDIDATE).await;
    let activation = candidate.membership().log_id().unwrap();
    let intent = intent(2, [2], activation);
    candidate.freeze(activation, &intent.voters);
    pledge(&candidate, None, &intent).await;
    let seed = seed(&candidate, &candidate).await;
    assert_eq!(seed.selected.local, candidate.local);
    let replayed = candidate.records();

    let path = target(&candidate);
    let receipt = publish_to(&candidate).await.unwrap();
    assert_eq!(records(&path), replayed);
    assert_eq!(committed_epoch(&path), receipt.marker.epoch);
    let (_network, store) = start(&path, receipt.marker).await;
    assert!(store.is_sole_voter().await.unwrap());
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn ordinary_reenrolment_after_recovery_can_activate_then_confirm_mesh_cleanup() {
    let candidate = Survivor::new(CANDIDATE).await;
    let activation = candidate.membership().log_id().unwrap();
    let intent = intent(2, [2], activation);
    candidate.freeze(activation, &intent.voters);
    pledge(&candidate, None, &intent).await;
    seed(&candidate, &candidate).await;
    let receipt = publish_to(&candidate).await.unwrap();
    assert_eq!(receipt.marker.epoch, 2);
    let (_network, store) = start(&target(&candidate), receipt.marker).await;
    crate::replication::assert_ordinary_reenrolment(&store).await;
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn publish_crash_child() {
    let Some(path) = std::env::var_os("CANAVERAL_TEST_PUBLISH_DB") else {
        return;
    };
    let candidate = StoreMarker {
        installation_id: Uuid::from_u128(10),
        node_id: Uuid::from_u128(CANDIDATE),
        epoch: canaveral_domain::INITIAL_EPOCH,
    };
    let _ = publish(RecoveryEntry::Enabled, path, candidate, effect()).await;
    panic!("expected a crash inside the publication");
}

/// Run a publication of `candidate` in a child process that exits at
/// `point`.
async fn crash(candidate: &Survivor, point: &str) {
    let status = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recovery::tests::publish::publish_crash_child"])
        .env("CANAVERAL_TEST_PUBLISH_DB", &candidate.path)
        .env("CANAVERAL_TEST_PUBLISH_CRASH", point)
        .status()
        .await
        .unwrap();
    assert_eq!(status.code(), Some(75), "{point}");
}

#[tokio::test]
async fn publication_completes_or_confirms_after_a_crash_and_after_start() {
    let (original, source, _seed) = seeded_pair().await;
    let frozen = (frozen_bytes(&original), frozen_bytes(&source));
    let reference_candidate = copy_survivor(&original);
    let reference = target(&reference_candidate);
    let expected = publish_to(&reference_candidate).await.unwrap();

    for point in ["staged", "witnessed", "renamed", "confirmed"] {
        let candidate = copy_survivor(&original);
        let path = target(&candidate);
        let directory = path.parent().unwrap().to_owned();
        crash(&candidate, point).await;
        let before_rename = matches!(point, "staged" | "witnessed");
        // Confirmation opened the target the way Start will, under its lock.
        let expected_entries: &[&str] = match point {
            "confirmed" => &["store.db", "store.db-lock"],
            _ if before_rename => &["store.db.publish"],
            _ => &["store.db"],
        };
        assert_eq!(entries(&directory), expected_entries, "{point}");
        // The witness is durable before the rename and names the target
        // file only once publication is about to return it as usable.
        let found = witness::read(candidate.path.parent().unwrap()).unwrap();
        match point {
            "staged" => assert_eq!(found, None),
            "confirmed" => assert!(matches!(
                found.unwrap().stage,
                witness::Stage::Published { .. }
            )),
            _ => assert_eq!(found.unwrap().stage, witness::Stage::Staged, "{point}"),
        }
        if before_rename {
            // A conversion interrupted beside the staged file leaves its
            // write-ahead log and index; the retry discards them unread.
            plant_stale_sidecars(&path);
            assert_eq!(
                entries(&directory),
                [
                    "store.db.publish",
                    "store.db.publish-journal",
                    "store.db.publish-shm",
                    "store.db.publish-wal",
                ]
            );
        }

        // The retry, as after a restart, finds the same fixed target and
        // finishes or confirms the same publication.
        assert_eq!(target(&candidate), path);
        assert_eq!(publish_to(&candidate).await.unwrap(), expected);
        assert_eq!(dump(&path), dump(&reference), "{point}");

        // After the store has started and written, a retry confirms the
        // publication and changes nothing.
        let (_network, store) = start(&path, expected.marker).await;
        store
            .propose(crate::tests::initialise(store.identity()))
            .await
            .unwrap();
        store.shutdown().await.unwrap();
        let started = dump(&path);
        assert_eq!(publish_to(&candidate).await.unwrap(), expected);
        assert_eq!(dump(&path), started, "{point}");
        assert_eq!(frozen_bytes(&candidate), frozen.0, "{point}");
    }

    // A target that no witness records is refused, even when it holds
    // this very publication: every target is renamed in under a witness.
    let candidate = copy_survivor(&original);
    let path = target(&candidate);
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    std::fs::copy(&reference, &path).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationReplaced)
    );

    // Under a staged witness, a target holding another publication is
    // refused, and so is one that has changed since it was published.
    let candidate = copy_survivor(&original);
    let path = target(&candidate);
    crash(&candidate, "renamed").await;
    let db = Connection::open(&path).unwrap();
    let mut other = expected.clone();
    other.seed.chunks += 1;
    save_raft_state(&db, crate::recovery::publish::PUBLICATION, &other).unwrap();
    drop(db);
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::ConflictingPublication)
    );
    let candidate = copy_survivor(&original);
    let path = target(&candidate);
    crash(&candidate, "renamed").await;
    let (_network, store) = start(&path, expected.marker).await;
    store
        .propose(crate::tests::initialise(store.identity()))
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationReplaced)
    );

    // A target never returned as usable holds no writes, so after a crash
    // before confirmation it is staged again even when its whole directory
    // is gone.
    for point in ["witnessed", "renamed"] {
        let candidate = copy_survivor(&original);
        let path = target(&candidate);
        crash(&candidate, point).await;
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert_eq!(publish_to(&candidate).await.unwrap(), expected, "{point}");
        assert_eq!(dump(&path), dump(&reference), "{point}");
    }
    assert_eq!((frozen_bytes(&original), frozen_bytes(&source)), frozen);
}

#[tokio::test]
async fn publish_refuses_each_missing_premise_and_leaves_no_store() {
    assert_eq!(
        publish(
            RecoveryEntry::Disabled,
            "/nonexistent/store.db",
            StoreMarker {
                installation_id: Uuid::from_u128(10),
                node_id: Uuid::from_u128(CANDIDATE),
                epoch: 1
            },
            effect(),
        )
        .await
        .unwrap_err(),
        SurrenderError::RecoveryDisabled
    );
    assert_eq!(
        publish_to(&Survivor {
            _directory: tempfile::tempdir().unwrap(),
            path: PathBuf::from("/nonexistent/store.db"),
            local: StoreMarker {
                installation_id: Uuid::from_u128(10),
                node_id: Uuid::from_u128(CANDIDATE),
                epoch: 1
            },
        })
        .await
        .unwrap_err(),
        SurrenderError::Open(OpenError::MissingDatabase)
    );

    let (candidate, source, intent) = pair().await;
    let refuse = |error: SurrenderError| {
        assert!(!targeted(&candidate), "{error:?} left a target");
        error
    };
    assert_eq!(
        refuse(publish_to(&candidate).await.unwrap_err()),
        SurrenderError::IncompleteSurrenders
    );
    pledge(&candidate, None, &intent).await;
    assert_eq!(
        refuse(publish_to(&candidate).await.unwrap_err()),
        SurrenderError::IncompleteSurrenders
    );
    let signed = sign(approval(&intent));
    let proof = read_journal(&candidate.db(), candidate.local)
        .unwrap()
        .unwrap()
        .receipt;
    let receipt = intake(
        RecoveryEntry::Enabled,
        &source.path,
        source.local,
        signed,
        Some(CandidateProof {
            authenticated_candidate: candidate.local,
            receipt: proof,
        }),
        NOW,
    )
    .await
    .unwrap();
    record_receipt(&candidate.path, candidate.local, source.local, receipt)
        .await
        .unwrap();
    assert_eq!(
        refuse(publish_to(&candidate).await.unwrap_err()),
        SurrenderError::NotSeeded
    );
    seed(&candidate, &source).await;

    // Only the approved candidate publishes.
    assert_eq!(
        refuse(
            publish(RecoveryEntry::Enabled, &source.path, source.local, effect())
                .await
                .unwrap_err()
        ),
        SurrenderError::ReceiptMismatch
    );
    assert!(!targeted(&source));
    // Into a target directory that holds nothing else.
    let path = target(&candidate);
    let directory = path.parent().unwrap();
    std::fs::create_dir(directory).unwrap();
    std::fs::write(directory.join("other"), b"x").unwrap();
    assert_eq!(
        publish_to(&candidate).await.unwrap_err(),
        SurrenderError::Open(OpenError::NonEmptyDirectory)
    );
    std::fs::remove_file(directory.join("other")).unwrap();
    assert!(publish_to(&candidate).await.is_ok());

    // A pledge written without a verified signed approval.
    let unsigned = Survivor::new(CANDIDATE).await;
    let activation = unsigned.membership().log_id().unwrap();
    let lone = self::intent(2, [2], activation);
    unsigned.freeze(activation, &lone.voters);
    surrender(&unsigned.path, unsigned.local, lone.clone())
        .await
        .unwrap();
    seed(&unsigned, &unsigned).await;
    assert_eq!(
        publish_to(&unsigned).await.unwrap_err(),
        SurrenderError::PledgeUnauthenticated
    );
    assert!(!targeted(&unsigned));

    // A frozen cut with a membership seal still required.
    let sealed = Survivor::new(CANDIDATE).await;
    let activation = sealed.membership().log_id().unwrap();
    let lone = self::intent(2, [2], activation);
    sealed.freeze(activation, &lone.voters);
    let db = sealed.db();
    let mut state = serde_json::to_value(control_state(&db).unwrap()).unwrap();
    state["seal_required"] = serde_json::Value::Bool(true);
    let state: ControlState = serde_json::from_value(state).unwrap();
    save_control_state(&db, &state).unwrap();
    drop(db);
    pledge(&sealed, None, &lone).await;
    seed(&sealed, &sealed).await;
    assert_eq!(
        publish_to(&sealed).await.unwrap_err(),
        SurrenderError::ControlChangeInFlight
    );
    assert!(!targeted(&sealed));

    // A replayed state without an installation record cannot open after
    // the initial epoch, so publication refuses it by name.
    let bare = Fixture::new(1, 2).await;
    bare.db()
        .execute(
            "UPDATE recovery_public_key SET public_key = ?1",
            [operator_key().verifying_key().to_bytes().as_slice()],
        )
        .unwrap();
    intake(
        RecoveryEntry::Enabled,
        &bare.path,
        bare.local,
        sign(approval(&bare.intent)),
        None,
        NOW,
    )
    .await
    .unwrap();
    let mut prepared = prepared_fixture(&bare.path, bare.local).await;
    prepared.journal(clock_sample(1, 0)).await.unwrap();
    prepared
        .journal(clock_sample(1, 10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        publish(RecoveryEntry::Enabled, &bare.path, bare.local, effect())
            .await
            .unwrap_err(),
        SurrenderError::InstallationUnrecorded
    );
    let bare_target = bare.path.parent().unwrap().join(TARGET_DIRECTORY);
    assert!(!bare_target.exists());
}

#[tokio::test]
async fn a_trusted_roster_starts_a_trust_chain_of_its_own_epoch() {
    let fixture = Fixture::new(1, 2).await;
    let marker = StoreMarker {
        epoch: fixture.local.epoch + 1,
        ..fixture.local
    };
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca = canaveral_domain::PublicControlCa::from_der(params.self_signed(&key).unwrap().der())
        .unwrap();
    let mut member = raft::Member::new(marker.node_id);
    member.ca = Some(ca.clone());
    let id = position(3, 1, 9);
    let membership = Membership::new(
        Some(id),
        raft::Voters::new(
            vec![BTreeSet::from([marker.node_id])],
            BTreeMap::from([(marker.node_id, member)]),
        )
        .unwrap(),
    );
    let db = fixture.db();
    assert!(crate::replication::rebase_for_recovery(&db, marker, &membership).unwrap());
    let state = control_state(&db).unwrap();
    assert!(state.valid_snapshot(marker, id, &membership));
    let trust = serde_json::to_value(&state).unwrap();
    let evidence = trust["evidence"].as_object().unwrap();
    assert_eq!(evidence.len(), 1);
    let first = &evidence["9"];
    assert_eq!(first["epoch"], 2);
    assert!(first["predecessor"].is_null());
    assert_eq!(trust["voter_activations"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_demoted_founder_without_a_mesh_key_can_be_revoked_and_acknowledged() {
    // The founder never ran a mesh worker. The new sole voter has its
    // own key, so revoking the founder cannot fence a voter by key.
    let (candidate, source, _) = trusted_pair_rows(|node| {
        if node.id == Uuid::from_u128(SOURCE) {
            node.cluster.identity.mesh_public_key.clear();
        }
    })
    .await;
    let previous = nodes(&source.path).remove(&source.local.node_id).unwrap();
    assert!(previous.cluster.roles.control);
    assert!(previous.cluster.identity.mesh_public_key.is_empty());
    let path = target(&candidate);
    let receipt = publish_to(&candidate).await.unwrap();
    let (_network, store) = start(&path, receipt.marker).await;
    let control = store.read_control_snapshot().await.unwrap().unwrap();
    assert!(
        !control
            .nodes
            .iter()
            .find(|row| row.id == previous.id)
            .unwrap()
            .cluster
            .roles
            .control
    );
    let target = canaveral_domain::NodeActor {
        node_id: previous.id,
        incarnation: previous.cluster.incarnation,
    };
    let survivor = canaveral_domain::NodeActor {
        node_id: candidate.local.node_id,
        incarnation: 1,
    };
    assert_eq!(
        store.revoke_mesh(target).await.unwrap(),
        canaveral_domain::Applied::Empty.into()
    );
    let fences = store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .mesh_fences;
    let (&revision, fence) = fences
        .revocations
        .iter()
        .find(|(_, fence)| fence.target == target)
        .unwrap();
    assert!(fence.public_key.is_empty());
    assert!(!fences.allows(target, ""));
    assert!(!fences.allows(target, "unexpected-key"));
    assert!(fences.allows(survivor, ""));
    canaveral_domain::persistence::check_snapshot_row(
        &RecordKey::MeshFences,
        &Record::MeshFences(fences),
        candidate.local.installation_id,
    )
    .unwrap();
    assert_eq!(
        store
            .acknowledge_mesh(survivor, revision.index)
            .await
            .unwrap(),
        canaveral_domain::Applied::Empty.into()
    );
    let fences = store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .mesh_fences;
    assert!(fences.acknowledged(survivor, revision.index));
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn publication_takes_control_authority_from_every_old_issuer() {
    let (candidate, source, cas) = trusted_pair().await;
    let installation = candidate.local.installation_id;
    let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
    let before = nodes(&source.path);
    let all: Vec<_> = before.values().cloned().collect();
    assert_eq!(join_authorities(installation, &all).len(), 6);
    let revoked: Vec<_> = (2..=6).map(Uuid::from_u128).collect();
    let untouched = records_except_fences(&source.path, &revoked);
    let changes = dump(&source.path)["changes"].len();

    let path = target(&candidate);
    let receipt = publish_to(&candidate).await.unwrap();
    assert_eq!(receipt.domain_effect, EFFECT);
    let own = cas[&candidate.local.node_id].clone();

    // The removed voters, the learner, the voter row of a newer incarnation
    // and the node outside the roster all lose the control role and CA in
    // the publication itself; the candidate's row and the host stay as
    // they were, and so does every other record.
    // The lost voters' mesh keys are revoked in the same transaction; see
    // two_of_four_revokes_both_lost_voters_mesh_keys_at_one_cut.
    assert_authority(&path, &before, &revoked);
    assert_eq!(records_except_fences(&path, &revoked), untouched);
    let published: Vec<_> = nodes(&path).into_values().collect();
    assert_eq!(
        join_authorities(installation, &published),
        std::slice::from_ref(&own)
    );
    let feed = dump(&path).remove("changes").unwrap();
    assert_eq!(feed.len(), changes + revoked.len());
    let announced: BTreeSet<_> = feed[changes..]
        .iter()
        .map(|row| {
            let rusqlite::types::Value::Blob(data) = &row[1] else {
                panic!("change data is a blob");
            };
            match decode::<canaveral_domain::ChangeRecord>(data).unwrap() {
                canaveral_domain::ChangeRecord {
                    subject: Subject::Object(object),
                    change: canaveral_domain::Change::Upsert { .. },
                    ..
                } => object.id,
                other => panic!("unexpected change {other:?}"),
            }
        })
        .collect();
    assert_eq!(announced, revoked.iter().copied().collect());
    let db = Connection::open(&path).unwrap();
    let trust = crate::replication::applied_trust(&db, receipt.marker).unwrap();
    assert_eq!(
        trust.issuers.keys().copied().collect::<Vec<_>>(),
        [candidate.local.node_id]
    );
    drop(db);

    // Started, the store trusts only the candidate for mesh TLS and join
    // material, and the snapshot Raft rebuilds carries no other authority.
    let (_network, store) = start(&path, receipt.marker).await;
    assert_eq!(
        store
            .applied_trust()
            .borrow()
            .issuers
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        [candidate.local.node_id]
    );
    let control = store.read_control_snapshot().await.unwrap().unwrap();
    assert_eq!(
        join_authorities(installation, &control.nodes),
        std::slice::from_ref(&own)
    );
    store
        .propose(crate::tests::initialise(store.identity()))
        .await
        .unwrap();
    let health = store.health().await.unwrap();
    assert!(health.snapshot_last_index >= Some(receipt.membership.index));
    store.shutdown().await.unwrap();
    let image = snapshot_bytes(&path);
    assert!(holds(&image, own.certificate()));
    for id in &revoked {
        assert!(!holds(&image, cas[id].certificate()), "{id}");
    }

    // After a restart nothing returns.
    let (_network, store) = start(&path, receipt.marker).await;
    let control = store.read_control_snapshot().await.unwrap().unwrap();
    assert_eq!(join_authorities(installation, &control.nodes), [own]);
    assert_eq!(store.applied_trust().borrow().issuers.len(), 1);
    store.shutdown().await.unwrap();

    // A retry confirms the publication; one under another effect version
    // is a different publication. Neither writes anything.
    let started = dump(&path);
    assert_eq!(publish_to(&candidate).await.unwrap(), receipt);
    assert_eq!(
        publish(
            RecoveryEntry::Enabled,
            &candidate.path,
            candidate.local,
            Arc::new(ControlEffect("other/1")),
        )
        .await,
        Err(SurrenderError::ConflictingPublication)
    );
    assert_eq!(dump(&path), started);
    // The frozen stores keep their old authority as evidence, untouched.
    assert_eq!((frozen_bytes(&candidate), frozen_bytes(&source)), frozen);
    assert_eq!(nodes(&source.path), before);
}

#[tokio::test]
async fn publication_refuses_when_an_old_issuer_would_keep_authority() {
    let (candidate, source, _) = trusted_pair().await;
    let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
    for (effect, refusal) in [
        (
            Arc::new(BrokenEffect { fail: false }) as Arc<dyn MembershipDomainEffect>,
            SurrenderError::ControlAuthorityRetained,
        ),
        (
            Arc::new(BrokenEffect { fail: true }),
            SurrenderError::Storage(StoreError::Unavailable),
        ),
    ] {
        assert_eq!(
            publish(
                RecoveryEntry::Enabled,
                &candidate.path,
                candidate.local,
                effect
            )
            .await,
            Err(refusal)
        );
        assert!(!targeted(&candidate), "{refusal:?}");
    }
    assert_eq!((frozen_bytes(&candidate), frozen_bytes(&source)), frozen);
    assert!(publish_to(&candidate).await.is_ok());
}

#[tokio::test]
async fn publication_runs_the_domain_effect_version_the_old_epoch_recorded() {
    let candidate = Survivor::new(CANDIDATE).await;
    let activation = candidate.membership().log_id().unwrap();
    let intent = intent(2, [2], activation);
    candidate.freeze(activation, &intent.voters);
    // The activation entry is a control entry that recorded its version.
    let position = LogPosition::from_log_id(&activation);
    let effect: crate::replication::MembershipEffect = serde_json::from_value(serde_json::json!({
        "operation_id": Uuid::from_u128(5),
        "intent_position": position,
        "previous": position,
        "step": "Final",
        "domain_effect": "recorded/1",
    }))
    .unwrap();
    let entry = Entry {
        log_id: activation,
        payload: Payload::Control(candidate.membership().membership().clone(), effect),
    };
    candidate
        .db()
        .execute(
            "UPDATE raft_log SET entry = ?1 WHERE position = ?2",
            params![
                encode(&entry).unwrap(),
                sql_index(activation.index).unwrap()
            ],
        )
        .unwrap();
    pledge(&candidate, None, &intent).await;
    seed(&candidate, &candidate).await;

    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::DomainEffectMismatch)
    );
    assert!(!targeted(&candidate));
    let receipt = publish(
        RecoveryEntry::Enabled,
        &candidate.path,
        candidate.local,
        Arc::new(ControlEffect("recorded/1")),
    )
    .await
    .unwrap();
    assert_eq!(receipt.domain_effect, "recorded/1");
}

#[tokio::test]
async fn the_rebase_keeps_old_membership_receipts_only_under_a_trusted_roster() {
    use crate::replication::{MembershipChange, MembershipIntent, MembershipReceipt, Revision};
    for trusted in [false, true] {
        let fixture = Fixture::new(1, 2).await;
        let marker = StoreMarker {
            epoch: fixture.local.epoch + 1,
            ..fixture.local
        };
        let leader = Uuid::from_u128(1);
        let at = |index| LogPosition {
            term: 2,
            leader,
            index,
        };
        let intent = |operation| MembershipIntent {
            operation_id: Uuid::from_u128(operation),
            expected_revision: Revision {
                term: 2,
                leader,
                index: 1,
            },
            change: MembershipChange::RemoveLearner {
                identity: PeerIdentity {
                    node_id: Uuid::from_u128(3),
                    ..PeerIdentity::from_marker(fixture.local, 1)
                },
            },
        };
        let receipt = |operation, index| MembershipReceipt {
            operation_id: Uuid::from_u128(operation),
            position: at(index),
            aborted: false,
        };
        let db = fixture.db();
        let mut state = serde_json::to_value(control_state(&db).unwrap()).unwrap();
        // A well-formed receipt, and one filed under another index.
        state["receipts"] = serde_json::json!({
            "3": [intent(50), at(2), receipt(50, 3)],
            "4": [intent(51), at(2), receipt(51, 3)],
        });
        save_control_state(&db, &serde_json::from_value(state).unwrap()).unwrap();

        let mut member = raft::Member::new(marker.node_id);
        member.ca = trusted.then(control_ca);
        let id = position(3, 1, 9);
        let membership = Membership::new(
            Some(id),
            raft::Voters::new(
                vec![BTreeSet::from([marker.node_id])],
                BTreeMap::from([(marker.node_id, member)]),
            )
            .unwrap(),
        );
        assert!(crate::replication::rebase_for_recovery(&db, marker, &membership).unwrap());
        let state = control_state(&db).unwrap();
        assert!(state.valid_snapshot(marker, id, &membership), "{trusted}");
        let kept: Vec<_> = serde_json::to_value(&state).unwrap()["receipts"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            kept,
            if trusted {
                vec!["3".to_owned()]
            } else {
                vec![]
            }
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn one_frozen_candidate_publishes_to_one_fixed_target_through_every_alias() {
    let (candidate, source, _seed) = seeded_pair().await;
    let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
    let path = target(&candidate);
    let receipt = publish_to(&candidate).await.unwrap();
    let published = dump(&path);
    let directory = candidate.path.parent().unwrap().to_owned();
    assert_eq!(
        entries(&directory),
        [
            "recovery-publication",
            "recovery-publication.witness",
            "store.db",
            "store.db-lock"
        ]
    );

    // A symlink to the database, a symlink to its directory and a path
    // with redundant components all name the same frozen store, derive the
    // same target and confirm the same publication without writing.
    let links = tempfile::tempdir().unwrap();
    let file_link = links.path().join("linked.db");
    std::os::unix::fs::symlink(&candidate.path, &file_link).unwrap();
    let directory_link = links.path().join("linked-directory");
    std::os::unix::fs::symlink(&directory, &directory_link).unwrap();
    let redundant = directory.join(".").join("store.db");
    for alias in [
        file_link.clone(),
        directory_link.join("store.db"),
        redundant,
    ] {
        assert_eq!(publication_target(&alias).unwrap(), path, "{alias:?}");
        assert_eq!(
            publish(RecoveryEntry::Enabled, &alias, candidate.local, effect()).await,
            Ok(receipt.clone()),
            "{alias:?}"
        );
    }
    assert_eq!(entries(links.path()), ["linked-directory", "linked.db"]);

    // Renamed inside its own directory, the store keeps its one target.
    let renamed = directory.join("renamed.db");
    std::fs::rename(&candidate.path, &renamed).unwrap();
    assert_eq!(publication_target(&renamed).unwrap(), path);
    assert_eq!(
        publish(RecoveryEntry::Enabled, &renamed, candidate.local, effect()).await,
        Ok(receipt.clone())
    );
    std::fs::rename(&renamed, &candidate.path).unwrap();
    assert_eq!(dump(&path), published);

    // A hard link would be another name in another directory, so every
    // name refuses and no second target appears.
    let other = tempfile::tempdir().unwrap();
    let hard = other.path().join("store.db");
    std::fs::hard_link(&candidate.path, &hard).unwrap();
    for name in [&candidate.path, &hard] {
        assert_eq!(
            publish(RecoveryEntry::Enabled, name, candidate.local, effect()).await,
            Err(SurrenderError::PublicationTargetAliased),
            "{name:?}"
        );
    }
    assert!(!other.path().join(TARGET_DIRECTORY).exists());
    std::fs::remove_file(&hard).unwrap();
    assert_eq!(publish_to(&candidate).await, Ok(receipt));
    assert_eq!(dump(&path), published);

    // A target directory that is a link to elsewhere is refused before
    // anything is written through it.
    let fresh = copy_survivor(&candidate);
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(
        elsewhere.path(),
        fresh.path.parent().unwrap().join(TARGET_DIRECTORY),
    )
    .unwrap();
    assert_eq!(
        publish_to(&fresh).await,
        Err(SurrenderError::PublicationTargetAliased)
    );
    assert!(entries(elsewhere.path()).is_empty());
    // So is one that is a file.
    let file = copy_survivor(&candidate);
    std::fs::write(file.path.parent().unwrap().join(TARGET_DIRECTORY), b"x").unwrap();
    assert_eq!(
        publish_to(&file).await,
        Err(SurrenderError::PublicationTargetAliased)
    );
    assert_eq!((frozen_bytes(&candidate), frozen_bytes(&source)), frozen);
}

/// An effect that also strips the candidate, which publication must catch.
struct GreedyEffect(Uuid);

impl MembershipDomainEffect for GreedyEffect {
    fn version(&self) -> &str {
        EFFECT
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
        position: LogPosition,
    ) -> StorageResult<()> {
        ControlEffect(EFFECT).remove_control_authority(rows, identity, position)?;
        ControlEffect(EFFECT).remove_control_authority(
            rows,
            PeerIdentity {
                node_id: self.0,
                ..identity
            },
            position,
        )
    }
}

#[tokio::test]
async fn a_trusted_candidate_keeps_its_control_authority_or_publication_refuses() {
    // The candidate keeps exactly its own row and CA in a publication.
    let (candidate, _source, cas) = trusted_pair().await;
    let own = cas[&candidate.local.node_id].clone();
    let path = target(&candidate);
    let receipt = publish_to(&candidate).await.unwrap();
    let row = nodes(&path).remove(&candidate.local.node_id).unwrap();
    assert!(row.cluster.roles.control);
    assert_eq!(row.cluster.control_ca, Some(own.clone()));
    let db = Connection::open(&path).unwrap();
    let trust = crate::replication::applied_trust(&db, receipt.marker).unwrap();
    assert_eq!(trust.issuers[&candidate.local.node_id].1, own);
    drop(db);

    // An effect that also strips the candidate is refused.
    let (candidate, source, _) = trusted_pair().await;
    let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
    assert_eq!(
        publish(
            RecoveryEntry::Enabled,
            &candidate.path,
            candidate.local,
            Arc::new(GreedyEffect(candidate.local.node_id)),
        )
        .await,
        Err(SurrenderError::CandidateAuthorityInconsistent)
    );
    assert!(!targeted(&candidate));
    assert_eq!((frozen_bytes(&candidate), frozen_bytes(&source)), frozen);

    // A roster that trusts the candidate's CA while its row lacks the
    // control role, carries another CA or another incarnation is refused.
    let other = control_ca();
    for case in ["role", "ca", "incarnation"] {
        let other = other.clone();
        let (candidate, source, _) = trusted_pair_with(move |row| match case {
            "role" => row.cluster.roles.control = false,
            "ca" => row.cluster.control_ca = Some(other.clone()),
            _ => row.cluster.incarnation = 2,
        })
        .await;
        let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
        assert_eq!(
            publish_to(&candidate).await,
            Err(SurrenderError::CandidateAuthorityInconsistent),
            "{case}"
        );
        assert!(!targeted(&candidate), "{case}");
        assert_eq!((frozen_bytes(&candidate), frozen_bytes(&source)), frozen);
    }
}

/// The candidate's witness, read from its directory.
fn read_witness(candidate: &Survivor) -> witness::Witness {
    witness::read(candidate.path.parent().unwrap())
        .unwrap()
        .unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn a_started_publication_is_never_regenerated_once_lost_or_replaced() {
    let (candidate, source, _seed) = seeded_pair().await;
    let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
    let path = target(&candidate);
    let directory = path.parent().unwrap().to_owned();
    let receipt = publish_to(&candidate).await.unwrap();
    let published = read_witness(&candidate);
    assert_eq!(
        published.stage,
        witness::Stage::Published {
            target: witness::file_id(&path).unwrap()
        }
    );
    assert_eq!(published.receipt, receipt);
    assert_eq!(published.epoch, receipt.marker.epoch);
    assert_eq!(published.candidate, candidate.local);

    // The recovery epoch starts and acknowledges a write.
    let (_network, store) = start(&path, receipt.marker).await;
    store
        .propose(crate::tests::initialise(store.identity()))
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    let written = dump(&path);
    assert_eq!(publish_to(&candidate).await, Ok(receipt.clone()));

    // Moved away, the target is lost and not rebuilt from the seed, which
    // would silently drop the acknowledged write.
    let aside = tempfile::tempdir().unwrap();
    let moved = aside.path().join(TARGET_NAME);
    std::fs::rename(&path, &moved).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationLost)
    );
    assert!(!path.exists());
    assert!(!sibling_exists(&path, ".publish"));
    // Moved back, the same file confirms with its write.
    std::fs::rename(&moved, &path).unwrap();
    assert_eq!(publish_to(&candidate).await, Ok(receipt.clone()));
    assert_eq!(dump(&path), written);

    // A copy in its place is another file, even a byte-identical copy or a
    // fresh publication of the same frozen state with the same receipt.
    let original = directory.join("original.db");
    std::fs::rename(&path, &original).unwrap();
    std::fs::copy(&original, &path).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationReplaced)
    );
    let twin = copy_survivor(&candidate);
    assert_eq!(publish_to(&twin).await, Ok(receipt.clone()));
    std::fs::remove_file(&path).unwrap();
    std::fs::copy(target(&twin), &path).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationReplaced)
    );
    std::fs::rename(&original, &path).unwrap();
    assert_eq!(publish_to(&candidate).await, Ok(receipt.clone()));
    assert_eq!(dump(&path), written);

    // A missing target directory is lost too, and is not created again.
    let moved_directory = aside.path().join(TARGET_DIRECTORY);
    std::fs::rename(&directory, &moved_directory).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationLost)
    );
    assert!(!targeted(&candidate));
    std::fs::rename(&moved_directory, &directory).unwrap();
    assert_eq!(publish_to(&candidate).await, Ok(receipt.clone()));
    std::fs::remove_dir_all(&directory).unwrap();
    for _ in 0..2 {
        assert_eq!(
            publish_to(&candidate).await,
            Err(SurrenderError::PublicationLost)
        );
        assert!(!targeted(&candidate));
    }
    assert_eq!(read_witness(&candidate), published);
    assert_eq!((frozen_bytes(&candidate), frozen_bytes(&source)), frozen);
}

#[cfg(unix)]
#[tokio::test]
async fn a_witness_binds_one_candidate_file_publication_and_epoch() {
    let (candidate, source, _seed) = seeded_pair().await;
    let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
    let path = target(&candidate);
    let receipt = publish_to(&candidate).await.unwrap();
    let directory = candidate.path.parent().unwrap().to_owned();
    let witness_path = witness::path(&directory);
    assert!(witness_path.parent() == Some(directory.as_path()));
    assert!(!witness_path.starts_with(path.parent().unwrap()));
    let sealed = std::fs::read(&witness_path).unwrap();
    let published = read_witness(&candidate);
    let restore = || std::fs::write(&witness_path, &sealed).unwrap();

    // Alias: copied beside a copy of the frozen store, with or without its
    // target, the witness names another database file and refuses.
    for with_target in [false, true] {
        let twin = copy_survivor(&candidate);
        let twin_directory = twin.path.parent().unwrap();
        std::fs::copy(&witness_path, witness::path(twin_directory)).unwrap();
        if with_target {
            std::fs::create_dir(twin_directory.join(TARGET_DIRECTORY)).unwrap();
            std::fs::copy(&path, target(&twin)).unwrap();
        }
        assert_eq!(
            publish_to(&twin).await,
            Err(SurrenderError::PublicationWitnessInvalid),
            "{with_target}"
        );
        assert_eq!(targeted(&twin), with_target);
    }

    // Tampered: a torn, edited or non-file witness refuses.
    std::fs::write(&witness_path, &sealed[..sealed.len() / 2]).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationWitnessInvalid)
    );
    let mut edited: serde_json::Value = serde_json::from_slice(&sealed).unwrap();
    edited["witness"]["epoch"] = (published.epoch + 1).into();
    std::fs::write(&witness_path, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationWitnessInvalid)
    );
    std::fs::remove_file(&witness_path).unwrap();
    std::fs::create_dir(&witness_path).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationWitnessInvalid)
    );
    std::fs::remove_dir(&witness_path).unwrap();
    restore();
    assert_eq!(publish_to(&candidate).await, Ok(receipt.clone()));

    // Stale or rebound: a well-sealed witness of another candidate, epoch,
    // seed or publication, or naming another target file, refuses.
    let Some(target_file) = (match published.stage {
        witness::Stage::Published { target } => Some(target),
        witness::Stage::Staged => None,
    }) else {
        panic!("publication returned under a staged witness");
    };
    let other_file = witness::FileId {
        inode: target_file.inode + 1,
        ..target_file
    };
    let mut rebound = Vec::new();
    let mut changed = published.clone();
    changed.candidate.epoch += 1;
    rebound.push((changed, SurrenderError::PublicationWitnessInvalid));
    let mut changed = published.clone();
    changed.candidate.node_id = Uuid::from_u128(SOURCE);
    rebound.push((changed, SurrenderError::PublicationWitnessInvalid));
    let mut changed = published.clone();
    changed.candidate_file.inode += 1;
    rebound.push((changed, SurrenderError::PublicationWitnessInvalid));
    let mut changed = published.clone();
    changed.epoch += 1;
    rebound.push((changed, SurrenderError::PublicationWitnessInvalid));
    let mut changed = published.clone();
    changed.receipt.seed.chunks += 1;
    rebound.push((changed, SurrenderError::PublicationWitnessInvalid));
    let mut changed = published.clone();
    changed.receipt.membership.index += 1;
    rebound.push((changed, SurrenderError::ConflictingPublication));
    let mut changed = published.clone();
    changed.receipt.domain_effect = "another/1".to_owned();
    rebound.push((changed, SurrenderError::ConflictingPublication));
    let mut changed = published.clone();
    changed.stage = witness::Stage::Published { target: other_file };
    rebound.push((changed, SurrenderError::PublicationReplaced));
    for (changed, error) in rebound {
        witness::write(&directory, &changed).unwrap();
        assert_eq!(publish_to(&candidate).await, Err(error), "{changed:?}");
        assert_eq!(read_witness(&candidate), changed, "refusal writes nothing");
    }
    restore();

    // Once the epoch has started, neither a witness rolled back to staged
    // nor a deleted witness adopts the target again.
    let (_network, store) = start(&path, receipt.marker).await;
    store
        .propose(crate::tests::initialise(store.identity()))
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    let written = dump(&path);
    let mut staged = published.clone();
    staged.stage = witness::Stage::Staged;
    witness::write(&directory, &staged).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationReplaced)
    );
    std::fs::remove_file(&witness_path).unwrap();
    assert_eq!(
        publish_to(&candidate).await,
        Err(SurrenderError::PublicationReplaced)
    );
    assert!(!witness_path.exists());
    restore();
    assert_eq!(publish_to(&candidate).await, Ok(receipt));
    assert_eq!(dump(&path), written);
    assert_eq!((frozen_bytes(&candidate), frozen_bytes(&source)), frozen);
}

/// A member that joins the recovery epoch.
const JOINER: u128 = 9;

/// Append a blank entry at the frozen log's tail, which the seed replays.
fn append(survivor: &Survivor, term: u64) -> LogPosition {
    let db = survivor.db();
    let tail = raft::durable_tail(&db).unwrap().unwrap();
    let id = position(term, survivor.local.node_id.as_u128(), tail.index + 1);
    db.execute(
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
    LogPosition::from_log_id(&id)
}

/// The holds an old epoch leaves in its replicated state, as JSON.
#[derive(Clone, Debug, PartialEq)]
struct Holds {
    /// The control state's offers, activation and dispatch capability.
    control: serde_json::Value,
    /// The retained renewal confirmations.
    renewals: serde_json::Value,
}

const HOLD_FIELDS: [&str; 4] = [
    "vm_dispatch",
    "maintenance_offer",
    "prior_maintenance_offers",
    "maintenance_activations",
];

/// The old-epoch holds a store's replicated state carries.
fn inherited(db: &Connection) -> Holds {
    let state = serde_json::to_value(control_state(db).unwrap()).unwrap();
    Holds {
        control: HOLD_FIELDS
            .iter()
            .map(|field| ((*field).to_owned(), state[*field].clone()))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        renewals: raft_state::<serde_json::Value>(db, "renewal_history")
            .unwrap()
            .unwrap(),
    }
}

fn recovery_bases(db: &Connection) -> Vec<LogPosition> {
    control_state(db).unwrap().recovery_bases
}

/// Plant, at five new tail positions of the frozen source log, the holds
/// the old epoch's leadership left: a renewal confirmation, an offer, its
/// activation and a successor offer, with the dispatch capability they
/// need and the failover setting dispatch requires at creation. `edit` may
/// then alter the planted JSON.
fn plant_holds(
    source: &Survivor,
    intent: &Intent,
    edit: impl FnOnce(&mut serde_json::Value, &mut serde_json::Value),
) -> Holds {
    use crate::replication::{
        CommittedMaintenanceActivation, CommittedMaintenanceOffer, LeaderCommandAuthority,
        MaintenanceAcknowledgement, MaintenanceHostRequests, MaintenanceProposal,
    };
    let term = raft::durable_tail(&source.db())
        .unwrap()
        .unwrap()
        .committed_leader_id()
        .term;
    let at: Vec<_> = (0..5).map(|_| append(source, term)).collect();
    let leader = PeerIdentity::from_marker(source.local, 1);
    let authority = LeaderCommandAuthority {
        leader,
        term,
        membership: Revision {
            term: intent.activation.term,
            leader: intent.activation.leader,
            index: intent.activation.index,
        },
    };
    let host = canaveral_domain::NodeActor {
        node_id: Uuid::from_u128(30),
        incarnation: 1,
    };
    let challenges = vec![Uuid::from_u128(31)];
    let proposal = MaintenanceProposal {
        hosts: vec![MaintenanceHostRequests {
            host,
            challenges: challenges.clone(),
        }],
        duration_ns: 1,
    };
    let offer = |position| CommittedMaintenanceOffer {
        authority,
        position,
        proposal: proposal.clone(),
    };
    let db = source.db();
    let mut state = control_state(&db).unwrap();
    state.prior_maintenance_offers = vec![offer(at[2])];
    state.maintenance_offer = Some(offer(at[4]));
    state.maintenance_activations = vec![CommittedMaintenanceActivation {
        authority,
        position: at[3],
        offer: at[2],
        acknowledgements: vec![MaintenanceAcknowledgement {
            host,
            offer: at[2],
            challenges,
        }],
    }];
    let mut control = serde_json::to_value(&state).unwrap();
    control["vm_dispatch"] = serde_json::json!({
        "first": at[0],
        "peers": { leader.node_id.to_string(): leader },
    });
    let mut renewals = serde_json::json!([{
        "authority": authority,
        "intent": at[0],
        "confirmation": at[1],
        "command": crate::tests::initialise(crate::Identity {
            installation_id: source.local.installation_id,
            node_id: source.local.node_id,
        }),
        "outcome": canaveral_domain::Outcome::V1(
            canaveral_domain::Applied::Recorded { version: 3 }
        ),
    }]);
    edit(&mut control, &mut renewals);
    let state: ControlState = serde_json::from_value(control).unwrap();
    save_control_state(&db, &state).unwrap();
    save_raft_state(&db, "renewal_history", &renewals).unwrap();
    crate::records::Rows::new(&db, None)
        .put(
            RecordKey::ProtectedHostFailover,
            Record::ProtectedHostFailover,
        )
        .unwrap();
    inherited(&db)
}

/// A recovery ready to publish whose selected image carries old-epoch holds.
async fn seeded_with_holds(
    edit: impl FnOnce(&mut serde_json::Value, &mut serde_json::Value),
) -> (Survivor, Survivor, Holds) {
    let (candidate, source, intent) = pair().await;
    let planted = plant_holds(&source, &intent, edit);
    pledge(&candidate, Some(&source), &intent).await;
    seed(&candidate, &source).await;
    (candidate, source, planted)
}

fn refusal(image: &mut std::fs::File, marker: StoreMarker) -> String {
    snapshot::validate(image, marker, crate::SnapshotLimits::default())
        .err()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn a_new_member_installs_the_recovery_epoch_with_every_inherited_hold() {
    let (candidate, source, planted) = seeded_with_holds(|_, _| {}).await;
    let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
    let path = target(&candidate);
    let receipt = publish_to(&candidate).await.unwrap();
    let marker = receipt.marker;

    // The rebase keeps every hold as its old leader wrote it and records the
    // entry that opened the epoch, which owns no old position.
    let db = Connection::open(&path).unwrap();
    assert_eq!(inherited(&db), planted);
    assert_eq!(recovery_bases(&db), vec![receipt.membership]);
    drop(db);
    assert!(!sibling_exists(&path, "-wal"));
    let joiner_directory = tempfile::tempdir().unwrap();
    let joiner_path = joiner_directory.path().join("store.db");
    std::fs::copy(&path, &joiner_path).unwrap();

    // The new epoch runs and the snapshot Raft builds for it carries them.
    let (_network, store) = start(&path, marker).await;
    store
        .propose(crate::tests::initialise(store.identity()))
        .await
        .unwrap();
    let mut image = snapshot::build(&store.database).await.unwrap();
    let applied = image.meta.last_log_id.unwrap();
    assert!(applied.index > receipt.membership.index);
    store.shutdown().await.unwrap();

    // A new member of the recovery epoch, still at the publication, takes
    // the leader's snapshot and holds exactly the same obligations.
    let joiner = StoreMarker {
        node_id: Uuid::from_u128(JOINER),
        ..marker
    };
    Connection::open(&joiner_path)
        .unwrap()
        .execute(
            "UPDATE identity SET node_id = ?1 WHERE singleton = 1",
            [joiner.node_id.as_bytes().as_slice()],
        )
        .unwrap();
    let receiver =
        Database::open(joiner_path.clone(), OpenMode::Existing(joiner.into()), true).unwrap();
    let limits = crate::SnapshotLimits::default();
    snapshot::validate(&mut image.snapshot, joiner, limits).unwrap();

    // Malformed or malicious images are refused: no base, an extra one, a
    // base moved before inherited holds, an old claim retagged as a claim
    // of the new epoch, or an old claim on the new roster.
    let mut forged = |edit: &dyn Fn(&mut serde_json::Value)| {
        let mut file = snapshot::rewrite_test_header(&mut image.snapshot, joiner, edit);
        refusal(&mut file, joiner)
    };
    let control = "invalid snapshot control state";
    let renewals = "invalid snapshot renewal history";
    assert_eq!(
        forged(&|h| {
            h["control"]
                .as_object_mut()
                .unwrap()
                .remove("recovery_bases");
        }),
        control
    );
    assert_eq!(
        forged(&|h| {
            let mut later = h["control"]["recovery_bases"][0].clone();
            later["index"] = (applied.index).into();
            later["term"] = (applied.committed_leader_id().term + 1).into();
            h["control"]["recovery_bases"]
                .as_array_mut()
                .unwrap()
                .push(later);
        }),
        control
    );
    assert_eq!(
        forged(&|h| {
            let activation = h["control"]["maintenance_activations"][0]["position"].clone();
            h["control"]["recovery_bases"][0]["index"] = activation["index"].clone();
        }),
        control
    );
    assert_eq!(
        forged(&|h| h["control"]["recovery_bases"][0]["index"] = (applied.index + 1).into()),
        control
    );
    for claim in [
        "/control/maintenance_offer/authority/leader/epoch",
        "/control/prior_maintenance_offers/0/authority/leader/epoch",
        "/control/maintenance_activations/0/authority/leader/epoch",
    ] {
        assert_eq!(
            forged(&|h| *h.pointer_mut(claim).unwrap() = marker.epoch.into()),
            control,
            "{claim}"
        );
    }
    assert_eq!(
        forged(&|h| {
            for claim in ["maintenance_offer", "prior_maintenance_offers/0"] {
                *h.pointer_mut(&format!("/control/{claim}/authority/membership/index"))
                    .unwrap() = receipt.membership.index.into();
            }
        }),
        control
    );
    assert_eq!(
        forged(
            &|h| h["renewals"]["recent"][0]["authority"]["leader"]["epoch"] = marker.epoch.into()
        ),
        renewals
    );
    assert_eq!(
        forged(&|h| h["renewals"]["recent"][0]["authority"]["membership"] =
            serde_json::to_value(receipt.membership).unwrap()),
        renewals
    );

    snapshot::install(&receiver, image.meta.clone(), image.snapshot)
        .await
        .unwrap();
    let joined = receiver
        .run(|handle| {
            Ok((
                inherited(&handle.connection),
                recovery_bases(&handle.connection),
                raft::last_applied(&handle.connection)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(joined, (planted, vec![receipt.membership], Some(applied)));
    receiver.close().await.unwrap();

    // Neither frozen store changed.
    assert_eq!((frozen_bytes(&candidate), frozen_bytes(&source)), frozen);
}

#[tokio::test]
async fn ordinary_snapshots_carry_no_recovery_base() {
    let survivor = Survivor::new(5).await;
    let db = Database::open(
        survivor.path.clone(),
        OpenMode::Existing(survivor.local.into()),
        true,
    )
    .unwrap();
    let mut image = snapshot::build(&db).await.unwrap();
    db.close().await.unwrap();
    let limits = crate::SnapshotLimits::default();
    snapshot::validate(&mut image.snapshot, survivor.local, limits).unwrap();
    let base =
        serde_json::to_value(LogPosition::from_log_id(&image.meta.last_log_id.unwrap())).unwrap();
    let mut forged = snapshot::rewrite_test_header(&mut image.snapshot, survivor.local, |h| {
        h["control"]["recovery_bases"] = serde_json::json!([base]);
    });
    assert_eq!(
        refusal(&mut forged, survivor.local),
        "invalid snapshot control state"
    );
}

#[tokio::test]
async fn publication_refuses_inherited_holds_no_new_member_could_install() {
    type Edit = fn(&mut serde_json::Value, &mut serde_json::Value);
    let cases: [(&str, Edit); 3] = [
        // A confirmation the old log claims for a leader of the new epoch.
        ("retagged renewal", |_, renewals| {
            renewals[0]["authority"]["leader"]["epoch"] = 2.into();
        }),
        // An offer past the end of the frozen log.
        ("offer past the log", |control, _| {
            let index = control["maintenance_offer"]["position"]["index"]
                .as_u64()
                .unwrap();
            control["maintenance_offer"]["position"]["index"] = (index + 1).into();
        }),
        // An activation retagged into the new epoch.
        ("retagged activation", |control, _| {
            control["maintenance_activations"][0]["authority"]["leader"]["epoch"] = 2.into();
        }),
    ];
    for (case, edit) in cases {
        let (candidate, source, _) = seeded_with_holds(edit).await;
        let frozen = (frozen_bytes(&candidate), frozen_bytes(&source));
        assert_eq!(
            publish_to(&candidate).await,
            Err(SurrenderError::InheritedStateInvalid),
            "{case}"
        );
        assert!(!targeted(&candidate), "{case}");
        assert_eq!(
            (frozen_bytes(&candidate), frozen_bytes(&source)),
            frozen,
            "{case}"
        );
    }
}

/// The lone survivor of two, with voter 2 lost and host-only nodes 8, 11
/// and 12 listed beside it. Its own image, which the seed replays, holds a
/// node row for voter 2 under incarnation 2, for listed hosts 8 and 11 and
/// for unlisted host 9, each with a mesh key of its own; listed host 12 has
/// no row. `setup` may change the image's rows and mesh journal before the
/// seed; it gets the frozen log's last index.
async fn listed_lone(setup: impl FnOnce(&mut crate::records::Rows<'_>, u64)) -> Survivor {
    let candidate = Survivor::new(CANDIDATE).await;
    let activation = candidate.membership().log_id().unwrap();
    let mut intent = intent(2, [2], activation);
    intent.fenced_hosts = [8, 11, 12].map(Uuid::from_u128).into();
    candidate.freeze(activation, &intent.voters);
    let template = nodes(&candidate.path)
        .remove(&candidate.local.node_id)
        .unwrap();
    let db = candidate.db();
    let mut rows = crate::records::Rows::new(&db, None);
    for (node, incarnation, control) in [(2, 2, true), (8, 1, false), (9, 1, false), (11, 1, false)]
    {
        let id = Uuid::from_u128(node);
        let mut row = template.clone();
        row.id = id;
        row.name = format!("Node {node}");
        row.cluster.incarnation = incarnation;
        row.cluster.roles.control = control;
        row.cluster.control_ca = None;
        row.cluster.identity.mesh_public_key = format!("mesh-key-{node}");
        rows.put(node_key(id), Record::Resource(Resource::Node(row)))
            .unwrap();
    }
    setup(&mut rows, candidate.applied().index);
    drop(rows);
    drop(db);
    pledge(&candidate, None, &intent).await;
    seed(&candidate, &candidate).await;
    candidate
}

fn put_fences(rows: &mut crate::records::Rows<'_>, fences: MeshFences) {
    rows.put(RecordKey::MeshFences, Record::MeshFences(fences))
        .unwrap();
}

#[tokio::test]
async fn publication_revokes_every_listed_mesh_key_at_the_sole_voter_entry() {
    let stale = NodeActor {
        node_id: Uuid::from_u128(9),
        incarnation: 1,
    };
    let mut prior = MeshFences::default();
    // Voter 2's earlier incarnation, closed by the current one. It does not
    // stand in for the current incarnation's key.
    let mut earlier = fence(2, 1, "old-key-2");
    earlier.cleaned = Some(NodeActor {
        node_id: Uuid::from_u128(2),
        incarnation: 2,
    });
    prior.revocations.insert(MeshRevision::at(1), earlier);
    // Listed host 8 was already revoked as an ordinary lost host.
    prior
        .revocations
        .insert(MeshRevision::at(2), fence(8, 1, "mesh-key-8"));
    // A host that left no row.
    prior
        .revocations
        .insert(MeshRevision::at(3), fence(20, 1, "retired-20"));
    let journal = prior.clone();
    let original = listed_lone(move |rows, last| {
        assert!(last > 3);
        let mut journal = journal;
        // The newest read-back the old epoch could hold.
        journal.read_back.insert(
            stale.node_id,
            MeshReadBack {
                incarnation: 1,
                through: last,
            },
        );
        put_fences(rows, journal);
    })
    .await;
    prior = fences(&original.path);
    let frozen = frozen_bytes(&original);
    let lost = Uuid::from_u128(2);
    let before = nodes(&original.path);
    let replayed = records_except_fences(&original.path, &[lost]);

    let reference_candidate = copy_survivor(&original);
    let reference = target(&reference_candidate);
    let receipt = publish_to(&reference_candidate).await.unwrap();
    let cut = receipt.membership.index;

    // Voter 2's current key and host 11's key are revoked at the
    // sole-voter entry, in node ID order. Host 8 keeps its own revocation,
    // host 12 has no key, and every replayed revocation and read-back stays.
    let mut expected = prior.clone();
    expected.revocations.insert(
        MeshRevision {
            index: cut,
            slot: 0,
        },
        fence(2, 2, "mesh-key-2"),
    );
    expected.revocations.insert(
        MeshRevision {
            index: cut,
            slot: 1,
        },
        fence(11, 1, "mesh-key-11"),
    );
    let published = fences(&reference);
    assert_eq!(published, expected);
    assert_authority(&reference, &before, &[lost]);
    assert_eq!(records_except_fences(&reference, &[lost]), replayed);

    // Only the listed nodes lose mesh authority, and no read-back of the
    // old epoch reaches the cut.
    let listed = [2, 8, 11].map(Uuid::from_u128);
    for (id, node) in &before {
        assert_eq!(
            published.allows(actor(node), &node.cluster.identity.mesh_public_key),
            !listed.contains(id),
            "{id}"
        );
        assert!(!published.acknowledged(actor(node), cut), "{id}");
    }
    assert!(!published.needs_ack(stale, cut - 1));
    assert!(published.needs_ack(stale, cut));

    // A retry confirms the same publication and writes nothing, and a crash
    // before or after the rename converges on the same cut.
    let published_state = dump(&reference);
    assert_eq!(publish_to(&reference_candidate).await.unwrap(), receipt);
    assert_eq!(dump(&reference), published_state);
    for point in ["staged", "renamed"] {
        let candidate = copy_survivor(&original);
        crash(&candidate, point).await;
        assert_eq!(publish_to(&candidate).await.unwrap(), receipt, "{point}");
        assert_eq!(dump(&target(&candidate)), published_state, "{point}");
    }

    // Started, the epoch's first plans exclude both, and the exclusion
    // replacement needs is read at the cut.
    let (_network, store) = start(&reference, receipt.marker).await;
    let control = store.read_control_snapshot().await.unwrap().unwrap();
    assert_eq!(control.mesh_fences, expected);
    let exclusion = store
        .mesh_exclusion(fence(11, 1, "").target, || None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(exclusion.revision, cut);
    assert!(!exclusion.all_acknowledged());
    store.shutdown().await.unwrap();
    assert_eq!(frozen_bytes(&original), frozen);
}

#[tokio::test]
async fn two_of_four_revokes_both_lost_voters_mesh_keys_at_one_cut() {
    let (candidate, source, _) = trusted_pair().await;
    let before = nodes(&source.path);
    assert_eq!(fences(&source.path), MeshFences::default());
    let receipt = publish_to(&candidate).await.unwrap();
    let path = target(&candidate);
    let cut = receipt.membership.index;

    // Voter 4's row is a newer incarnation than the roster names; its
    // current key is the one revoked.
    let published = fences(&path);
    assert_eq!(
        published,
        MeshFences {
            revocations: BTreeMap::from([
                (
                    MeshRevision {
                        index: cut,
                        slot: 0
                    },
                    fence(3, 1, "mesh-key-3")
                ),
                (
                    MeshRevision {
                        index: cut,
                        slot: 1
                    },
                    fence(4, 2, "mesh-key-4")
                ),
            ]),
            read_back: BTreeMap::new(),
        }
    );
    // The surviving voters, the learner, the node outside the roster and the
    // host keep their mesh authority.
    for (id, node) in &before {
        let lost = [3, 4].map(Uuid::from_u128).contains(id);
        assert_eq!(
            published.allows(actor(node), &node.cluster.identity.mesh_public_key),
            !lost,
            "{id}"
        );
    }

    // One read-back through the cut covers both revocations; the snapshot
    // Raft rebuilds carries the shared revision, and a restart keeps it.
    let survivor = actor(&before[&source.local.node_id]);
    let mut read = published.clone();
    read.read_back.insert(
        survivor.node_id,
        MeshReadBack {
            incarnation: survivor.incarnation,
            through: cut,
        },
    );
    assert!(published.needs_ack(survivor, cut));
    assert!(!read.needs_ack(survivor, cut));
    let (_network, store) = start(&path, receipt.marker).await;
    assert_eq!(
        store
            .read_control_snapshot()
            .await
            .unwrap()
            .unwrap()
            .mesh_fences,
        published
    );
    store
        .propose(crate::tests::initialise(store.identity()))
        .await
        .unwrap();
    assert!(store.health().await.unwrap().snapshot_last_index >= Some(cut));
    store.shutdown().await.unwrap();
    let image = snapshot_bytes(&path);
    assert!(holds(&image, &format!("\"{cut}.1\"")) || holds(&image, &format!("\\\"{cut}.1\\\"")));
    let (_network, store) = start(&path, receipt.marker).await;
    assert_eq!(
        store
            .read_control_snapshot()
            .await
            .unwrap()
            .unwrap()
            .mesh_fences,
        published
    );
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn publication_fences_a_keyless_voter_and_acknowledges_every_slot_at_its_cut() {
    // A surviving voter and the second listed voter never published keys.
    // The empty string is not a shared identity.
    let (candidate, source, _) = trusted_pair_rows(|row| {
        if [SOURCE, 4].contains(&row.id.as_u128()) {
            row.cluster.identity.mesh_public_key.clear();
        }
    })
    .await;
    let before = nodes(&source.path);
    let survivor = actor(&before[&source.local.node_id]);
    let lost = actor(&before[&Uuid::from_u128(4)]);
    let path = target(&candidate);
    let receipt = publish_to(&candidate).await.unwrap();
    let published = fences(&path);
    let cut = published.latest_index().unwrap();
    assert_eq!(published.at(cut).count(), 2);
    let second = &published.revocations[&MeshRevision {
        index: cut,
        slot: 1,
    }];
    assert_eq!(second.target, lost);
    assert!(second.public_key.is_empty());
    assert!(published.allows(survivor, ""));
    assert!(!published.allows(lost, ""));
    assert!(!published.allows(lost, "new-key"));
    assert!(published.needs_ack(survivor, cut));

    // Exercise a committed read-back through the membership entry, not
    // just the in-memory predicate. Both slots must survive the restart.
    let (_network, store) = start(&path, receipt.marker).await;
    assert_eq!(
        store.acknowledge_mesh(survivor, cut).await.unwrap(),
        canaveral_domain::Applied::Empty.into()
    );
    store.shutdown().await.unwrap();
    let (_network, store) = start(&path, receipt.marker).await;
    let read = store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .mesh_fences;
    assert_eq!(read.revocations, published.revocations);
    assert!(read.acknowledged(survivor, cut));
    assert!(!read.needs_ack(survivor, cut));
    assert!(!read.allows(lost, ""));
    assert!(read.allows(survivor, ""));
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn publication_refuses_rather_than_skip_a_listed_mesh_key() {
    // Unlisted host 9 holds listed host 11's key.
    let shared = listed_lone(|rows, _| {
        let id = Uuid::from_u128(9);
        let Some(Record::Resource(Resource::Node(mut row))) = rows.get(&node_key(id)).unwrap()
        else {
            panic!("host 9 has a row");
        };
        row.cluster.identity.mesh_public_key = "mesh-key-11".into();
        rows.put(node_key(id), Record::Resource(Resource::Node(row)))
            .unwrap();
    })
    .await;
    // Voter 2's current incarnation is revoked under another key.
    let conflict = listed_lone(|rows, _| {
        let mut journal = MeshFences::default();
        journal
            .revocations
            .insert(MeshRevision::at(1), fence(2, 2, "other-key"));
        put_fences(rows, journal);
    })
    .await;
    // Room for voter 2's revocation but not also host 11's.
    let full = listed_lone(|rows, _| {
        let revocations = (0..MeshFences::MAX_REVOCATIONS as u32 - 1)
            .map(|slot| {
                (
                    MeshRevision { index: 1, slot },
                    fence(1_000 + u128::from(slot), 1, &format!("retired-{slot}")),
                )
            })
            .collect();
        put_fences(
            rows,
            MeshFences {
                revocations,
                read_back: BTreeMap::new(),
            },
        );
    })
    .await;
    // A read-back no entry of the frozen log could commit would already
    // acknowledge the cut.
    let ahead = listed_lone(|rows, last| {
        let mut journal = MeshFences::default();
        journal.read_back.insert(
            Uuid::from_u128(9),
            MeshReadBack {
                incarnation: 1,
                through: last + 1,
            },
        );
        put_fences(rows, journal);
    })
    .await;
    for (candidate, refusal) in [
        (ahead, SurrenderError::Storage(StoreError::Corrupt)),
        (shared, SurrenderError::ListedMeshKeyShared),
        (conflict, SurrenderError::ListedMeshFenceConflict),
        (full, SurrenderError::MeshFenceCapacity),
    ] {
        let frozen = frozen_bytes(&candidate);
        assert_eq!(publish_to(&candidate).await, Err(refusal));
        assert!(!targeted(&candidate), "{refusal:?}");
        assert_eq!(frozen_bytes(&candidate), frozen, "{refusal:?}");
    }
}
/// A replication transport on a network of its own, for starts that must be
/// refused before they reach any peer.
fn lone_options(
    identity: PeerIdentity,
    seeds: Vec<crate::replication::Peer>,
) -> ReplicationOptions {
    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let mut options = ReplicationOptions::new(network.attach(identity).unwrap());
    options.seed_peers = seeds;
    options
}

/// Attach `identity` again once a stopped store's tasks let go of it.
async fn reattach(network: &MemoryNetwork, identity: PeerIdentity) -> ReplicationOptions {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if let Ok(transport) = network.attach(identity) {
                break ReplicationOptions::new(transport);
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

fn recovery_learner_key(path: &Path) -> Option<StoreMarker> {
    raft_state(
        &Connection::open(path).unwrap(),
        crate::database::RECOVERY_LEARNER,
    )
    .unwrap()
}

async fn wait_applied(store: &SqliteStore, index: u64) {
    store
        .raft
        .wait(Some(std::time::Duration::from_secs(30)))
        .applied_index_at_least(Some(index), "recovery learner catch-up")
        .await
        .unwrap();
}

/// Gate 2 for a genuinely empty member: a node provisioned only with the
/// recovery epoch's marker and a seed peer holds no installation or epoch
/// record, takes the epoch only from a snapshot of exactly that epoch, and
/// then catches up and restarts as a learner that holds the old epoch's
/// obligations without any authority to act on them.
#[tokio::test]
async fn an_empty_learner_takes_the_recovery_epoch_only_from_its_snapshot() {
    use crate::raft::Backend;
    use openraft::storage::{IOFlushed, RaftLogStorage, RaftStateMachine};

    let (candidate, source, planted) = seeded_with_holds(|_, _| {}).await;
    let receipt = publish_to(&candidate).await.unwrap();
    let marker = receipt.marker;
    assert!(marker.epoch > canaveral_domain::INITIAL_EPOCH);
    let path = target(&candidate);

    let network = MemoryNetwork::new(7, Arc::new(TokioClock));
    let leader_identity = PeerIdentity::from_marker(marker, 1);
    let leader_peer = crate::replication::Peer {
        identity: leader_identity,
        addresses: Vec::new(),
    };
    let leader = SqliteStore::open_replicated(
        &path,
        marker,
        ReplicationOptions::new(network.attach(leader_identity).unwrap()),
    )
    .await
    .unwrap();
    leader
        .propose(crate::tests::initialise(leader.identity()))
        .await
        .unwrap();

    let learner_marker = StoreMarker {
        node_id: Uuid::from_u128(JOINER),
        ..marker
    };
    let learner_identity = PeerIdentity::from_marker(learner_marker, 1);
    let directory = tempfile::tempdir().unwrap();
    let learner_path = directory.path().join("store.db");

    // Refused before anything is written: the disabled entry point, the
    // ordinary empty-member paths, the initial epoch, no seed, a transport
    // of another epoch, and a seed that is stale or of another installation.
    let stale_seed = crate::replication::Peer {
        identity: PeerIdentity {
            epoch: canaveral_domain::INITIAL_EPOCH,
            ..leader_identity
        },
        addresses: Vec::new(),
    };
    let foreign_seed = crate::replication::Peer {
        identity: PeerIdentity {
            installation_id: Uuid::from_u128(11),
            ..leader_identity
        },
        addresses: Vec::new(),
    };
    let initial_marker = StoreMarker {
        epoch: canaveral_domain::INITIAL_EPOCH,
        ..learner_marker
    };
    for (case, entry, provisioned, transport, seeds) in [
        (
            "disabled",
            RecoveryEntry::Disabled,
            learner_marker,
            learner_identity,
            vec![leader_peer.clone()],
        ),
        (
            "initial epoch",
            RecoveryEntry::Enabled,
            initial_marker,
            PeerIdentity::from_marker(initial_marker, 1),
            vec![leader_peer.clone()],
        ),
        (
            "no seed",
            RecoveryEntry::Enabled,
            learner_marker,
            learner_identity,
            Vec::new(),
        ),
        (
            "transport epoch",
            RecoveryEntry::Enabled,
            learner_marker,
            PeerIdentity::from_marker(initial_marker, 1),
            vec![leader_peer.clone()],
        ),
        (
            "stale seed",
            RecoveryEntry::Enabled,
            learner_marker,
            learner_identity,
            vec![stale_seed.clone()],
        ),
        (
            "foreign seed",
            RecoveryEntry::Enabled,
            learner_marker,
            learner_identity,
            vec![foreign_seed],
        ),
    ] {
        assert_eq!(
            crate::recovery::create_learner(
                entry,
                &learner_path,
                provisioned,
                lone_options(transport, seeds),
            )
            .await
            .err(),
            Some(OpenError::RaftStartup),
            "{case}"
        );
        assert!(entries(directory.path()).is_empty(), "{case}");
    }
    assert_eq!(
        crate::recovery::RECOVERY_ENTRY,
        RecoveryEntry::Disabled,
        "this build provisions no recovery learner"
    );
    let mut options = lone_options(learner_identity, vec![leader_peer.clone()]);
    options.seed_peers = vec![leader_peer.clone()];
    assert_eq!(
        SqliteStore::create_replicated_learner(&learner_path, learner_marker, options)
            .await
            .err(),
        Some(OpenError::EpochStateMismatch {
            marker: learner_marker.epoch,
            committed: canaveral_domain::INITIAL_EPOCH,
        })
    );
    assert!(!learner_path.exists());

    // Provisioned and restarted, the learner still holds nothing: no record,
    // log or roster, only its exact marker.
    let mut options = ReplicationOptions::new(network.attach(learner_identity).unwrap());
    options.seed_peers = vec![leader_peer.clone()];
    let learner = crate::recovery::create_learner(
        RecoveryEntry::Enabled,
        &learner_path,
        learner_marker,
        options,
    )
    .await
    .unwrap();
    assert_eq!(learner.marker(), learner_marker);
    assert_eq!(learner.health().await.unwrap().last_applied, None);
    assert!(!learner.is_sole_voter().await.unwrap());
    learner.shutdown().await.unwrap();
    assert_eq!(recovery_learner_key(&learner_path), Some(learner_marker));
    assert!(records(&learner_path).is_empty());
    assert_eq!(
        committed_epoch(&learner_path),
        canaveral_domain::INITIAL_EPOCH
    );

    // Every other start of the pending learner is refused: without a seed,
    // standalone, under another marker, as an initial-epoch bootstrap, for
    // recovery, or when its state is not exactly what provisioning wrote.
    assert_eq!(
        SqliteStore::open_replicated(
            &learner_path,
            learner_marker,
            lone_options(learner_identity, Vec::new()),
        )
        .await
        .err(),
        Some(OpenError::RaftStartup)
    );
    assert_eq!(
        SqliteStore::open(&learner_path, learner_marker).await.err(),
        Some(OpenError::StoreModeMismatch)
    );
    for (expected, error) in [
        (
            StoreMarker {
                epoch: learner_marker.epoch + 1,
                ..learner_marker
            },
            OpenError::ForeignEpoch {
                expected: learner_marker.epoch + 1,
                found: learner_marker.epoch,
            },
        ),
        (
            initial_marker,
            OpenError::ForeignEpoch {
                expected: canaveral_domain::INITIAL_EPOCH,
                found: learner_marker.epoch,
            },
        ),
        (
            StoreMarker {
                node_id: marker.node_id,
                ..learner_marker
            },
            OpenError::ForeignNode {
                expected: marker.node_id,
                found: learner_marker.node_id,
            },
        ),
        (
            StoreMarker {
                installation_id: Uuid::from_u128(11),
                ..learner_marker
            },
            OpenError::ForeignInstallation {
                expected: Uuid::from_u128(11),
                found: learner_marker.installation_id,
            },
        ),
    ] {
        assert_eq!(
            SqliteStore::open_replicated(
                &learner_path,
                expected,
                lone_options(
                    PeerIdentity::from_marker(expected, 1),
                    vec![leader_peer.clone()]
                ),
            )
            .await
            .err(),
            Some(error)
        );
    }
    for transport in [initial_marker, learner_marker] {
        assert!(SqliteStore::create_replicated(
            &learner_path,
            OpenOptions::default(),
            lone_options(PeerIdentity::from_marker(transport, 1), Vec::new()),
        )
        .await
        .is_err());
    }
    assert_eq!(
        Database::open(
            learner_path.clone(),
            OpenMode::Recovery(learner_marker),
            true
        )
        .err(),
        Some(OpenError::EpochStateMismatch {
            marker: learner_marker.epoch,
            committed: canaveral_domain::INITIAL_EPOCH,
        })
    );
    assert!(!sibling_exists(&learner_path, "-wal"));
    let pending = std::fs::read(&learner_path).unwrap();
    let tampered = tempfile::tempdir().unwrap();
    let tampered_path = tampered.path().join("store.db");
    for tamper in [
        "UPDATE raft_state SET data = CAST(replace(CAST(data AS TEXT), '\"epoch\":2', '\"epoch\":3') AS BLOB) WHERE key = 'recovery_learner'",
        "UPDATE identity SET node_id = x'00000000000000000000000000000001'",
        "INSERT INTO raft_log (position, entry) VALUES (0, x'00')",
    ] {
        std::fs::write(&tampered_path, &pending).unwrap();
        Connection::open(&tampered_path)
            .unwrap()
            .execute(tamper, [])
            .unwrap();
        let identity = if tamper.contains("identity") {
            StoreMarker {
                node_id: Uuid::from_u128(1),
                ..learner_marker
            }
        } else {
            learner_marker
        };
        assert!(
            matches!(
                Database::open(
                    tampered_path.clone(),
                    OpenMode::Existing(identity.into()),
                    true
                )
                .err(),
                Some(OpenError::CorruptDatabase | OpenError::Storage(_))
            ),
            "{tamper}"
        );
    }

    // Log-only replay cannot give it the epoch: it neither stores nor
    // applies an entry before its first snapshot.
    std::fs::write(&tampered_path, &pending).unwrap();
    let replay = Database::open(
        tampered_path.clone(),
        OpenMode::Existing(learner_marker.into()),
        true,
    )
    .unwrap();
    let entry = || Entry {
        log_id: position(1, CANDIDATE, 0),
        payload: Payload::Blank,
    };
    let mut backend = Backend(replay.clone());
    assert!(backend
        .append(vec![entry()], IOFlushed::noop())
        .await
        .is_err());
    assert!(backend
        .apply(futures_util::stream::iter([Ok((entry(), None))]))
        .await
        .is_err());
    assert!(replay.recovery_learner_pending().await.unwrap());
    assert_eq!(
        replay
            .run(|handle| raft::durable_tail(&handle.connection))
            .await
            .unwrap(),
        None
    );

    // Older, newer and foreign images are refused, and leave it pending.
    let mut image = snapshot::build(&leader.database).await.unwrap();
    for (case, edit) in [
        ("older epoch", canaveral_domain::INITIAL_EPOCH),
        ("newer epoch", marker.epoch + 1),
    ] {
        let file = snapshot::rewrite_test_header(&mut image.snapshot, marker, |h| {
            h["epoch"] = edit.into();
        });
        assert_eq!(
            snapshot::install(&replay, image.meta.clone(), file)
                .await
                .err()
                .unwrap()
                .to_string(),
            "snapshot belongs to another installation or epoch",
            "{case}"
        );
    }
    let foreign = snapshot::rewrite_test_header(&mut image.snapshot, marker, |h| {
        h["installation"] = serde_json::to_value(Uuid::from_u128(11)).unwrap();
    });
    assert_eq!(
        snapshot::install(&replay, image.meta.clone(), foreign)
            .await
            .err()
            .unwrap()
            .to_string(),
        "snapshot belongs to another installation or epoch",
    );
    // An image of the right epoch whose body lacks the epoch record.
    let stripped = snapshot::rewrite_test_rows(
        &mut image.snapshot,
        marker,
        |h| h["records"] = (h["records"].as_u64().unwrap() - 1).into(),
        |key| *key != RecordKey::InstallationEpoch,
    );
    assert_eq!(
        snapshot::install(&replay, image.meta.clone(), stripped)
            .await
            .err()
            .unwrap()
            .to_string(),
        "snapshot committed epoch does not match snapshot identity",
    );
    assert!(replay.recovery_learner_pending().await.unwrap());
    assert_eq!(
        replay
            .run(|handle| raft::last_applied(&handle.connection))
            .await
            .unwrap(),
        None
    );
    replay.close().await.unwrap();

    // Installed exactly as Raft installs a leader's snapshot, the image
    // gives it the epoch and every inherited hold, and it then stores and
    // applies the log that follows.
    leader.propose(crate::tests::edit(1)).await.unwrap();
    let mut image = snapshot::build(&leader.database).await.unwrap();
    let base = image.meta.last_log_id.unwrap();
    leader.propose(crate::tests::edit(2)).await.unwrap();
    let through = leader.health().await.unwrap().last_applied.unwrap();
    let tail: Vec<Entry> = leader
        .database
        .run(move |handle| {
            let mut statement = handle
                .connection
                .prepare("SELECT entry FROM raft_log WHERE position > ?1 ORDER BY position")
                .map_err(sql_error)?;
            let rows = statement
                .query_map([sql_index(base.index)?], |row| row.get::<_, Vec<u8>>(0))
                .map_err(sql_error)?;
            rows.map(|row| decode(&row.map_err(sql_error)?)).collect()
        })
        .await
        .unwrap();
    let tail_end = tail.last().unwrap().log_id;
    assert_eq!(tail_end.index, through);
    let older = crate::tests::copy_snapshot(&mut image.snapshot);
    let joining = Database::open(
        learner_path.clone(),
        OpenMode::Existing(learner_marker.into()),
        true,
    )
    .unwrap();
    snapshot::install(
        &joining,
        image.meta.clone(),
        crate::tests::copy_snapshot(&mut image.snapshot),
    )
    .await
    .unwrap();
    assert!(!joining.recovery_learner_pending().await.unwrap());
    let mut backend = Backend(joining.clone());
    // Raft purges the log the installed snapshot covers before appending.
    backend.purge(base).await.unwrap();
    backend
        .append(tail.clone(), IOFlushed::noop())
        .await
        .unwrap();
    backend
        .apply(futures_util::stream::iter(
            tail.into_iter().map(|entry| Ok((entry, None))),
        ))
        .await
        .unwrap();
    // An image older than what it applied is refused.
    assert_eq!(
        snapshot::install(&joining, image.meta.clone(), older)
            .await
            .err()
            .unwrap()
            .to_string(),
        "snapshot is older than or conflicts with applied state"
    );
    joining.close().await.unwrap();
    let joined = |path: &Path| {
        let db = Connection::open(path).unwrap();
        (
            inherited(&db),
            recovery_bases(&db),
            raft_state::<StoreMarker>(&db, crate::database::RECOVERY_LEARNER).unwrap(),
            raft::last_applied(&db).unwrap(),
        )
    };
    assert_eq!(
        joined(&learner_path),
        (
            planted.clone(),
            vec![receipt.membership],
            None,
            Some(tail_end)
        )
    );
    assert_eq!(committed_epoch(&learner_path), marker.epoch);
    leader.shutdown().await.unwrap();

    // Restarted, it keeps the epoch and every hold, and holds no authority
    // to act on them: it is a learner of a roster that does not name it,
    // reads nothing locally, never campaigns and cannot open an epoch.
    let mut options = lone_options(learner_identity, vec![leader_peer.clone()]);
    options.seed_peers = vec![leader_peer.clone()];
    let learner = SqliteStore::open_replicated(&learner_path, learner_marker, options)
        .await
        .unwrap();
    assert_eq!(learner.health().await.unwrap().last_applied, Some(through));
    crate::replication::assert_old_epoch_vote_and_append(&learner, stale_seed.identity).await;
    assert!(!learner.is_sole_voter().await.unwrap());
    assert!(learner
        .read(canaveral_domain::Query {
            actor: crate::tests::operator(),
            at: 10,
            kind: canaveral_domain::QueryKind::Get(Subject::Installation),
        })
        .await
        .is_err());
    assert!(!learner.ephemeral_clock_available().await.unwrap());
    // The image records failover, so the learner looks for a leader it
    // does not have and serves no protected dispatch either way.
    assert!(!matches!(
        learner.protected_vm_dispatch_available().await,
        Ok(true)
    ));
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_ne!(learner.local_raft_role_term().unwrap().0, "leader");
    assert_ne!(learner.local_raft_role_term().unwrap().0, "candidate");
    learner.shutdown().await.unwrap();
    let after = joined(&learner_path);
    assert_eq!(after.0, planted);
    assert_eq!(after.3.map(|id| id.index), Some(through));
    let before = std::fs::read(&learner_path).unwrap();
    for transport in [initial_marker, learner_marker] {
        assert!(SqliteStore::create_replicated(
            &learner_path,
            OpenOptions::default(),
            lone_options(PeerIdentity::from_marker(transport, 1), Vec::new()),
        )
        .await
        .is_err());
    }
    assert!(publish(
        RecoveryEntry::Enabled,
        &learner_path,
        learner_marker,
        effect()
    )
    .await
    .is_err());
    assert_eq!(std::fs::read(&learner_path).unwrap(), before);
    let _ = (source, network);
}

/// The same empty learner joins a running recovery epoch through Raft: its
/// leader adds it, sends the epoch's snapshot and then the log, and the
/// learner restarts and catches up again. With its leader gone it never
/// campaigns.
#[tokio::test]
async fn an_empty_learner_joins_the_recovery_epoch_through_raft_and_restarts() {
    // The image carries the old epoch's holds and its dispatch capability,
    // which names only an identity of that epoch.
    let (candidate, _source, planted) = seeded_with_holds(|_, _| {}).await;
    let receipt = publish_to(&candidate).await.unwrap();
    let marker = receipt.marker;
    let path = target(&candidate);
    let network = MemoryNetwork::new(8, Arc::new(TokioClock));
    let leader_identity = PeerIdentity::from_marker(marker, 1);
    let leader_peer = crate::replication::Peer {
        identity: leader_identity,
        addresses: Vec::new(),
    };
    let leader = SqliteStore::open_replicated(
        &path,
        marker,
        ReplicationOptions::new(network.attach(leader_identity).unwrap()),
    )
    .await
    .unwrap();
    leader
        .propose(crate::tests::initialise(leader.identity()))
        .await
        .unwrap();

    let learner_marker = StoreMarker {
        node_id: Uuid::from_u128(JOINER),
        ..marker
    };
    let learner_identity = PeerIdentity::from_marker(learner_marker, 1);
    let directory = tempfile::tempdir().unwrap();
    let learner_path = directory.path().join("store.db");
    let mut options = ReplicationOptions::new(network.attach(learner_identity).unwrap());
    options.seed_peers = vec![leader_peer.clone()];
    let learner = crate::recovery::create_learner(
        RecoveryEntry::Enabled,
        &learner_path,
        learner_marker,
        options,
    )
    .await
    .unwrap();
    let revision = leader.view().await.unwrap().committed.revision.unwrap();
    leader
        .add_learner(
            crate::replication::Peer {
                identity: learner_identity,
                addresses: Vec::new(),
            },
            revision,
        )
        .await
        .unwrap();
    leader.propose(crate::tests::edit(1)).await.unwrap();
    let through = leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(&learner, through).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");
    assert!(!learner.is_sole_voter().await.unwrap());
    learner.shutdown().await.unwrap();
    assert_eq!(recovery_learner_key(&learner_path), None);
    assert_eq!(committed_epoch(&learner_path), marker.epoch);
    // The learner holds every inherited hold exactly as the old epoch
    // wrote it, beside the support the epoch committed for its own voter
    // before adding it.
    let joined = Connection::open(&learner_path).unwrap();
    assert_eq!(recovery_bases(&joined), vec![receipt.membership]);
    assert_eq!(inherited(&joined), planted);
    let own = &serde_json::to_value(control_state(&joined).unwrap()).unwrap()["recovery_dispatch"];
    assert_eq!(
        own[marker.epoch.to_string()]["peers"],
        serde_json::json!({ leader_identity.node_id.to_string(): leader_identity })
    );
    assert_eq!(own.as_object().unwrap().len(), 1);
    drop(joined);

    let mut options = reattach(&network, learner_identity).await;
    options.seed_peers = vec![leader_peer.clone()];
    let learner = SqliteStore::open_replicated(&learner_path, learner_marker, options)
        .await
        .unwrap();
    assert!(learner.health().await.unwrap().last_applied >= Some(through));
    leader.propose(crate::tests::edit(2)).await.unwrap();
    let through = leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(&learner, through).await;

    leader.shutdown().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(learner.local_raft_role_term().unwrap().0, "learner");
    assert!(learner
        .read(canaveral_domain::Query {
            actor: crate::tests::operator(),
            at: 10,
            kind: canaveral_domain::QueryKind::Get(Subject::Installation),
        })
        .await
        .is_err());
    learner.shutdown().await.unwrap();
}

/// Promotion in a recovery epoch certifies the learner itself, on a fresh
/// channel and under the epoch's own leadership, beside the support the
/// epoch already committed for its sole voter. The inherited capability
/// and every other inherited hold stay exactly as the old epoch wrote them.
#[tokio::test]
async fn a_recovery_epoch_certifies_a_learner_again_before_promoting_it() {
    let (candidate, _source, planted) = seeded_with_holds(|_, _| {}).await;
    let receipt = publish_to(&candidate).await.unwrap();
    let marker = receipt.marker;
    let network = MemoryNetwork::new(10, Arc::new(TokioClock));
    let leader_identity = PeerIdentity::from_marker(marker, 1);
    let leader = SqliteStore::open_replicated(
        target(&candidate),
        marker,
        ReplicationOptions::new(network.attach(leader_identity).unwrap()),
    )
    .await
    .unwrap();
    leader
        .propose(crate::tests::initialise(leader.identity()))
        .await
        .unwrap();
    let learner_marker = StoreMarker {
        node_id: Uuid::from_u128(JOINER),
        ..marker
    };
    let learner_identity = PeerIdentity::from_marker(learner_marker, 1);
    let directory = tempfile::tempdir().unwrap();
    let mut options = ReplicationOptions::new(network.attach(learner_identity).unwrap());
    options.seed_peers = vec![crate::replication::Peer {
        identity: leader_identity,
        addresses: Vec::new(),
    }];
    let learner = crate::recovery::create_learner(
        RecoveryEntry::Enabled,
        directory.path().join("store.db"),
        learner_marker,
        options,
    )
    .await
    .unwrap();
    let learner_peer = crate::replication::Peer {
        identity: learner_identity,
        addresses: Vec::new(),
    };
    let revision = leader.view().await.unwrap().committed.revision.unwrap();
    leader.add_learner(learner_peer, revision).await.unwrap();
    leader.propose(crate::tests::edit(1)).await.unwrap();
    let through = leader.health().await.unwrap().last_applied.unwrap();
    wait_applied(&learner, through).await;
    let own = |store: &SqliteStore| {
        let database = store.database.clone();
        async move {
            database
                .run(|handle| {
                    let state = control_state(&handle.connection)?;
                    Ok((
                        inherited(&handle.connection),
                        serde_json::to_value(state).unwrap()["recovery_dispatch"].clone(),
                    ))
                })
                .await
                .unwrap()
        }
    };
    let epoch = marker.epoch.to_string();
    let (holds, before) = own(&leader).await;
    assert_eq!(holds, planted);
    assert_eq!(
        before[&epoch]["peers"],
        serde_json::json!({ leader_identity.node_id.to_string(): leader_identity })
    );

    // A learner that cannot carry dispatch on a fresh channel is never
    // promoted, and nothing commits.
    let revision = leader.view().await.unwrap().committed.revision.unwrap();
    let voters = vec![BTreeSet::from([marker.node_id, learner_marker.node_id])];
    network.set_legacy_vm_peer(learner_marker.node_id, true);
    assert_eq!(
        leader.transition(voters.clone(), revision).await,
        Err(crate::replication::MembershipError::PolicyRefused)
    );
    assert_eq!(
        leader.view().await.unwrap().committed.revision,
        Some(revision)
    );
    assert_eq!(own(&leader).await, (planted.clone(), before.clone()));

    // Certified, it becomes a voter of the epoch's own capability.
    network.set_legacy_vm_peer(learner_marker.node_id, false);
    let promoted = leader.transition(voters, revision).await.unwrap();
    wait_applied(&learner, promoted.index).await;
    let (holds, after) = own(&learner).await;
    assert_eq!(holds, planted);
    assert_eq!(
        after[&epoch]["peers"],
        serde_json::json!({
            leader_identity.node_id.to_string(): leader_identity,
            learner_identity.node_id.to_string(): learner_identity,
        })
    );
    assert_eq!(after[&epoch]["first"], before[&epoch]["first"]);
    assert!(learner.vm_dispatch_enabled().await.unwrap());
    learner.shutdown().await.unwrap();
    leader.shutdown().await.unwrap();
}

#[path = "rejoin_tests.rs"]
mod rejoin;

#[cfg(unix)]
#[path = "conversion_crash_tests.rs"]
mod conversion_crash;

#[cfg(unix)]
#[path = "deployed_copy_tests.rs"]
mod deployed_copy;

#[cfg(unix)]
#[path = "peer_exchange_tests.rs"]
mod peer_exchange_race;

#[cfg(unix)]
#[path = "peer_exchange_lab_tests.rs"]
mod peer_exchange_lab;
