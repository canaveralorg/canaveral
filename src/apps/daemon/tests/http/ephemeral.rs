//! Environment's HTTP surface on a durable, replicated store.

use super::*;

/// A replicated leader under `gate`, its HTTP server, the operator's
/// session and an empty project, with the paths to renew and explain one
/// request in it.
struct ClockFixture {
    path: tempfile::TempDir,
    network: MemoryNetwork,
    leader: Arc<SqliteStore>,
    server: Server,
    operator: Auth,
    renew: String,
    explain: String,
}

impl ClockFixture {
    async fn start(gate: Arc<dyn ConsensusGate>) -> Self {
        let (path, network, leader) = replicated_leader(gate).await;
        let bootstrap =
            canaverald::initialise_durable(&leader, path.path(), "Fixture", "First", false, |_| {
                Ok(())
            })
            .await
            .unwrap();
        let leader = Arc::new(leader);
        let server = start_replicated_http(Arc::clone(&leader)).await;
        let (_, operator) =
            replicated_operator(&server, &bootstrap.setup_credential.unwrap()).await;
        let (organisation, project, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        server
            .send(
                Method::PUT,
                &format!("/organisations/{organisation}"),
                &operator,
                Some(json!({"name": "Clock fixture", "firstOwnerId": owner, "setup": null})),
                None,
            )
            .await
            .assert_status(201);
        let project_path = format!("/organisations/{organisation}/projects/{project}");
        server
            .send(
                Method::PUT,
                &project_path,
                &operator,
                Some(json!({"name": "Clock project", "firstOwnerId": owner})),
                None,
            )
            .await
            .assert_status(201);
        let request = format!("{project_path}/ephemeral-requests/{}", Uuid::new_v4());
        Self {
            path,
            network,
            leader,
            server,
            operator,
            renew: format!("{request}/renew"),
            explain: format!("{request}/placement"),
        }
    }

    /// Renew and explain under new operation IDs are both refused.
    async fn assert_refused(&self) {
        self.server
            .send(
                Method::PUT,
                &self.renew,
                &self.operator,
                Some(renewal()),
                None,
            )
            .await
            .code(ErrorCode::EphemeralClockUnavailable);
        self.server
            .send(Method::GET, &self.explain, &self.operator, None, None)
            .await
            .code(ErrorCode::EphemeralClockUnavailable);
    }

    async fn stop(self) {
        self.server.stop().await;
        Arc::into_inner(self.leader)
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}

fn renewal() -> Value {
    json!({"ttlSeconds": 900, "generation": 1})
}

/// The production relay gate opts out of durable admission, so a replicated
/// store under it never drives the ephemeral clock, even as a single voter:
/// renew and explain are refused before any work.
#[tokio::test]
async fn production_relay_gate_refuses_ephemeral_renew_and_explain() {
    use canaverald::control_membership::ControlRelayGate;

    let fixture = ClockFixture::start(Arc::new(ControlRelayGate)).await;
    assert!(!fixture.leader.ephemeral_clock_available().await.unwrap());
    fixture.assert_refused().await;
    fixture.stop().await;
}

/// A gate with durable admission lets a stable single voter drive the
/// clock. Once a second voter joins, renew and explain are refused, while a
/// renewal whose receipt committed before the membership grew still replays
/// that receipt under its operation ID.
#[tokio::test]
async fn multi_voter_membership_refuses_ephemeral_renew_and_explain_but_replays_receipts() {
    struct DurableGate;
    impl ConsensusGate for DurableGate {}

    let fixture = ClockFixture::start(Arc::new(DurableGate)).await;
    assert!(fixture.leader.ephemeral_clock_available().await.unwrap());
    // The single voter decides the renewal and commits its receipt.
    let renew_op = Uuid::new_v4();
    let decided = fixture
        .server
        .send_id(
            Method::PUT,
            &fixture.renew,
            &fixture.operator,
            Some(renewal()),
            None,
            renew_op,
        )
        .await;
    assert_ne!(
        decided.json()["code"],
        ErrorCode::EphemeralClockUnavailable.code()
    );

    // A second voter joins.
    let leader_identity = PeerIdentity::from_marker(fixture.leader.marker(), 1);
    let marker = StoreMarker {
        node_id: id(3),
        ..fixture.leader.marker()
    };
    let identity = PeerIdentity::from_marker(marker, 1);
    let mut options = ReplicationOptions::new(fixture.network.attach(identity).unwrap());
    options.gate = Arc::new(DurableGate);
    options.seed_peers = vec![Peer {
        identity: leader_identity,
        addresses: Vec::new(),
    }];
    let follower_directory = fixture.path.path().join("follower");
    std::fs::create_dir(&follower_directory).unwrap();
    let follower = SqliteStore::create_replicated_learner(
        follower_directory.join("store.db"),
        marker,
        options,
    )
    .await
    .unwrap();
    let revision = fixture
        .leader
        .view()
        .await
        .unwrap()
        .committed
        .revision
        .unwrap();
    let added = fixture
        .leader
        .add_learner(
            Peer {
                identity,
                addresses: Vec::new(),
            },
            revision,
        )
        .await
        .unwrap();
    let caught_up = async {
        while follower.health().await.unwrap().last_applied.unwrap_or(0) < added.index {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), caught_up)
        .await
        .unwrap();
    fixture
        .leader
        .transition(
            vec![[leader_identity.node_id, identity.node_id]
                .into_iter()
                .collect()],
            added,
        )
        .await
        .unwrap();
    assert!(!fixture.leader.ephemeral_clock_available().await.unwrap());

    // The committed renewal replays its receipt; new work waits.
    let replayed = fixture
        .server
        .send_id(
            Method::PUT,
            &fixture.renew,
            &fixture.operator,
            Some(renewal()),
            None,
            renew_op,
        )
        .await;
    assert_eq!(replayed.status, decided.status);
    assert_eq!(replayed.json(), decided.json());
    fixture.assert_refused().await;

    fixture.stop().await;
    follower.shutdown().await.unwrap();
}
