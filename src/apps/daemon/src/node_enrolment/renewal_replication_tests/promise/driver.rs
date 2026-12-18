use super::*;
use crate::node_enrolment::supervisor::sessions::{
    tests::fixture, Client, Operation, Reply as SessionReply, SessionView, State,
};
use canaveral_supervisor::{
    promise::{ActivationProof, Statement},
    renewal::{LeaseDuration, Refusal, RefusalReason},
    BootClock,
};
use std::sync::atomic::AtomicUsize;
use tokio::net::UnixListener;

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

async fn exercise_driver(joint: bool, refusals: Option<(renewal::Refused, renewal::Refused)>) {
    let (boot, sent) = BootClock::open().unwrap().sample().unwrap();
    let entry = fixture(42, boot, State::Running);
    let exact = entry.exact;
    let host = SubjectId {
        installation_id: exact.key.installation,
        node_id: exact.execution.node.node_id,
        incarnation: exact.execution.node.incarnation,
    };
    let mut authorities = BTreeMap::new();
    let mut endpoints = BTreeMap::new();
    let mut peers = BTreeMap::new();
    let mut servers = Vec::new();
    for id in [Uuid::from_u128(6), Uuid::from_u128(7)] {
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
        epoch: exact.key.epoch,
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
    let roster =
        canaverald::control_renewal::renewal_roster_from_verified_checkpoint(&checkpoint).unwrap();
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
    let scan = Arc::new(AtomicUsize::new(0));
    let (done, mut completed) = tokio::sync::mpsc::unbounded_channel();
    let mut listeners = Vec::new();
    let refusals_sent = Arc::new(AtomicUsize::new(0));
    for (index, (ca, listener)) in servers.into_iter().enumerate() {
        let scan = scan.clone();
        let refusals_sent = refusals_sent.clone();
        let done = done.clone();
        let attestation = attestation.clone();
        listeners.push(tokio::spawn(async move {
            let config = rustls::ServerConfig::builder_with_provider(provider())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(
                    ca.server_key().unwrap(),
                )));
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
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
                let step = scan.load(Ordering::Acquire);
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
                    Request::PlacementV1 {
                        request: placement::Request::VmSpec { nonce, work },
                    } => match step {
                        3 => Reply::Rejected {
                            code: ErrorCode::InvalidRequest,
                        },
                        1 | 4..=7 => {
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
                        _ => Reply::Rejected {
                            code: ErrorCode::Unavailable,
                        },
                    },
                    Request::Heartbeat { attempt: None, .. } if step == 4 => {
                        Reply::RenewalRefused {
                            reason: renewal::Refused::AlreadyRecorded,
                            leader: None,
                            not_submitted: false,
                        }
                    }
                    Request::Heartbeat { .. } if step == 5 => Reply::RenewalRefused {
                        reason: renewal::Refused::NotLeader,
                        leader: None,
                        not_submitted: true,
                    },
                    Request::Heartbeat { .. } if step == 6 => continue,
                    Request::Heartbeat { attempt: None, .. } if step == 7 && refusals.is_some() => {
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
                    Request::Heartbeat { attempt: None, .. } if step == 7 => {
                        Reply::RenewalReady { term: 1 }
                    }
                    Request::Heartbeat {
                        attempt: Some(_), ..
                    } if step == 7 => {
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
                    Request::PlacementV1 {
                        request: placement::Request::VmOffers { nonce, .. },
                    } => {
                        assert_eq!(index, 0);
                        scan.fetch_add(1, Ordering::AcqRel);
                        let (checked, wait) = tokio::sync::oneshot::channel();
                        done.send(checked).unwrap();
                        wait.await.unwrap();
                        Reply::PlacementV1 {
                            reply: placement::Reply::VmOffers {
                                nonce,
                                controller: ca.node,
                                recipient: host,
                                offer: None,
                                next_after: None,
                            },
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
    let (seen, mut operations) = tokio::sync::mpsc::unbounded_channel();
    let supervisor = tokio::spawn(async move {
        loop {
            let (mut socket, _) = socket.accept().await.unwrap();
            let frame: serde_json::Value = read_frame(&mut socket, 1 << 20).await.unwrap();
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
                        if joint {
                            seen.send("observe").unwrap();
                        }
                        SessionReply::Observation(SessionView::from(&entry))
                    }
                    Operation::Record { exact: target, .. } if target == exact => {
                        seen.send("record").unwrap();
                        SessionReply::Heartbeat(Box::new(heartbeat))
                    }
                    Operation::Continue {
                        exact: target,
                        evidence,
                    } if target == exact => {
                        assert_eq!(evidence.heartbeat, heartbeat);
                        assert_eq!(evidence.attestations.len(), 2);
                        assert_eq!(evidence.replies.len(), 1);
                        seen.send("continue").unwrap();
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
            write_frame(&mut socket, &response, 1 << 20).await.unwrap();
        }
    });
    let (probe, _probes) = mesh::probe_channel();
    let uid = rustix::process::geteuid().as_raw();
    let driver = tokio::spawn(async move {
        member::vm_sessions::drive_with(member, &key, host, probe, move || {
            Client::connect(path.clone(), uid)
        })
        .await;
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        if joint {
            // Placement is unavailable in a joint configuration. A second
            // observation proves the first sweep finished without recording
            // a heartbeat for pair continuation.
            assert_eq!(operations.recv().await, Some("observe"));
            assert_eq!(operations.recv().await, Some("observe"));
            return;
        }
        let expected = [
            vec![],
            vec!["record", "continue"],
            vec!["record", "continue"],
            vec![],
            vec!["record"],
            vec!["record", "continue"],
            vec!["record", "continue"],
            if refusals.is_some() {
                vec!["record"]
            } else {
                vec!["record", "refusal"]
            },
            vec![],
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
