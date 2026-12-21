use super::*;

#[path = "promise/driver.rs"]
mod driver;
#[cfg(feature = "native-host-fixture")]
#[path = "promise/installed.rs"]
mod installed;
#[path = "promise/loss_pin.rs"]
mod loss_pin;
use canaveral_domain::{ExecutionLossBounds, LossTimingProfile, LossTimingProvenance};
use canaveral_store::replication::{ReplacementObservation, ReplacementStep};
use canaveral_supervisor::{
    promise::{Signed, Statement, VerifiedRoster},
    Instant,
};

async fn exchange(
    endpoint: SocketAddr,
    root: &PublicControlCa,
    host: &(KeyPair, Issued, Heartbeat),
    request: crate::node_enrolment::promise::Request,
) -> Reply {
    exchange_request(
        endpoint,
        root,
        Some((&host.0, &host.1)),
        Request::PromiseV1 { request },
    )
    .await
    .unwrap()
}

async fn exchange_request(
    endpoint: SocketAddr,
    root: &PublicControlCa,
    host: Option<(&KeyPair, &Issued)>,
    request: Request,
) -> Result<Reply, Failure> {
    let mut stream = connect(&[endpoint], std::slice::from_ref(root), host).await?;
    write_frame(&mut stream, &request, REQUEST_LIMIT).await?;
    read_frame(&mut stream, REPLY_LIMIT).await
}

#[track_caller]
fn signed(reply: Reply) -> Signed {
    match reply {
        Reply::PromiseV1 { evidence } => evidence,
        Reply::Rejected { code } => panic!("promise refused: {code:?}"),
        _ => panic!("expected a versioned promise reply"),
    }
}

async fn assert_applied_trust_serves_only_promises(
    endpoint: SocketAddr,
    root: &PublicControlCa,
    host: &(KeyPair, Issued, Heartbeat),
    checkpoint: &Checkpoint,
    inventory: NodeInventory,
) {
    let nonce = Uuid::from_u128(83_101);
    let requests = [
        (
            "enrol",
            Request::Enrol {
                epoch: None,
                installation_id: checkpoint.installation_id,
                operation_id: nonce,
                node_id: nonce,
                previous_incarnation: None,
                name: "test".into(),
                inventory: inventory.clone(),
                mesh_public_key: String::new(),
                token: String::new(),
                csr: String::new(),
                proof: String::new(),
            },
        ),
        (
            "reanchor",
            Request::Reanchor {
                subject: host.1.subject,
                csr: String::new(),
                proof: String::new(),
            },
        ),
        (
            "report",
            Request::Report {
                inventory,
                renew: true,
                confirmed: Some(checkpoint.position),
            },
        ),
        (
            "checkpoint",
            Request::Checkpoint {
                anchor: checkpoint.position,
            },
        ),
        (
            "heartbeat",
            Request::Heartbeat {
                envelope: STANDARD.encode(Message::Request(host.2).encode().unwrap()),
                attempt: None,
            },
        ),
        (
            "mesh",
            Request::MeshV1 {
                request: mesh::Request {
                    nonce,
                    public_key: [1; 32],
                    endpoint,
                    publish_new_key: false,
                    previous_public: None,
                    floor: None,
                    applied: None,
                },
            },
        ),
        (
            "ingress",
            Request::IngressV1 {
                request: super::super::super::ingress::Request::Snapshot {
                    nonce,
                    observations: Default::default(),
                    challenge_ack: None,
                },
            },
        ),
        (
            "placement",
            Request::PlacementV1 {
                request: placement::Request::Poll { nonce, after: None },
            },
        ),
        ("output", Request::OutputPollV1 { retained: vec![] }),
    ];
    // Keep each batch below the per-prefix TLS handshake limit.
    for batch in requests.chunks(3) {
        futures_util::future::join_all(batch.iter().cloned().map(|(name, request)| async move {
            let client = (!matches!(name, "enrol" | "reanchor")).then_some((&host.0, &host.1));
            let reply = exchange_request(endpoint, root, client, request)
                .await
                .unwrap();
            let unavailable = if name == "heartbeat" {
                matches!(
                    reply,
                    Reply::RenewalRefused {
                        reason: renewal::Refused::Unavailable,
                        leader: None,
                        not_submitted: false,
                    }
                )
            } else {
                matches!(
                    reply,
                    Reply::Rejected {
                        code: ErrorCode::Unavailable
                    }
                )
            };
            assert!(unavailable, "{name} bypassed fresh trust");
        }))
        .await;
    }
}

async fn admit_grant(store: &SqliteStore, checkpoint: &Checkpoint, heartbeat: Heartbeat) {
    let result = store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::LeaseAdmission {
                execution_generation: heartbeat.execution.generation,
            },
        })
        .await
        .unwrap()
        .unwrap();
    let View::LeaseAdmission(Some(admission)) = result.value else {
        panic!("missing committed admission");
    };
    let roster = canaverald::control_renewal::roster_from_verified_checkpoint(
        checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let authority = store.leader_command_authority().await.unwrap();
    let command = renewal::prepare(heartbeat, &roster, admission, authority).unwrap();
    let receipt = store
        .propose_leader_command(authority, command)
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::V1(Applied::Empty));
}

fn split(network: &MemoryNetwork, voters: &[TestVoter], split: bool) {
    let a = voters[0].subject.node_id;
    let b = voters[1].subject.node_id;
    network.cut(a, b, split);
    network.cut(b, a, split);
}

async fn assert_no_replacement(store: &SqliteStore, hosts: &[(KeyPair, Issued, Heartbeat)]) {
    for (_, issued, heartbeat) in hosts {
        let step = store
            .advance_stateless_replacement(
                issued.subject.actor(),
                &mut ReplacementObservation::default(),
            )
            .await;
        assert!(matches!(
            step,
            Ok(ReplacementStep::LossNotConfirmed) | Err(StoreError::Unavailable)
        ));
        assert!(store
            .stateless_replacement_receipt(heartbeat.execution.generation)
            .await
            .unwrap()
            .is_none());
    }
}

#[tokio::test]
async fn authenticated_pair_promises_cross_a_voter_restart_heal_and_second_cut() {
    use crate::node_enrolment::promise::Request as PromiseRequest;
    let _cluster = CLUSTER.lock().await;
    let (evidence, _evidence) = capture_promise_evidence();
    let simulation = LossVoters::with_failover(true);
    let (mut voters, mut stores, network, checkpoint, operator) = fixed_voters_with_clock(
        VoterFixture::PromisePair(simulation.clone()),
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let elected_index = elected(&voters, &stores, None).await;
    let leader = &stores[elected_index];
    let hosts = enrol_renewal_hosts(
        leader,
        operator,
        &voters[0].ca,
        voters[0].directory.path(),
        &checkpoint,
        2,
    )
    .await;
    let profile = LossTimingProfile {
        version: 1,
        provenance: LossTimingProvenance::MeasuredLab,
        evidence: "two-voter promise fixture".into(),
        mesh_drain: None,
        executions: hosts
            .iter()
            .map(|(_, _, heartbeat)| {
                (
                    heartbeat.execution.generation,
                    ExecutionLossBounds {
                        slow_host_ppm: 1_000_000,
                        fast_controller_ppm: 1_000_000,
                        stop_host_ns: 1_000_000_000,
                        lost_host_ns: 0,
                        initiation_real_ns: 0,
                        controller_error_ns: 0,
                    },
                )
            })
            .collect(),
    };
    let authority = leader.leader_command_authority().await.unwrap();
    let receipt = leader
        .propose_leader_command(
            authority,
            Command::V2(CommandV2 {
                actor: Actor::Internal,
                at: 0,
                if_match: None,
                operation: Some(Operation {
                    id: Uuid::from_u128(83_100),
                    fingerprint: Fingerprint::of(b"pair promise timing"),
                }),
                mutation: Mutation::SetLossTimingProfile {
                    profile: Box::new(profile),
                },
            }),
        )
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::V1(Applied::Empty));

    // Apply each host's initial ordinary authority independently. Before
    // this commit an enrolled and admitted host still cannot get a promise.
    admit_grant(leader, &checkpoint, hosts[0].2).await;
    let applied = leader.leader_barrier().await.unwrap().through.index;
    let stores_at = |index: usize| std::slice::from_ref(stores[index].as_ref());
    for index in 0..2 {
        wait_applied(stores_at(index), applied).await;
    }
    let endpoints = [voters[0].address(), voters[1].address()];
    let roots = [
        voters[0].ca.certificate.clone(),
        voters[1].ca.certificate.clone(),
    ];
    let mut servers: Vec<_> = (0..2)
        .map(|i| Some(voters[i].serve_with(stores[i].clone(), OrdinaryRenewal::LeaseAware)))
        .collect();
    let roster = canaverald::control_renewal::renewal_roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let state =
        member::MemberState::vm_pair_fixture(hosts[0].1.clone(), &checkpoint, endpoints.to_vec());
    let (a, b) = tokio::join!(
        member::vm_sessions::promise_exchange(
            &state,
            &hosts[0].0,
            endpoints[0],
            PromiseRequest::Roster
        ),
        member::vm_sessions::promise_exchange(
            &state,
            &hosts[0].0,
            endpoints[1],
            PromiseRequest::Roster
        ),
    );
    let attestations = [
        a.expect("first pinned voter"),
        b.expect("second pinned voter"),
    ];
    let scope = VerifiedRoster::verify(&roster, hosts[0].2.policy.duration, &attestations).unwrap();
    let request = |heartbeat| scope.requests(heartbeat).unwrap().next().unwrap();
    let send = |index: usize, heartbeat| {
        exchange(
            endpoints[index],
            &roots[index],
            &hosts[index],
            PromiseRequest::Reserve {
                promise: Box::new(request(heartbeat)),
            },
        )
    };

    let mut first = hosts[0].2;
    first.request.challenge += 1;
    first.request.sent.0 += 1;
    assert!(matches!(
        send(0, first).await,
        Reply::Rejected {
            code: ErrorCode::Unavailable
        }
    ));
    split(&network, &voters, true);
    assert!(matches!(
        send(1, hosts[1].2).await,
        Reply::Rejected {
            code: ErrorCode::Unavailable
        }
    ));
    // MemoryNetwork drops the request frames without closing either session.
    // Wait out evidence of the preceding healthy quorum, then make sure the
    // unanswered probe uses its own budget and leaves time for persistence.
    tokio::time::sleep(Duration::from_millis(5250)).await;
    let started = tokio::time::Instant::now();
    // Roster attestations and refused reservations write no record.
    assert!(evidence.records().is_empty());
    let old = signed(send(0, first).await);
    let elapsed = started.elapsed();
    assert_promise_records(&evidence.records(), std::slice::from_ref(&old));
    assert!(
        elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(4),
        "dropped probe took {elapsed:?}"
    );
    assert_applied_trust_serves_only_promises(
        endpoints[0],
        &roots[0],
        &hosts[0],
        &checkpoint,
        canaverald::inventory(voters[0].directory.path(), false)
            .await
            .unwrap(),
    )
    .await;
    // A valid client certificate for a different host cannot reserve
    // against this outstanding execution.
    assert!(matches!(
        exchange(
            endpoints[0],
            &roots[0],
            &hosts[1],
            PromiseRequest::Reserve {
                promise: Box::new(request(first))
            },
        )
        .await,
        Reply::Rejected {
            code: ErrorCode::InvalidRequest
        }
    ));
    let expired = voters[0]
        .ca
        .issue_at(hosts[0].1.subject, &hosts[0].0, 60, now() - 600)
        .unwrap();
    let expired_reply = exchange_request(
        endpoints[0],
        &roots[0],
        Some((&hosts[0].0, &expired)),
        Request::PromiseV1 {
            request: PromiseRequest::Reserve {
                promise: Box::new(request(first)),
            },
        },
    )
    .await;
    assert!(!matches!(expired_reply, Ok(Reply::PromiseV1 { .. })));
    let rotated = voters[0]
        .ca
        .issue(hosts[0].1.subject, &hosts[0].0, 3600)
        .unwrap();
    // Certificate renewal with the same applied key is still the same host
    // and challenge. It provides only the original reservation.
    assert_eq!(
        signed(
            exchange_request(
                endpoints[0],
                &roots[0],
                Some((&hosts[0].0, &rotated)),
                Request::PromiseV1 {
                    request: PromiseRequest::Reserve {
                        promise: Box::new(request(first))
                    },
                },
            )
            .await
            .unwrap()
        )
        .statement,
        old.statement,
    );
    let other_key = key().unwrap();
    let unapplied = voters[0]
        .ca
        .issue(hosts[0].1.subject, &other_key, 3600)
        .unwrap();
    let wrong_key = exchange_request(
        endpoints[0],
        &roots[0],
        Some((&other_key, &unapplied)),
        Request::PromiseV1 {
            request: PromiseRequest::Reserve {
                promise: Box::new(request(first)),
            },
        },
    )
    .await;
    assert!(!matches!(wrong_key, Ok(Reply::PromiseV1 { .. })));
    // The wrong host, the expired certificate and the unapplied key wrote
    // nothing; the renewed certificate's retry signed the same promise again.
    assert_promise_records(&evidence.records(), &[old.clone(), old.clone()]);

    assert_no_replacement(&stores[0], &hosts).await;

    split(&network, &voters, false);
    let elected_index = elected(&voters, &stores, None).await;
    let leader = &stores[elected_index];
    admit_grant(leader, &checkpoint, hosts[1].2).await;
    let applied = leader.leader_barrier().await.unwrap().through.index;
    for store in &stores {
        wait_applied(std::slice::from_ref(store.as_ref()), applied).await;
    }
    assert!(
        matches!(send(0, first).await, Reply::PromiseV1 { evidence } if evidence.statement == old.statement)
    );
    let mut expected = vec![old.clone(); 3];
    assert_no_replacement(leader, &hosts).await;

    split(&network, &voters, true);
    tokio::time::sleep(Duration::from_millis(5250)).await;
    let mut rounds = [first, hosts[1].2];
    for _ in 0..4 {
        for (index, heartbeat) in rounds.iter_mut().enumerate() {
            heartbeat.request.challenge += 1;
            heartbeat.request.sent.0 += heartbeat.policy.duration.0 / 3;
            simulation.now[index].store(heartbeat.request.sent.0, Ordering::Release);
            let evidence = signed(send(index, *heartbeat).await);
            expected.push(evidence.clone());
            assert_eq!(
                scope.deadline(
                    *heartbeat,
                    heartbeat.request.origin.boot,
                    Instant(heartbeat.request.sent.0 + 1),
                    std::slice::from_ref(&evidence),
                ),
                Some(Instant(
                    heartbeat.request.sent.0 + heartbeat.policy.duration.0
                ))
            );
        }
        assert_no_replacement(&stores[0], &hosts).await;
        assert_no_replacement(&stores[1], &hosts).await;
    }
    for (index, heartbeat) in rounds.iter().enumerate() {
        assert!(
            heartbeat.request.sent.0 > hosts[index].2.request.sent.0 + heartbeat.policy.duration.0
        );
    }
    // Stop only this voter's listener and store, then retry the last
    // challenge over the same authenticated channel while still split.
    let (stop, server) = servers[0].take().unwrap();
    stop.send(()).unwrap();
    server.await.unwrap();
    let other = stores[1].clone();
    let closed = std::mem::replace(&mut stores[0], other);
    let marker = closed.marker();
    Arc::try_unwrap(closed)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    voters[0].listener = Some(TcpListener::bind(endpoints[0]).await.unwrap());
    let mut options = voters[0]
        .options(&network, &voters[0], OrdinaryRenewal::LeaseAware)
        .await;
    options.renewal_freshness = Duration::from_secs(5);
    options.gate = Arc::new(simulation.gate_with(0, OrdinaryRenewal::LeaseAware));
    // The test transport drops cut rules when an endpoint closes.
    split(&network, &voters, true);
    stores[0] = Arc::new(
        SqliteStore::open_replicated(voters[0].path(), marker, options)
            .await
            .unwrap(),
    );
    servers[0] = Some(voters[0].serve_with(stores[0].clone(), OrdinaryRenewal::LeaseAware));
    let restarted_attestation =
        signed(exchange(endpoints[0], &roots[0], &hosts[0], PromiseRequest::Roster).await);
    assert_eq!(restarted_attestation.statement, attestations[0].statement);
    let restarted = signed(send(0, rounds[0]).await);
    expected.push(restarted.clone());
    assert_promise_records(&evidence.records(), &expected);
    assert_eq!(
        scope.deadline(
            rounds[0],
            rounds[0].request.origin.boot,
            Instant(rounds[0].request.sent.0 + rounds[0].policy.duration.0),
            &[restarted]
        ),
        None
    );
    assert_no_replacement(&stores[0], &hosts).await;
    assert_fresh_challenges_cannot_starve_another_host(&stores[0], &rounds).await;
    for (stop, server) in servers.into_iter().flatten() {
        stop.send(()).unwrap();
        server.await.unwrap();
    }
    // Exercise the same transition as the installed KVM split, with real
    // reservations on both sides and one reopened voter. A final ordinary
    // renewal after the heal must be included in the leader's loss wait.
    split(&network, &voters, false);
    let writer = elected(&voters, &stores, None).await;
    let mut last = rounds[writer];
    last.request.challenge += 1;
    last.request.sent.0 += 1;
    admit_grant(&stores[writer], &checkpoint, last).await;
    let submit = loss_pin::stage_loss_pin(
        &stores,
        &simulation,
        writer,
        hosts[writer].1.subject.actor(),
    )
    .await;
    split(&network, &voters, true);
    submit.abort();
    let _ = submit.await;
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}

/// The `canaveral::vm_promise_evidence` records this test thread's voters
/// log while the guard lives, as the JSON their service journal carries.
fn capture_promise_evidence() -> (PromiseEvidence, tracing::subscriber::DefaultGuard) {
    use tracing_subscriber::{filter::filter_fn, prelude::*};
    let evidence = PromiseEvidence::default();
    let writer = evidence.clone();
    let layer = tracing_subscriber::fmt::layer()
        .json()
        .with_writer(move || writer.clone())
        .with_filter(filter_fn(|metadata| {
            metadata.target() == "canaveral::vm_promise_evidence"
        }));
    let guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    (evidence, guard)
}

#[derive(Clone, Default)]
struct PromiseEvidence(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for PromiseEvidence {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl PromiseEvidence {
    fn records(&self) -> Vec<serde_json::Value> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .map(|event| event["fields"].clone())
            .collect()
    }
}

/// One record per signed reservation, in order, naming exactly what was
/// signed and nothing secret: the field set is closed.
#[track_caller]
fn assert_promise_records(records: &[serde_json::Value], signed: &[Signed]) {
    assert_eq!(records.len(), signed.len(), "{records:?}");
    for (record, reply) in records.iter().zip(signed) {
        let Statement::Reserved(request) = reply.statement else {
            panic!("a record for a roster attestation");
        };
        let heartbeat = request.heartbeat;
        let (execution, sent) = (heartbeat.execution, heartbeat.request);
        let duration = heartbeat.policy.duration.0;
        let text = |value: &dyn ToString| serde_json::json!(value.to_string());
        let expected = serde_json::json!({
            "message": "reserved continuation promise signed",
            "event": "reserved_promise_signed",
            "issuer": text(&reply.issuer),
            "installation": text(&execution.target.installation),
            "host": text(&execution.target.host),
            "workload": text(&execution.target.workload),
            "execution": text(&execution.generation),
            "epoch": text(&execution.placement.epoch),
            "incarnation": text(&execution.placement.incarnation),
            "generation": text(&execution.placement.generation),
            "host_boot": text(&sent.origin.boot),
            "supervisor": text(&sent.origin.supervisor),
            "challenge": text(&sent.challenge),
            "sent_ns": text(&sent.sent.0),
            "duration_ns": text(&duration),
            "deadline_ns": text(&(sent.sent.0 + duration)),
            "list": request.list,
            "activation_index": text(&request.activation.index),
            "activation_term": text(&request.activation.term),
            "activation_leader": text(&request.activation.leader),
            "boot": record["boot"],
            "boot_ns": record["boot_ns"],
        });
        assert_eq!(record, &expected);
        assert!(record["boot"].as_str().unwrap().parse::<Uuid>().is_ok());
        assert!(record["boot_ns"].as_str().unwrap().parse::<u64>().is_ok());
    }
}

async fn assert_fresh_challenges_cannot_starve_another_host(
    store: &SqliteStore,
    heartbeats: &[Heartbeat; 2],
) {
    use canaveral_store::replication::{PromiseRequest, RenewalInstant};
    let scope = store.applied_promise_scopes().await.unwrap().remove(0);
    let request = |heartbeat: Heartbeat, offset| {
        let execution = renewal::execution(heartbeat);
        PromiseRequest {
            target: execution.node.into(),
            execution: Some(execution),
            scope: scope.clone(),
            challenge: Uuid::from_u128(u128::from(heartbeat.request.challenge + offset)),
            sent: RenewalInstant {
                origin: execution.boot_origin,
                elapsed_nanos: heartbeat.request.sent.0 + offset,
            },
            duration_nanos: heartbeat.policy.duration.0,
        }
    };
    // Exercise the same writer path as the channel, at a frozen voter
    // clock, without waiting for several hundred network timeouts.
    for offset in 1..=513 {
        let attempt = request(heartbeats[0], offset);
        assert!(
            store.reserve_promise(attempt).await.unwrap().is_some(),
            "stream filled the journal at {offset}"
        );
    }
    let peer = request(heartbeats[1], 1);
    assert_eq!(
        store.reserve_promise(peer.clone()).await.unwrap(),
        Some(peer)
    );
}

#[test]
fn promise_wire_is_versioned_and_never_uses_ordinary_renewal() {
    let known = br#"{"type":"promise_v1","request":{"kind":"roster"}}"#;
    let next = br#"{"type":"promise_v2","request":{"kind":"roster"}}"#;
    assert!(matches!(
        serde_json::from_slice::<Request>(known),
        Ok(Request::PromiseV1 { .. })
    ));
    assert!(serde_json::from_slice::<Request>(next).is_err());
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum PreviousRequest {
        Heartbeat {},
    }
    assert!(serde_json::from_slice::<PreviousRequest>(known).is_err());
}
