use super::*;
use crate::{
    database::save_raft_state,
    replication::{
        MembershipStep, MemoryNetwork, PeerIdentity, ReplicationOptions, Revision, TokioClock,
    },
    OpenOptions, SqliteStore,
};
use openraft::vote::RaftLeaderId;
use rusqlite::params;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

const CRASH_FIXTURE_PATH: &str = "CANAVERAL_TEST_SURRENDER_DB";
const CRASH_EXIT: i32 = 73;

struct Fixture {
    _directory: tempfile::TempDir,
    path: PathBuf,
    local: StoreMarker,
    applied: LogId,
    intent: Intent,
}

impl Fixture {
    async fn new(node: u128, roster: u128) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.db");
        let local = StoreMarker {
            installation_id: Uuid::from_u128(10),
            node_id: Uuid::from_u128(node),
            epoch: canaveral_domain::INITIAL_EPOCH,
        };
        let applied = position(2, 1, 4);
        let intent = Intent {
            approval_id: Uuid::from_u128(42),
            installation_id: local.installation_id,
            epoch: local.epoch,
            candidate: local.node_id,
            activation: LogPosition::from_log_id(&applied),
            voters: (1..=roster).map(Uuid::from_u128).collect(),
            fenced: (roster / 2 + 1..=roster).map(Uuid::from_u128).collect(),
        };
        let db = Database::open(
            path.clone(),
            OpenMode::Bootstrap(OpenOptions {
                installation_id: Some(local.installation_id),
                node_id: Some(local.node_id),
            }),
            true,
        )
        .unwrap();
        let membership = stored_membership(applied, vec![intent.voters.clone()]);
        db.run(move |handle| {
            let db = &handle.connection;
            db.execute("UPDATE identity SET bootstrap_pending = 0", [])
                .map_err(sql_error)?;
            save_raft_state(db, raft::APPLIED, &applied)?;
            save_raft_state(db, raft::MEMBERSHIP, &membership)
        })
        .await
        .unwrap();
        db.close().await.unwrap();
        Self {
            _directory: directory,
            path,
            local,
            applied,
            intent,
        }
    }

    fn db(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    async fn pledge(&self, intent: Intent) -> Result<Receipt, SurrenderError> {
        surrender(&self.path, self.local, intent).await
    }

    fn append(&self, entry: &Entry) {
        self.db()
            .execute(
                "INSERT INTO raft_log (position, entry) VALUES (?1, ?2)",
                params![
                    sql_index(entry.log_id.index).unwrap(),
                    encode(entry).unwrap()
                ],
            )
            .unwrap();
    }
}

fn stored_membership(id: LogId, lists: Vec<BTreeSet<Uuid>>) -> Membership {
    Membership::new(Some(id), voter_config(lists))
}

fn voter_config(lists: Vec<BTreeSet<Uuid>>) -> raft::Voters {
    let members = lists
        .iter()
        .flatten()
        .copied()
        .map(|id| (id, raft::Member::new(id)))
        .collect::<BTreeMap<_, _>>();
    raft::Voters::new(lists, members).unwrap()
}

fn position(term: u64, leader: u128, index: u64) -> LogId {
    let vote = raft::Vote::new_committed(term, Uuid::from_u128(leader));
    LogId::new(vote.leader_id().to_committed(), index)
}

#[tokio::test]
async fn local_pledge_refuses_the_other_candidate_in_both_orders() {
    for peer_first in [false, true] {
        let fixture = Fixture::new(1, 4).await;
        let mut peer = fixture.intent.clone();
        peer.candidate = Uuid::from_u128(2);
        peer.approval_id = Uuid::from_u128(43);
        let own = fixture.intent.clone();
        let (first, second) = if peer_first { (peer, own) } else { (own, peer) };
        let receipt = fixture.pledge(first.clone()).await.unwrap();
        assert_eq!(receipt.local, fixture.local);
        assert_eq!(receipt.intent, first);
        assert_eq!(
            fixture.pledge(second).await,
            Err(SurrenderError::AlreadySurrendered)
        );
    }
}

#[tokio::test]
async fn surrender_refuses_two_lost_voters_in_a_stable_three_voter_roster() {
    // Lease README, "Recovery and return": the sole survivor does not
    // intersect every write majority. Reconciling this with the architecture's
    // "Recovery by approval" awaits the owner's decision.
    let fixture = Fixture::new(1, 3).await;
    assert_eq!(
        fixture.pledge(fixture.intent.clone()).await,
        Err(SurrenderError::TwoOfThreeRefused)
    );
    assert!(!has_surrendered(&fixture.db()).unwrap());
}

#[tokio::test]
async fn surrender_refuses_ineligible_intents() {
    type Change = fn(&mut Intent);
    let cases: [(&str, u128, Change); 7] = [
        ("three of five fenced", 5, |_| {}),
        ("local fenced", 4, |intent| {
            intent.candidate = Uuid::from_u128(2);
            intent.fenced = [1, 4].map(Uuid::from_u128).into();
        }),
        ("candidate fenced", 4, |intent| {
            intent.candidate = Uuid::from_u128(3)
        }),
        ("candidate outside voters", 4, |intent| {
            intent.candidate = Uuid::from_u128(5)
        }),
        ("wrong epoch", 4, |intent| intent.epoch += 1),
        ("wrong installation", 4, |intent| {
            intent.installation_id = Uuid::from_u128(11)
        }),
        ("nil approval", 4, |intent| intent.approval_id = Uuid::nil()),
    ];
    for (name, roster, change) in cases {
        let fixture = Fixture::new(1, roster).await;
        let mut intent = fixture.intent.clone();
        change(&mut intent);
        assert_eq!(
            fixture.pledge(intent).await,
            Err(SurrenderError::InvalidCut),
            "{name}"
        );
        assert!(!has_surrendered(&fixture.db()).unwrap(), "{name}");
    }
}

#[tokio::test]
async fn surrender_refuses_unapplied_membership_control_entries() {
    let fixture = Fixture::new(1, 2).await;
    let effect: crate::replication::MembershipEffect = serde_json::from_value(serde_json::json!({
        "operation_id": Uuid::from_u128(43),
        "intent_position": fixture.intent.activation,
        "previous": Revision::from_log_id(fixture.applied),
        "step": MembershipStep::Joint,
        "domain_effect": null,
    }))
    .unwrap();
    let payloads = [
        (
            "control",
            Payload::Control(
                voter_config(vec![fixture.intent.voters.clone()]),
                effect.clone(),
            ),
        ),
        ("control proposal", Payload::ControlProposal(effect)),
    ];
    for (name, payload) in payloads {
        fixture.append(&Entry {
            log_id: position(3, 1, 5),
            payload,
        });
        assert_eq!(
            fixture.pledge(fixture.intent.clone()).await,
            Err(SurrenderError::InvalidCut),
            "{name}"
        );
        assert!(!has_surrendered(&fixture.db()).unwrap(), "{name}");
        fixture
            .db()
            .execute("DELETE FROM raft_log WHERE position = 5", [])
            .unwrap();
    }
}

#[tokio::test]
async fn surrendered_store_refuses_raft_reopen_and_replays_its_receipt() {
    // Apply the RecoveryCrash schedule to RecoveryContest's SurrenderFences:
    // lose the response, then try the old-epoch entry point with a fresh transport.
    let fixture = Fixture::new(1, 2).await;
    let owner = Database::open(
        fixture.path.clone(),
        OpenMode::Existing(fixture.local.into()),
        true,
    )
    .unwrap();
    assert_eq!(
        fixture.pledge(fixture.intent.clone()).await,
        Err(SurrenderError::Open(OpenError::InUse)),
    );
    owner.close().await.unwrap();
    let status = tokio::time::timeout(
        crate::STARTUP_TIMEOUT,
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "recovery::tests::surrender_crash_child"])
            .env(CRASH_FIXTURE_PATH, &fixture.path)
            .kill_on_drop(true)
            .status(),
    )
    .await
    .expect("surrender child did not reach its commit")
    .unwrap();
    assert_eq!(status.code(), Some(CRASH_EXIT));

    let network = MemoryNetwork::new(1, Arc::new(TokioClock));
    let options = ReplicationOptions::new(
        network
            .attach(PeerIdentity::from_marker(fixture.local, 1))
            .unwrap(),
    );
    assert_eq!(
        SqliteStore::open_replicated(&fixture.path, fixture.local, options)
            .await
            .err(),
        Some(OpenError::RecoverySurrendered),
    );
    let mut other_list = fixture.intent.clone();
    other_list.fenced.clear();
    assert_eq!(
        fixture.pledge(other_list).await,
        Err(SurrenderError::AlreadySurrendered)
    );
    let receipt = fixture.pledge(fixture.intent.clone()).await.unwrap();
    assert_eq!(receipt.local, fixture.local);
    assert_eq!(receipt.intent, fixture.intent);
    assert_eq!(
        fixture.pledge(fixture.intent.clone()).await.unwrap(),
        receipt
    );
}

#[tokio::test]
async fn surrender_crash_child() {
    let Some(path) = std::env::var_os(CRASH_FIXTURE_PATH) else {
        return;
    };
    let local = StoreMarker {
        installation_id: Uuid::from_u128(10),
        node_id: Uuid::from_u128(1),
        epoch: canaveral_domain::INITIAL_EPOCH,
    };
    let intent = Intent {
        approval_id: Uuid::from_u128(42),
        installation_id: local.installation_id,
        epoch: local.epoch,
        candidate: local.node_id,
        activation: LogPosition::from_log_id(&position(2, 1, 4)),
        voters: [1, 2].map(Uuid::from_u128).into(),
        fenced: [Uuid::from_u128(2)].into(),
    };
    let db = Database::open(path.into(), OpenMode::Recovery(local), true).unwrap();
    db.run(move |handle| -> StorageResult<()> {
        let receipt = persist(&mut handle.connection, local, intent)
            .unwrap()
            .unwrap();
        assert_eq!(receipt.local, local);
        // Leave the WAL uncheckpointed and lose the reply.
        std::process::exit(CRASH_EXIT);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn surrender_retains_the_unapplied_tail_and_refuses_a_moved_roster() {
    // RecoveryFrontierPair / AcknowledgedWriteSurvives: keep a locally
    // unapplied entry for selection even though local commit knowledge lags.
    let fixture = Fixture::new(1, 2).await;
    let tail = Entry {
        log_id: position(3, 2, 5),
        payload: Payload::Normal(raft::Prepared::local(crate::tests::edit(7))),
    };
    fixture.append(&tail);
    let mut wrong_activation = fixture.intent.clone();
    wrong_activation.activation.leader = Uuid::from_u128(2);
    assert_eq!(
        fixture.pledge(wrong_activation).await,
        Err(SurrenderError::InvalidCut)
    );
    let stable = stored_membership(fixture.applied, vec![fixture.intent.voters.clone()]);
    let joint = stored_membership(
        fixture.applied,
        vec![
            fixture.intent.voters.clone(),
            [1, 3].map(Uuid::from_u128).into(),
        ],
    );
    save_raft_state(&fixture.db(), raft::MEMBERSHIP, &joint).unwrap();
    assert_eq!(
        fixture.pledge(fixture.intent.clone()).await,
        Err(SurrenderError::InvalidCut)
    );
    save_raft_state(&fixture.db(), raft::MEMBERSHIP, &stable).unwrap();
    fixture.append(&Entry {
        log_id: position(3, 2, 6),
        payload: Payload::Membership(voter_config(vec![fixture.intent.voters.clone()])),
    });
    assert_eq!(
        fixture.pledge(fixture.intent.clone()).await,
        Err(SurrenderError::InvalidCut)
    );
    assert!(!has_surrendered(&fixture.db()).unwrap());
    fixture
        .db()
        .execute("DELETE FROM raft_log WHERE position = 6", [])
        .unwrap();
    let base = snapshot::Meta {
        last_log_id: Some(fixture.applied),
        last_membership: stable,
    };
    save_raft_state(&fixture.db(), snapshot::SNAPSHOT_META, &base).unwrap();
    let receipt = fixture.pledge(fixture.intent.clone()).await.unwrap();
    assert_eq!(receipt.last_log, LogPosition::from_log_id(&tail.log_id));
    assert_eq!(receipt.snapshot_base, Some(fixture.intent.activation));
    let stored: Vec<u8> = fixture
        .db()
        .query_row("SELECT entry FROM raft_log WHERE position = 5", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(stored, encode(&tail).unwrap());
    assert_eq!(
        raft::last_applied(&fixture.db()).unwrap(),
        Some(fixture.applied)
    );
}

#[tokio::test]
async fn schema_upgrade_preserves_existing_raft_state() {
    let fixture = Fixture::new(1, 2).await;
    {
        let db = fixture.db();
        db.execute("DROP TABLE recovery_surrender", []).unwrap();
        db.pragma_update(None, "user_version", 50).unwrap();
    }
    let db = Database::open(
        fixture.path.clone(),
        OpenMode::Existing(fixture.local.into()),
        true,
    )
    .unwrap();
    db.close().await.unwrap();
    assert_eq!(
        raft::last_applied(&fixture.db()).unwrap(),
        Some(fixture.applied)
    );
    assert!(!has_surrendered(&fixture.db()).unwrap());
    assert_eq!(
        fixture
            .pledge(fixture.intent.clone())
            .await
            .unwrap()
            .last_log,
        fixture.intent.activation
    );
    let version = fixture
        .db()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(
        crate::database::require_supported_schema(version, 50),
        Err(OpenError::NewerSchema {
            found: 51,
            supported: 50
        }),
    );
}
