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

    async fn acknowledge(&self, proof: Receipt) -> Result<Receipt, SurrenderError> {
        acknowledge(&self.path, self.local, proof.local, proof).await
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
        let candidate = Fixture::new(2, 4).await;
        let proof = candidate
            .pledge(if peer_first {
                first.clone()
            } else {
                second.clone()
            })
            .await
            .unwrap();
        let receipt = if peer_first {
            fixture.acknowledge(proof.clone()).await.unwrap()
        } else {
            fixture.pledge(first.clone()).await.unwrap()
        };
        assert_eq!(receipt.local, fixture.local);
        assert_eq!(receipt.intent, first);
        assert_eq!(
            if peer_first {
                fixture.pledge(second).await
            } else {
                fixture.acknowledge(proof).await
            },
            Err(SurrenderError::AlreadySurrendered)
        );
    }
}

#[tokio::test]
async fn surrender_refuses_two_lost_voters_in_a_stable_three_voter_roster() {
    // D119: the sole survivor does not intersect every write majority.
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
    let cases: [(&str, u128, Change); 10] = [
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
        ("local outside voters", 4, |intent| {
            intent.voters.remove(&Uuid::from_u128(1));
            intent.voters.insert(Uuid::from_u128(5));
            intent.candidate = Uuid::from_u128(2);
        }),
        ("one of three fenced", 3, |intent| {
            intent.fenced = [Uuid::from_u128(3)].into();
        }),
        ("one of four fenced", 4, |intent| {
            intent.fenced = [Uuid::from_u128(4)].into();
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
    let conversion = std::env::var("CANAVERAL_TEST_CONVERT_INTENT").ok();
    let local = StoreMarker {
        installation_id: Uuid::from_u128(10),
        node_id: Uuid::from_u128(if conversion.is_some() { 2 } else { 1 }),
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
    let intent = conversion
        .as_ref()
        .map_or(intent, |json| serde_json::from_str(json).unwrap());
    let db = Database::open(path.into(), OpenMode::Recovery(local), true).unwrap();
    db.run(move |handle| -> StorageResult<()> {
        let receipt = persist(&mut handle.connection, local, intent, conversion.is_some())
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
            found: 52,
            supported: 50
        }),
    );
}

#[tokio::test]
async fn recovery_selects_the_complete_frozen_source_by_full_log_id() {
    // RecoveryLogOrder: term and leader take precedence over index.
    for (name, left, right, winner) in [
        ("term", (3, 1, 6), (4, 1, 5), 1),
        ("leader", (3, 1, 6), (3, 2, 5), 1),
        ("index", (3, 1, 6), (3, 1, 5), 0),
        ("tie", (3, 1, 5), (3, 1, 5), 0),
    ] {
        let first = Fixture::new(1, 4).await;
        let second = Fixture::new(2, 4).await;
        for (fixture, (term, leader, last)) in [(&first, left), (&second, right)] {
            for index in 5..=last {
                fixture.append(&Entry {
                    log_id: position(term, leader, index),
                    payload: Payload::Normal(raft::Prepared::local(crate::tests::edit(7))),
                });
            }
        }
        let intent = &first.intent;
        let base = snapshot::Meta {
            last_log_id: Some(second.applied),
            last_membership: stored_membership(second.applied, vec![intent.voters.clone()]),
        };
        save_raft_state(&second.db(), snapshot::SNAPSHOT_META, &base).unwrap();
        let own = first.pledge(intent.clone()).await.unwrap();
        let peer = second.acknowledge(own.clone()).await.unwrap();
        let mut receipts = [own, peer];
        let expected = receipts[winner].clone();
        assert_eq!(
            expected.snapshot_base,
            (winner == 1).then_some(intent.activation)
        );
        assert_eq!(
            select_frozen_log(intent, &receipts),
            Ok(&expected),
            "{name}"
        );
        receipts.reverse();
        assert_eq!(
            select_frozen_log(intent, &receipts),
            Ok(&expected),
            "{name}"
        );
    }

    let pair = Fixture::new(1, 2).await;
    let receipt = pair.pledge(pair.intent.clone()).await.unwrap();
    assert_eq!(
        select_frozen_log(&pair.intent, std::slice::from_ref(&receipt)),
        Ok(&receipt)
    );
}

#[tokio::test]
async fn recovery_refuses_mismatched_or_incomplete_surrenders() {
    let candidate = Fixture::new(1, 4).await;
    let peer = Fixture::new(2, 4).await;
    let intent = &candidate.intent;
    let first = candidate.pledge(intent.clone()).await.unwrap();
    let second = peer.acknowledge(first.clone()).await.unwrap();
    assert_eq!(
        select_frozen_log(intent, std::slice::from_ref(&first)),
        Err(SurrenderError::IncompleteSurrenders)
    );
    type Change = fn(&mut Receipt);
    let cases: [(&str, Change); 7] = [
        ("intent", |r| r.intent.approval_id = Uuid::from_u128(99)),
        ("epoch", |r| r.local.epoch += 1),
        ("installation", |r| {
            r.local.installation_id = Uuid::from_u128(99)
        }),
        ("duplicate", |r| r.local.node_id = Uuid::from_u128(1)),
        ("fenced", |r| r.local.node_id = Uuid::from_u128(3)),
        ("outsider", |r| r.local.node_id = Uuid::from_u128(99)),
        ("snapshot ahead by leader ID", |r| {
            r.snapshot_base = Some(LogPosition {
                leader: Uuid::from_u128(2),
                index: 1,
                ..r.last_log
            });
        }),
    ];
    for (name, change) in cases {
        let mut mismatched = second.clone();
        change(&mut mismatched);
        assert_eq!(
            select_frozen_log(intent, &[first.clone(), mismatched]),
            Err(SurrenderError::ReceiptMismatch),
            "{name}"
        );
    }

    let mut invalid = intent.clone();
    invalid.fenced.clear();
    assert_eq!(
        select_frozen_log(&invalid, &[]),
        Err(SurrenderError::InvalidCut)
    );

    let three = Fixture::new(1, 3).await;
    assert_eq!(
        select_frozen_log(&three.intent, &[]),
        Err(SurrenderError::TwoOfThreeRefused)
    );
}

#[tokio::test]
async fn recovery_conversion_guards() {
    for case in [
        "allowed",
        "peer recorded",
        "seeded",
        "higher",
        "different manifest",
        "missing proof",
        "wrong sender",
    ] {
        let (local_id, candidate_id) = if case == "higher" { (1, 2) } else { (2, 1) };
        let local = Fixture::new(local_id, 4).await;
        let candidate = Fixture::new(candidate_id, 4).await;
        let own = local.pledge(local.intent.clone()).await.unwrap();
        if case == "allowed" {
            // A schema 51 self-pledge remains convertible after migration.
            let db = local.db();
            db.execute_batch(
                "ALTER TABLE recovery_surrender DROP COLUMN peer_receipt;
                              ALTER TABLE recovery_surrender DROP COLUMN seeded;
                              PRAGMA user_version = 51;",
            )
            .unwrap();
        }
        if case == "peer recorded" {
            let receipt = candidate.acknowledge(own.clone()).await.unwrap();
            record_receipt(&local.path, local.local, candidate.local, receipt)
                .await
                .unwrap();
        }
        if case == "seeded" {
            local
                .db()
                .execute("UPDATE recovery_surrender SET seeded = 1", [])
                .unwrap();
        }
        let mut intent = candidate.intent.clone();
        intent.approval_id = Uuid::from_u128(44);
        let mut proof = if case == "peer recorded" {
            // An authenticated but conflicting self-pledge must not unlock an
            // already collected receipt. The peer cannot emit this in the model.
            Receipt {
                local: candidate.local,
                intent,
                ..own.clone()
            }
        } else {
            candidate.pledge(intent).await.unwrap()
        };
        if case == "different manifest" {
            proof.intent.fenced = [2, 4].map(Uuid::from_u128).into();
        }
        let result = match case {
            "missing proof" => local.pledge(proof.intent.clone()).await,
            "wrong sender" => {
                acknowledge(&local.path, local.local, local.local, proof.clone()).await
            }
            _ => local.acknowledge(proof.clone()).await,
        };
        if case == "allowed" {
            let converted = result.unwrap();
            assert_eq!(
                converted,
                Receipt {
                    intent: proof.intent.clone(),
                    ..own
                }
            );
            assert_eq!(local.acknowledge(proof.clone()).await.unwrap(), converted);
            proof.intent.approval_id = Uuid::from_u128(45);
            assert_eq!(
                local.acknowledge(proof).await,
                Err(SurrenderError::AlreadySurrendered)
            );
            assert_eq!(
                local.pledge(local.intent.clone()).await,
                Err(SurrenderError::AlreadySurrendered)
            );
        } else {
            let error = if case == "wrong sender" {
                SurrenderError::ReceiptMismatch
            } else {
                SurrenderError::AlreadySurrendered
            };
            assert_eq!(result, Err(error), "{case}");
            assert_eq!(local.pledge(local.intent.clone()).await.unwrap(), own);
        }
    }
}

#[tokio::test]
async fn recovery_records_authenticated_receipts_idempotently() {
    let candidate = Fixture::new(1, 4).await;
    let peer = Fixture::new(2, 4).await;
    let own = candidate.pledge(candidate.intent.clone()).await.unwrap();
    let receipt = peer.acknowledge(own.clone()).await.unwrap();
    for (sender, received) in [
        (candidate.local, receipt.clone()),
        (
            peer.local,
            Receipt {
                intent: peer.intent.clone(),
                ..receipt.clone()
            },
        ),
    ] {
        assert_eq!(
            record_receipt(&candidate.path, candidate.local, sender, received).await,
            Err(SurrenderError::ReceiptMismatch)
        );
    }
    assert_eq!(
        collected_receipts(&candidate.path, candidate.local).await,
        Err(SurrenderError::IncompleteSurrenders)
    );
    let expected = [own, receipt.clone()];
    for _ in 0..2 {
        assert_eq!(
            record_receipt(
                &candidate.path,
                candidate.local,
                peer.local,
                receipt.clone()
            )
            .await
            .unwrap(),
            expected
        );
    }
    assert_eq!(
        collected_receipts(&candidate.path, candidate.local)
            .await
            .unwrap(),
        expected
    );
    let mut conflicting = receipt;
    conflicting.last_log.index += 1;
    assert_eq!(
        record_receipt(&candidate.path, candidate.local, peer.local, conflicting).await,
        Err(SurrenderError::ConflictingReceipt)
    );
}

#[tokio::test]
async fn recovery_replays_conversion_after_crash_before_reply() {
    let candidate = Fixture::new(1, 4).await;
    let survivor = Fixture::new(2, 4).await;
    let proof = candidate.pledge(candidate.intent.clone()).await.unwrap();
    let original = survivor.pledge(survivor.intent.clone()).await.unwrap();
    let status = tokio::time::timeout(
        crate::STARTUP_TIMEOUT,
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "recovery::tests::surrender_crash_child"])
            .env(CRASH_FIXTURE_PATH, &survivor.path)
            .env(
                "CANAVERAL_TEST_CONVERT_INTENT",
                serde_json::to_string(&proof.intent).unwrap(),
            )
            .kill_on_drop(true)
            .status(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status.code(), Some(CRASH_EXIT));
    assert_eq!(
        survivor.pledge(survivor.intent.clone()).await,
        Err(SurrenderError::AlreadySurrendered)
    );
    let converted = survivor.acknowledge(proof.clone()).await.unwrap();
    assert_eq!(
        converted,
        Receipt {
            intent: proof.intent.clone(),
            ..original
        }
    );
    assert_eq!(
        record_receipt(
            &candidate.path,
            candidate.local,
            survivor.local,
            converted.clone()
        )
        .await
        .unwrap(),
        [proof, converted]
    );
}
