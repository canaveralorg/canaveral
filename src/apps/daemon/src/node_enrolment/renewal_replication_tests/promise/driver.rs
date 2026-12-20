use super::*;
use crate::node_enrolment::supervisor::sessions::{
    tests::fixture, Client, Entry, Operation, Reply as SessionReply, SessionView, State,
};
use canaveral_supervisor::{
    promise::{ActivationProof, Statement},
    renewal::{LeaseDuration, LogId, Refusal, RefusalReason, RenewalGrant},
    BootClock,
};
use std::sync::atomic::AtomicUsize;
use tokio::{
    net::UnixListener,
    sync::{mpsc, oneshot},
};

#[tokio::test]
async fn vm_driver_continues_only_when_ordinary_authority_is_unavailable() {
    exercise_driver(false, None).await;
}

#[tokio::test]
async fn vm_driver_does_not_continue_with_a_joint_roster() {
    exercise_driver(true, None).await;
}

#[tokio::test]
async fn vm_driver_preserves_membership_change_after_busy() {
    exercise_driver(
        false,
        Some((
            renewal::Refused::RenewalMembershipChanged,
            renewal::Refused::Busy,
        )),
    )
    .await;
}

#[tokio::test]
async fn vm_driver_preserves_not_admitted_after_disabled() {
    exercise_driver(
        false,
        Some((renewal::Refused::NotAdmitted, renewal::Refused::Disabled)),
    )
    .await;
}

/// The voters of one checkpoint, each with a bound control listener.
struct Controls {
    checkpoint: Checkpoint,
    servers: Vec<(Authority, TcpListener)>,
}

async fn controls(host: SubjectId, epoch: u64, voters: u128, joint: bool) -> Controls {
    let mut authorities = BTreeMap::new();
    let mut endpoints = BTreeMap::new();
    let mut peers = BTreeMap::new();
    let mut servers = Vec::new();
    for id in (6..6 + voters).map(Uuid::from_u128) {
        let subject = SubjectId {
            node_id: id,
            incarnation: 1,
            ..host
        };
        let ca = Authority::generate(subject.actor(), host.installation_id).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        authorities.insert(id, ca.certificate.clone());
        endpoints.insert(id, vec![listener.local_addr().unwrap()]);
        let identity = subject.replication_identity();
        peers.insert(
            id,
            Peer {
                identity,
                addresses: vec![],
            },
        );
        servers.push((ca, listener));
    }
    let mut voter_sets = vec![authorities.keys().copied().collect()];
    if joint {
        voter_sets.push([servers[0].0.node.node_id].into_iter().collect());
    }
    let checkpoint = Checkpoint {
        installation_id: host.installation_id,
        epoch,
        position: Position {
            term: 1,
            index: 4,
            leader: servers[0].0.node.node_id,
        },
        predecessor: None,
        voter_sets,
        authorities,
        endpoints,
        api_endpoints: Default::default(),
        peers,
        leaf_pins: Default::default(),
        final_disposition: joint.then(|| {
            [(
                servers[1].0.node.node_id,
                canaveral_store::replication::DepartingVoter::Remove,
            )]
            .into_iter()
            .collect()
        }),
        alternate_leaf_pins: Default::default(),
    };
    Controls {
        checkpoint,
        servers,
    }
}

fn subject_of(entry: &Entry) -> SubjectId {
    SubjectId {
        installation_id: entry.exact.key.installation,
        node_id: entry.exact.execution.node.node_id,
        incarnation: entry.exact.execution.node.incarnation,
    }
}

fn acceptor(ca: &Authority) -> tokio_rustls::TlsAcceptor {
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(
            ca.server_key().unwrap(),
        )));
    tokio_rustls::TlsAcceptor::from(Arc::new(config))
}

/// Renewal rounds, numbered by the supervisor's `Record` calls. Before it
/// answers a round's `Record`, the supervisor hands the test a sender and
/// waits, so the test can check everything the previous round did.
struct Rounds {
    step: Arc<AtomicUsize>,
    done: mpsc::UnboundedSender<oneshot::Sender<()>>,
}

/// A loopback supervisor holding one running session. It names each
/// renewal operation on `seen`.
fn supervisor(
    socket: UnixListener,
    entry: Entry,
    heartbeat: Heartbeat,
    seen: mpsc::UnboundedSender<&'static str>,
    rounds: Option<Rounds>,
) -> tokio::task::JoinHandle<()> {
    let exact = entry.exact;
    tokio::spawn(async move {
        let mut round = 0;
        loop {
            let (mut socket, _) = socket.accept().await.unwrap();
            // A caller that timed out while a round was held may be gone.
            let Ok(frame) = read_frame::<serde_json::Value>(&mut socket, 1 << 20).await else {
                continue;
            };
            let id = &frame["request"];
            let reply = if id.is_null() {
                SessionReply::Hello
            } else {
                match serde_json::from_value::<Operation>(frame["operation"].clone()).unwrap() {
                    Operation::List { .. } => SessionReply::Sessions {
                        sessions: vec![SessionView::from(&entry)],
                        next: None,
                    },
                    Operation::Observe { exact: target } if target == exact => {
                        SessionReply::Observation(SessionView::from(&entry))
                    }
                    Operation::Record { exact: target, .. } if target == exact => {
                        if let Some(rounds) = &rounds {
                            if round > 0 {
                                let (checked, wait) = oneshot::channel();
                                rounds.done.send(checked).unwrap();
                                wait.await.unwrap();
                            }
                            rounds.step.store(round, Ordering::Release);
                        }
                        round += 1;
                        seen.send("record").unwrap();
                        SessionReply::Heartbeat(Box::new(heartbeat))
                    }
                    Operation::Continue {
                        exact: target,
                        evidence,
                    } if target == exact => {
                        seen.send("continue").unwrap();
                        assert_eq!(evidence.heartbeat, heartbeat);
                        assert_eq!(evidence.attestations.len(), 2);
                        assert_eq!(evidence.replies.len(), 1);
                        SessionReply::Delivered
                    }
                    Operation::Deliver { exact: target, .. } if target == exact => {
                        seen.send("refusal").unwrap();
                        SessionReply::Delivered
                    }
                    _ => panic!("unexpected supervisor operation"),
                }
            };
            let response = serde_json::json!({ "version": 2, "request": id, "reply": reply });
            let _ = write_frame(&mut socket, &response, 1 << 20).await;
        }
    })
}

async fn exercise_driver(joint: bool, refusals: Option<(renewal::Refused, renewal::Refused)>) {
    let (boot, sent) = BootClock::open().unwrap().sample().unwrap();
    let entry = fixture(42, boot, State::Running);
    let host = subject_of(&entry);
    let Controls {
        checkpoint,
        servers,
    } = controls(host, entry.exact.key.epoch, 2, joint).await;
    let roster = canaverald::control_renewal::renewal_roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let mut heartbeat = entry.heartbeat;
    heartbeat.request.sent = sent;
    heartbeat.policy = roster.policy(LeaseDuration(LEASE_DURATION_NS));
    let attestation = ActivationProof {
        installation: roster.installation,
        epoch: roster.epoch,
        policy: heartbeat.policy,
        activations: vec![roster.id],
    };
    let key = key().unwrap();
    let issued = servers[0].0.issue(host, &key, 600).unwrap();
    let (addresses, _) = checkpoint.enrolment_material();
    let (control, member) = tokio::sync::watch::channel(member::MemberState::vm_pair_fixture(
        issued.clone(),
        &checkpoint,
        addresses,
    ));
    let step = Arc::new(AtomicUsize::new(0));
    let (done, mut completed) = mpsc::unbounded_channel();
    let mut listeners = Vec::new();
    let refusals_sent = Arc::new(AtomicUsize::new(0));
    for (ca, listener) in servers {
        let step = step.clone();
        let refusals_sent = refusals_sent.clone();
        let attestation = attestation.clone();
        listeners.push(tokio::spawn(async move {
            let acceptor = acceptor(&ca);
            let signing_key = key_from_base64(&ca.private_key).unwrap();
            let issuer = ca.node.node_id;
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let Ok(mut stream) = acceptor.accept(stream).await else {
                    continue;
                };
                let Ok(request) = read_frame(&mut stream, REQUEST_LIMIT).await else {
                    continue;
                };
                let step = step.load(Ordering::Acquire);
                let reply = match request {
                    Request::PromiseV1 { request } => {
                        assert!(!joint, "joint roster must not request pair promises");
                        let statement = match request {
                            crate::node_enrolment::promise::Request::Roster => {
                                Statement::Roster(attestation.clone())
                            }
                            crate::node_enrolment::promise::Request::Reserve { promise } => {
                                assert_eq!(promise.heartbeat, heartbeat);
                                Statement::Reserved(*promise)
                            }
                        };
                        let signature = signing_key
                            .sign(&Signed::signing_bytes(issuer, &statement).unwrap())
                            .unwrap();
                        Reply::PromiseV1 {
                            evidence: Signed {
                                issuer,
                                statement,
                                signature,
                            },
                        }
                    }
                    // Inventory runs on its own. Renewal no longer waits for it,
                    // so its answers cannot change what a round renews.
                    Request::PlacementV1 {
                        request: placement::Request::VmSpec { nonce, work },
                    } => {
                        let PermanentConfig::Vm(spec) =
                            canaveral_domain::testing::compute::vm_spec(std::env::consts::ARCH)
                                .workload
                        else {
                            unreachable!()
                        };
                        Reply::PlacementV1 {
                            reply: placement::Reply::VmSpec {
                                nonce,
                                controller: ca.node,
                                recipient: host,
                                work,
                                spec: Box::new(spec),
                            },
                        }
                    }
                    Request::PlacementV1 {
                        request: placement::Request::VmOffers { nonce, .. },
                    } => Reply::PlacementV1 {
                        reply: placement::Reply::VmOffers {
                            nonce,
                            controller: ca.node,
                            recipient: host,
                            offer: None,
                            next_after: None,
                        },
                    },
                    Request::Heartbeat { attempt: None, .. } if step == 2 => {
                        Reply::RenewalRefused {
                            reason: renewal::Refused::AlreadyRecorded,
                            leader: None,
                            not_submitted: false,
                        }
                    }
                    Request::Heartbeat { .. } if step == 3 => Reply::RenewalRefused {
                        reason: renewal::Refused::NotLeader,
                        leader: None,
                        not_submitted: true,
                    },
                    Request::Heartbeat { .. } if step == 4 => continue,
                    Request::Heartbeat { attempt: None, .. } if step == 5 && refusals.is_some() => {
                        let (first, second) = refusals.unwrap();
                        let reason = match refusals_sent.fetch_add(1, Ordering::AcqRel) {
                            0 => first,
                            1 => second,
                            _ => panic!("unexpected third renewal probe"),
                        };
                        Reply::RenewalRefused {
                            reason,
                            leader: None,
                            not_submitted: true,
                        }
                    }
                    Request::Heartbeat { attempt: None, .. } if step == 5 => {
                        Reply::RenewalReady { term: 1 }
                    }
                    Request::Heartbeat {
                        attempt: Some(_), ..
                    } if step == 5 => {
                        let envelope = Message::Refusal(Refusal {
                            heartbeat,
                            issuer,
                            term: 1,
                            reason: RefusalReason::NotAdmitted,
                        })
                        .encode()
                        .unwrap();
                        let signature = signing_key
                            .sign(&Message::signing_bytes(&envelope))
                            .unwrap();
                        Reply::Renewal {
                            envelope: STANDARD.encode(envelope),
                            signature: STANDARD.encode(signature),
                        }
                    }
                    _ => Reply::Rejected {
                        code: ErrorCode::Unavailable,
                    },
                };
                let _ = write_frame(&mut stream, &reply, REPLY_LIMIT).await;
            }
        }));
    }
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let path = dir.path().join("renewal.sock");
    let socket = UnixListener::bind(&path).unwrap();
    let (seen, mut operations) = mpsc::unbounded_channel();
    let supervisor = supervisor(
        socket,
        entry,
        heartbeat,
        seen,
        Some(Rounds {
            step: step.clone(),
            done,
        }),
    );
    let (probe, _probes) = mesh::probe_channel();
    let uid = rustix::process::geteuid().as_raw();
    let driver = tokio::spawn(async move {
        member::vm_sessions::drive_with(member, &key, host, probe, move || {
            Client::connect(path.clone(), uid)
        })
        .await;
    });
    // Every round offers its heartbeat to control. Only a transient failure
    // or `NotLeader` from control leads to pair continuation, and only while
    // no authoritative refusal blocks it. The first round precedes the pair
    // attestations, and a joint roster never has pair promises.
    let pair = |operations: &[&'static str]| -> Vec<&'static str> {
        operations
            .iter()
            .copied()
            .filter(|operation| !joint || *operation != "continue")
            .collect()
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        let expected = [
            pair(&["record"]),
            pair(&["record", "continue"]),
            pair(&["record"]),
            pair(&["record", "continue"]),
            pair(&["record", "continue"]),
            if refusals.is_some() {
                vec!["record"]
            } else {
                vec!["record", "refusal"]
            },
            // A blocked session keeps asking for an ordinary grant.
            vec!["record"],
        ];
        for expected in expected {
            let checked = completed.recv().await.unwrap();
            assert_eq!(
                std::iter::from_fn(|| operations.try_recv().ok()).collect::<Vec<_>>(),
                expected
            );
            checked.send(()).unwrap();
        }
    })
    .await
    .unwrap();
    if refusals.is_some() {
        assert_eq!(refusals_sent.load(Ordering::Acquire), 2);
    }
    drop(control);
    for task in listeners.into_iter().chain([supervisor, driver]) {
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    }
}

/// Proof 4 cut: the host reaches only the deposed leader of a four-voter
/// roster, so there are no pair promises. That control refuses heartbeats and
/// never answers placement, and the other voters never complete TLS. The
/// heartbeats must still reach the reachable control, round after round,
/// while inventory waits, and nothing may extend the supervisor's deadline.
#[tokio::test]
async fn vm_driver_offers_heartbeats_to_the_reachable_voter_while_placement_waits() {
    let (boot, sent) = BootClock::open().unwrap().sample().unwrap();
    let entry = fixture(42, boot, State::Running);
    let host = subject_of(&entry);
    let Controls {
        checkpoint,
        servers,
    } = controls(host, entry.exact.key.epoch, 4, false).await;
    let roster = canaverald::control_renewal::renewal_roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let mut heartbeat = entry.heartbeat;
    heartbeat.request.sent = sent;
    heartbeat.policy = roster.policy(LeaseDuration(LEASE_DURATION_NS));
    let key = key().unwrap();
    let issued = servers[0].0.issue(host, &key, 600).unwrap();
    let (addresses, _) = checkpoint.enrolment_material();
    assert_eq!(addresses.len(), 4);
    let (control, member) = tokio::sync::watch::channel(member::MemberState::vm_pair_fixture(
        issued,
        &checkpoint,
        addresses,
    ));
    let mut servers = servers.into_iter();
    let (ca, listener) = servers.next().unwrap();
    // The kernel completes TCP for these listeners but nothing answers TLS,
    // as when the network drops every later packet.
    let silent: Vec<_> = servers.collect();
    let (heartbeats, mut offered) = mpsc::unbounded_channel();
    let (placement, mut placements) = mpsc::unbounded_channel();
    let reachable = tokio::spawn(async move {
        let acceptor = acceptor(&ca);
        let mut held = Vec::new();
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let Ok(mut stream) = acceptor.accept(stream).await else {
                continue;
            };
            let Ok(request) = read_frame(&mut stream, REQUEST_LIMIT).await else {
                continue;
            };
            match request {
                Request::Heartbeat {
                    envelope,
                    attempt: None,
                } => {
                    heartbeats.send(envelope).unwrap();
                    // A deposed leader that cannot refresh trust or pass a
                    // read barrier answers with this unsigned refusal.
                    let refusal = renewal::Refused::Unavailable.reply();
                    let _ = write_frame(&mut stream, &refusal, REPLY_LIMIT).await;
                }
                Request::PlacementV1 { .. } => {
                    placement.send(()).unwrap();
                    // Keep the read open until the host abandons it.
                    held.push(stream);
                }
                _ => panic!("unexpected request at the reachable voter"),
            }
        }
    });
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let path = dir.path().join("renewal.sock");
    let socket = UnixListener::bind(&path).unwrap();
    let (seen, mut operations) = mpsc::unbounded_channel();
    let supervisor = supervisor(socket, entry, heartbeat, seen, None);
    let (probe, _probes) = mesh::probe_channel();
    let uid = rustix::process::geteuid().as_raw();
    let driver = tokio::spawn(async move {
        member::vm_sessions::drive_with(member, &key, host, probe, move || {
            Client::connect(path.clone(), uid)
        })
        .await;
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        placements.recv().await.unwrap();
        for _ in 0..3 {
            let envelope = offered.recv().await.unwrap();
            assert_eq!(
                renewal::decode_message(&envelope),
                Ok(Message::Request(heartbeat))
            );
        }
    })
    .await
    .expect("the reachable voter did not keep receiving heartbeats");
    let operations = std::iter::from_fn(|| operations.try_recv().ok()).collect::<Vec<_>>();
    assert!(operations.len() >= 3, "{operations:?}");
    assert!(
        operations.iter().all(|operation| *operation == "record"),
        "an unsigned refusal or unavailable placement extended the deadline: {operations:?}"
    );
    drop((control, silent));
    for task in [reachable, supervisor, driver] {
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    }
}

/// What the withdrawal supervisor saw, by operation and permit.
type Seen = (&'static str, u64);

/// A loopback supervisor that lists every given session as running, even
/// after a Stop, so that only the daemon's own withdrawal can end renewal.
fn listing_supervisor(
    socket: UnixListener,
    sessions: Vec<(Entry, Heartbeat)>,
    seen: mpsc::UnboundedSender<Seen>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let find = |exact| {
            sessions
                .iter()
                .find(|(entry, _)| entry.exact == exact)
                .unwrap_or_else(|| panic!("unknown execution {exact:?}"))
        };
        loop {
            let (mut socket, _) = socket.accept().await.unwrap();
            let Ok(frame) = read_frame::<serde_json::Value>(&mut socket, 1 << 20).await else {
                continue;
            };
            let id = &frame["request"];
            let reply = if id.is_null() {
                SessionReply::Hello
            } else {
                let operation =
                    serde_json::from_value::<Operation>(frame["operation"].clone()).unwrap();
                let note = |name, exact: crate::node_enrolment::supervisor::sessions::Exact| {
                    seen.send((name, exact.key.work.permit.id)).unwrap();
                };
                match operation {
                    Operation::List { after: None } => SessionReply::Sessions {
                        sessions: sessions
                            .iter()
                            .map(|(entry, _)| SessionView::from(entry))
                            .collect(),
                        next: None,
                    },
                    Operation::Observe { exact } => {
                        SessionReply::Observation(SessionView::from(&find(exact).0))
                    }
                    Operation::Record { exact, .. } => {
                        note("record", exact);
                        SessionReply::Heartbeat(Box::new(find(exact).1))
                    }
                    Operation::Deliver { exact, .. } => {
                        note("deliver", exact);
                        SessionReply::Delivered
                    }
                    Operation::Continue { exact, .. } => {
                        note("continue", exact);
                        SessionReply::Delivered
                    }
                    Operation::Stop { exact } => {
                        note("stop", exact);
                        SessionReply::Uncertain
                    }
                    _ => panic!("unexpected supervisor operation"),
                }
            };
            let response = serde_json::json!({ "version": 2, "request": id, "reply": reply });
            let _ = write_frame(&mut socket, &response, 1 << 20).await;
        }
    })
}

/// Release any held response only once the supervisor has seen Stop.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DelayedReply {
    None,
    Grant,
    Promise,
}

/// Control refuses the first execution's committed spec and serves the second.
struct Withdrawal {
    refusal: ErrorCode,
    delayed: DelayedReply,
}

async fn exercise_withdrawal(case: Withdrawal) -> Vec<Seen> {
    let (boot, sent) = BootClock::open().unwrap().sample().unwrap();
    let withdrawn = fixture(42, boot, State::Running);
    let kept = fixture(43, boot, State::Running);
    assert_ne!(withdrawn.exact.key.slot(), kept.exact.key.slot());
    let host = subject_of(&withdrawn);
    let delayed = case.delayed;
    let voters = if delayed == DelayedReply::Promise {
        2
    } else {
        1
    };
    assert_eq!(subject_of(&kept), host);
    let Controls {
        checkpoint,
        servers,
    } = controls(host, withdrawn.exact.key.epoch, voters, false).await;
    let roster = canaverald::control_renewal::renewal_roster_from_verified_checkpoint(
        &checkpoint,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    )
    .unwrap();
    let heartbeat_of = |entry: &Entry| {
        let mut heartbeat = entry.heartbeat;
        heartbeat.request.sent = sent;
        heartbeat.policy = roster.policy(LeaseDuration(LEASE_DURATION_NS));
        heartbeat
    };
    let (target, other) = (heartbeat_of(&withdrawn), heartbeat_of(&kept));
    let key = key().unwrap();
    let issued = servers[0].0.issue(host, &key, 600).unwrap();
    let (addresses, _) = checkpoint.enrolment_material();
    let (control, member) = tokio::sync::watch::channel(member::MemberState::vm_pair_fixture(
        issued,
        &checkpoint,
        addresses,
    ));
    let (attempted, attempt) = tokio::sync::watch::channel(false);
    let (stopped, stop) = tokio::sync::watch::channel(false);
    let (granted, mut grant) = tokio::sync::watch::channel(false);
    let (attempted, stopped, granted) = (Arc::new(attempted), Arc::new(stopped), Arc::new(granted));
    let attestation = ActivationProof {
        installation: roster.installation,
        epoch: roster.epoch,
        policy: target.policy,
        activations: vec![roster.id],
    };
    let in_flight = delayed != DelayedReply::None;
    let refusal = case.refusal;
    let withdrawn_work = withdrawn.exact.key.work;
    let mut listeners = Vec::new();
    for (ca, listener) in servers {
        let (attempt, stop) = (attempt.clone(), stop.clone());
        let (attempted, granted) = (attempted.clone(), granted.clone());
        let attestation = attestation.clone();
        listeners.push(tokio::spawn(async move {
            let acceptor = acceptor(&ca);
            let signing_key = Arc::new(key_from_base64(&ca.private_key).unwrap());
            let issuer = ca.node.node_id;
            let mut exchanges = tokio::task::JoinSet::new();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let acceptor = acceptor.clone();
                let signing_key = signing_key.clone();
                let (mut attempt, mut stop) = (attempt.clone(), stop.clone());
                let (attempted, granted) = (attempted.clone(), granted.clone());
                let controller = ca.node;
                let attestation = attestation.clone();
                // Answer each exchange on its own, so that a held renewal
                // attempt cannot hold back the placement read.
                exchanges.spawn(async move {
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Ok(request) = read_frame(&mut stream, REQUEST_LIMIT).await else {
                        return;
                    };
                    let reply = match request {
                        Request::PlacementV1 {
                            request: placement::Request::VmSpec { work, .. },
                        } if work == withdrawn_work => {
                            if in_flight {
                                attempt.wait_for(|begun| *begun).await.unwrap();
                            }
                            Reply::Rejected { code: refusal }
                        }
                        Request::PlacementV1 {
                            request: placement::Request::VmSpec { nonce, work },
                        } => {
                            let PermanentConfig::Vm(spec) =
                                canaveral_domain::testing::compute::vm_spec(std::env::consts::ARCH)
                                    .workload
                            else {
                                unreachable!()
                            };
                            Reply::PlacementV1 {
                                reply: placement::Reply::VmSpec {
                                    nonce,
                                    controller,
                                    recipient: host,
                                    work,
                                    spec: Box::new(spec),
                                },
                            }
                        }
                        Request::PlacementV1 {
                            request: placement::Request::VmOffers { nonce, .. },
                        } => Reply::PlacementV1 {
                            reply: placement::Reply::VmOffers {
                                nonce,
                                controller,
                                recipient: host,
                                offer: None,
                                next_after: None,
                            },
                        },
                        Request::PlacementV1 { .. } => Reply::Rejected {
                            code: ErrorCode::Unavailable,
                        },
                        Request::PromiseV1 { request } if delayed == DelayedReply::Promise => {
                            use crate::node_enrolment::promise::Request as PromiseRequest;
                            let statement = match request {
                                PromiseRequest::Roster => Statement::Roster(attestation),
                                PromiseRequest::Reserve { promise } => {
                                    Statement::Reserved(*promise)
                                }
                            };
                            let held = matches!(
                                &statement,
                                Statement::Reserved(request) if request.heartbeat == target
                            );
                            if held {
                                attempted.send_replace(true);
                                stop.wait_for(|done| *done).await.unwrap();
                            }
                            let signature = signing_key
                                .sign(&Signed::signing_bytes(issuer, &statement).unwrap())
                                .unwrap();
                            let reply = Reply::PromiseV1 {
                                evidence: Signed {
                                    issuer,
                                    statement,
                                    signature,
                                },
                            };
                            if held {
                                // Two voters race to supply the reservation. The driver
                                // may close the second connection after the first reply.
                                if write_frame(&mut stream, &reply, REPLY_LIMIT).await.is_ok() {
                                    granted.send_replace(true);
                                }
                                return;
                            }
                            reply
                        }
                        Request::Heartbeat { envelope, attempt }
                            if delayed == DelayedReply::Grant
                                && renewal::decode_message(&envelope)
                                    == Ok(Message::Request(target)) =>
                        {
                            match attempt {
                                None => Reply::RenewalReady { term: 1 },
                                Some(_) => {
                                    attempted.send_replace(true);
                                    stop.wait_for(|stopped| *stopped).await.unwrap();
                                    let envelope = Message::Grant(RenewalGrant {
                                        heartbeat: target,
                                        issuer,
                                        renewal: LogId {
                                            term: 1,
                                            index: target.policy.roster.index + 1,
                                            leader: issuer,
                                        },
                                        required_revocation: 0,
                                    })
                                    .encode()
                                    .unwrap();
                                    let signature = signing_key
                                        .sign(&Message::signing_bytes(&envelope))
                                        .unwrap();
                                    let reply = Reply::Renewal {
                                        envelope: STANDARD.encode(envelope),
                                        signature: STANDARD.encode(signature),
                                    };
                                    write_frame(&mut stream, &reply, REPLY_LIMIT).await.unwrap();
                                    granted.send_replace(true);
                                    return;
                                }
                            }
                        }
                        // Everything else meets a deposed leader's unsigned
                        // refusal, which never reaches the supervisor.
                        Request::Heartbeat { .. } => renewal::Refused::Unavailable.reply(),
                        _ => panic!("unexpected request at the reachable control"),
                    };
                    let _ = write_frame(&mut stream, &reply, REPLY_LIMIT).await;
                });
                while exchanges.try_join_next().transpose().unwrap().is_some() {}
            }
        }));
    }
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let path = dir.path().join("renewal.sock");
    let socket = UnixListener::bind(&path).unwrap();
    let (seen, mut operations) = mpsc::unbounded_channel();
    let supervisor = listing_supervisor(socket, vec![(withdrawn, target), (kept, other)], seen);
    let (probe, _probes) = mesh::probe_channel();
    let uid = rustix::process::geteuid().as_raw();
    let driver = tokio::spawn(async move {
        member::vm_sessions::drive_with(member, &key, host, probe, move || {
            Client::connect(path.clone(), uid)
        })
        .await;
    });
    let mut log = Vec::new();
    let completed = tokio::time::timeout(Duration::from_secs(60), async {
        // Up to the first Stop for the withdrawn execution.
        loop {
            let operation = operations.recv().await.unwrap();
            log.push(operation);
            if operation == ("stop", 42) {
                stopped.send_replace(true);
                break;
            }
        }
        let stop = log.len();
        if in_flight {
            grant.wait_for(|sent| *sent).await.unwrap();
        }
        // Two later Records for the kept execution, so at least one whole
        // renewal round listed both sessions as running after the Stop.
        let mut rounds = 0;
        while rounds < 2 {
            let operation = operations.recv().await.unwrap();
            log.push(operation);
            rounds += usize::from(operation == ("record", 43));
        }
        stop
    })
    .await;
    let Ok(stop) = completed else {
        panic!("the withdrawal did not complete: {log:?}");
    };
    assert!(
        log[stop..]
            .iter()
            .all(|(name, permit)| *permit != 42 || *name == "stop"),
        "a withdrawn execution was renewed after its Stop: {log:?}"
    );
    assert!(
        log.iter().all(|seen| *seen != ("stop", 43)),
        "Stop named another execution: {log:?}"
    );
    assert!(
        log.iter().all(|seen| *seen != ("deliver", 42)),
        "a reply was delivered for the withdrawn execution: {log:?}"
    );
    drop(control);
    for task in listeners.into_iter().chain([supervisor, driver]) {
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    }
    log
}

/// An authenticated control that no longer has the work stops it. The host
/// requests Stop for that exact execution and records no heartbeat for it
/// again, while its other execution keeps renewing.
#[tokio::test]
async fn vm_driver_withdraws_an_execution_control_does_not_find() {
    let log = exercise_withdrawal(Withdrawal {
        refusal: ErrorCode::NotFound,
        delayed: DelayedReply::None,
    })
    .await;
    assert!(log.contains(&("stop", 42)), "{log:?}");
}

#[tokio::test]
async fn vm_driver_withdraws_an_execution_without_report_authority() {
    let log = exercise_withdrawal(Withdrawal {
        refusal: ErrorCode::PermanentReportAuthority,
        delayed: DelayedReply::None,
    })
    .await;
    assert!(log.contains(&("stop", 42)), "{log:?}");
}

/// A grant already in flight when inventory withdraws the execution must
/// not re-arm it: the host checks withdrawal again right before Deliver.
#[tokio::test]
async fn vm_driver_drops_a_grant_that_arrives_after_withdrawal() {
    let log = exercise_withdrawal(Withdrawal {
        refusal: ErrorCode::NotFound,
        delayed: DelayedReply::Grant,
    })
    .await;
    let stop = log.iter().position(|seen| *seen == ("stop", 42)).unwrap();
    assert!(log[..stop].contains(&("record", 42)), "{log:?}");
}

/// The two-voter path gathers valid attestations and signed promises. Once
/// Stop is observed, a late reservation must not reach Continue. The second
/// execution exercises the same promise path without a withdrawal.
#[tokio::test]
async fn vm_driver_drops_a_promise_that_arrives_after_withdrawal() {
    let log = exercise_withdrawal(Withdrawal {
        refusal: ErrorCode::PermanentReportAuthority,
        delayed: DelayedReply::Promise,
    })
    .await;
    assert!(log.contains(&("record", 42)), "{log:?}");
    assert!(!log.contains(&("continue", 42)), "{log:?}");
    assert!(log.contains(&("continue", 43)), "{log:?}");
}
