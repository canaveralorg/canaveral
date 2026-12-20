use super::*;

mod maintenance;
mod rehearsal;

#[test]
fn an_exited_qemu_with_a_process_in_the_scope_remains_uncertain() {
    assert_eq!(terminal_state(true, false, true, || true), None);
    assert_eq!(terminal_state(true, true, true, || false), None);
    assert_eq!(
        terminal_state(true, true, false, || panic!(
            "a launch may still be in flight"
        )),
        None
    );
    assert_eq!(
        terminal_state(true, true, true, || true),
        Some(State::Stopped)
    );
}

#[tokio::test]
async fn worker_negotiates_and_lists_with_a_malformed_manifest() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let journal = Journal::recover(&root.path().join("sessions"), FencedSlice::fixture()).unwrap();
    private_file::write_durable(&root.path().join("placement.json"), b"{malformed", false).unwrap();
    let worker = Worker::spawn(root.path(), journal).unwrap();
    let status_path = root.path().join("placement-status.json");
    let status: serde_json::Value =
        serde_json::from_slice(&fs::read(&status_path).unwrap()).unwrap();
    assert_eq!(
        status,
        serde_json::json!({"host": null, "image_pins": 0, "roster_loaded": false})
    );
    assert_eq!(
        fs::metadata(status_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let (mut client, server) = UnixStream::pair().unwrap();
    let uid = client.peer_cred().unwrap().uid();
    let send = async {
        let request = Uuid::new_v4();
        let frame = Frame::V2(Box::new(Versioned {
            version: VERSION,
            request,
            operation: Operation::List { after: None },
        }));
        write_frame(&mut client, &frame, FRAME_LIMIT).await.unwrap();
        let reply: Response = crate::node_enrolment::read_frame(&mut client, FRAME_LIMIT)
            .await
            .unwrap();
        assert_eq!(reply.request, Some(request));
        assert!(
            matches!(reply.reply, Reply::Sessions { sessions, next: None } if sessions.is_empty())
        );
    };
    let (answer, ()) = tokio::join!(worker.answer(server, uid), send);
    answer.unwrap();
}

#[test]
fn start_requires_the_pinned_roster_signature_exact_challenge_and_new_watermark() {
    use canaveral_domain::LeasePosition;
    use canaveral_supervisor::renewal::{LeaseDuration, LogId, RenewalGrant};
    use ring::{
        rand::SystemRandom,
        signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING},
    };
    let entry = super::super::tests::fixture(8, Uuid::new_v4(), State::Prepared);
    let exact = entry.exact;
    let mut heartbeat = entry.heartbeat;
    let position = heartbeat.policy.roster;
    let rng = SystemRandom::new();
    let keys = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let key =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, keys.as_ref(), &rng).unwrap();
    let roster = Roster {
        id: position,
        installation: exact.key.installation,
        epoch: exact.key.epoch,
        voter_sets: vec![[position.leader].into()],
        keys: [(position.leader, key.public_key().as_ref().to_vec())].into(),
    };
    heartbeat.policy = roster.policy(LeaseDuration(LEASE_DURATION_NS));
    let admission = LeaseAdmission {
        execution: exact.execution,
        binding: LeaseBinding::Vm,
        permit_id: exact.key.work.permit.id,
        admission: LeasePosition {
            term: position.term,
            index: 10,
            leader: position.leader,
        },
        required_revocation: 9,
        roster: LeasePosition {
            term: position.term,
            index: position.index,
            leader: position.leader,
        },
        voter_keys_digest: heartbeat.policy.voter_keys_digest,
    };
    let sign = |heartbeat: Heartbeat, required_revocation: u64| {
        let envelope = Message::Grant(RenewalGrant {
            heartbeat,
            required_revocation,
            issuer: position.leader,
            renewal: LogId {
                index: 11,
                ..position
            },
        })
        .encode()
        .unwrap();
        let signature = key
            .sign(&rng, &Message::signing_bytes(&envelope))
            .unwrap()
            .as_ref()
            .to_vec();
        SignedRenewal {
            envelope,
            signature,
        }
    };
    let accepted = sign(heartbeat, 9);
    assert!(initial_grant(exact, admission, heartbeat, &accepted, &roster).is_some());
    let mut forged = sign(heartbeat, 9);
    forged.signature[7] ^= 1;
    assert!(initial_grant(exact, admission, heartbeat, &forged, &roster).is_none());
    let mut old = heartbeat;
    old.request.challenge -= 1;
    assert!(initial_grant(exact, admission, heartbeat, &sign(old, 9), &roster).is_none());
    let zero = LeaseAdmission {
        required_revocation: 0,
        ..admission
    };
    assert!(initial_grant(exact, zero, heartbeat, &sign(heartbeat, 0), &roster).is_none());
}

struct Lifecycle {
    root: tempfile::TempDir,
    live: Live,
    spec: VmSpec,
    key: Key,
    signer: rcgen::KeyPair,
    clock_reads: Arc<std::sync::atomic::AtomicU64>,
    scope: Arc<std::sync::atomic::AtomicUsize>,
    probed_scope: Arc<std::sync::atomic::AtomicUsize>,
}

impl Lifecycle {
    fn new() -> Self {
        Self::with_peer(None, None)
    }

    fn with_peer(
        peer: Option<(Uuid, &rcgen::KeyPair)>,
        driver: Option<canaverald::compute::protected::session_device::MemoryDriver>,
    ) -> Self {
        Self::with_key(peer, driver, None)
    }

    /// `key` replaces the fixture's work, for a session whose placement a
    /// real store holds.
    fn with_key(
        peer: Option<(Uuid, &rcgen::KeyPair)>,
        driver: Option<canaverald::compute::protected::session_device::MemoryDriver>,
        key: Option<Key>,
    ) -> Self {
        Self::with_options(peer, driver, key, None)
    }

    /// With a rehearsal, the run's clock is the driver's own clock on the
    /// fixture boot, as both are CLOCK_BOOTTIME in an installed supervisor.
    /// It reads as missing while the rehearsal's flag is set.
    fn with_options(
        peer: Option<(Uuid, &rcgen::KeyPair)>,
        driver: Option<canaverald::compute::protected::session_device::MemoryDriver>,
        key: Option<Key>,
        rehearsal: Option<(sleep_rehearsal::Guard, Arc<std::sync::atomic::AtomicBool>)>,
    ) -> Self {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use canaveral_domain::PublicControlCa;
        use std::{os::unix::fs::PermissionsExt, sync::atomic::Ordering};
        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        let boot = Uuid::new_v4();
        let fixture = super::super::tests::fixture(6, boot, State::Prepared);
        let key = key.unwrap_or(fixture.exact.key);
        let leader = Uuid::new_v4();
        let signer = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let ca = |key| {
            let mut cert = rcgen::CertificateParams::default();
            cert.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
            let certificate = cert.self_signed(key).unwrap();
            PublicControlCa::from_base64(&STANDARD.encode(certificate.der())).unwrap()
        };
        let mut authorities = BTreeMap::from([(leader, ca(&signer))]);
        if let Some((id, key)) = peer {
            authorities.insert(id, ca(key));
        }
        let mesh_key = Uuid::new_v4();
        let checkpoint = Checkpoint {
            installation_id: key.installation,
            epoch: key.epoch,
            position: canaverald::control_proof::Position {
                term: 1,
                index: 4,
                leader,
            },
            predecessor: None,
            voter_sets: vec![authorities.keys().copied().collect()],
            authorities,
            endpoints: Default::default(),
            api_endpoints: Default::default(),
            peers: Default::default(),
            leaf_pins: Default::default(),
            final_disposition: None,
            alternate_leaf_pins: Default::default(),
        };
        let mut spec = fixture.spec;
        spec.architecture = std::env::consts::ARCH.into();
        spec.resources.cpu_millicores = 1000;
        spec.resources.memory_bytes = 128 << 20;
        spec.boot = VmBoot::Linux {
            image: canaveral_domain::ImageRef { id: mesh_key },
        };
        let Collection::Permanent { project, .. } = key.work.object.collection else {
            unreachable!()
        };
        let file = |name: &str| {
            let path = root.path().join(name);
            fs::write(&path, name).unwrap();
            serde_json::json!({ "path": path, "digest": ring::digest::digest(&ring::digest::SHA256, name.as_bytes()).as_ref() })
        };
        let manifest = serde_json::json!({
            "checkpoint": checkpoint,
            "host": key.work.node(),
            "images": [{
                "project": project, "id": mesh_key,
                "media": {"architecture": spec.architecture, "disk": file("disk"),
                    "kernel": file("kernel"), "initrd": file("initrd"), "command_line": "console=ttyS0"}
            }]
        });
        private_file::write_durable(
            &root.path().join("placement.json"),
            &serde_json::to_vec(&manifest).unwrap(),
            false,
        )
        .unwrap();
        let journal =
            Journal::recover(&root.path().join("sessions"), FencedSlice::fixture()).unwrap();
        let mut live = Live::open(root.path(), journal).unwrap();
        let clock_reads = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let reads = clock_reads.clone();
        let scope = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probed_scope = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
        let scope_state = scope.clone();
        let probed = probed_scope.clone();
        let missing = root.path().join("missing.scope");
        live.scope_empty = Arc::new(move |_| {
            let mode = scope_state.load(Ordering::Acquire);
            probed.store(mode, Ordering::Release);
            match mode {
                0 => Ok(false),
                1 => Err(io::ErrorKind::PermissionDenied.into()),
                _ => crate::node_enrolment::supervisor::populated(&missing).map(|p| !p),
            }
        });
        live.new_run = Box::new(move |key, generation, spec, trust, root, scope_empty| {
            let reads = reads.clone();
            let driver = driver.clone();
            let (clock, guard): (SampleClock, _) = match (&rehearsal, &driver) {
                (Some((guard, missing)), Some(driver)) => {
                    use canaverald::compute::protected::session_device::Driver as _;
                    let (driver, missing) = (driver.clone(), missing.clone());
                    let clock = Arc::new(move || {
                        if missing.load(Ordering::Acquire) {
                            return None;
                        }
                        let now = driver.continuous_now().ok()?.elapsed().as_nanos();
                        Some((boot, Instant(u64::try_from(now).ok()?)))
                    });
                    (clock, Some(guard.clone()))
                }
                _ => (
                    Arc::new(move || Some((boot, Instant(reads.fetch_add(1, Ordering::AcqRel))))),
                    None,
                ),
            };
            spawn_run(
                key,
                generation,
                spec,
                trust,
                root,
                LaunchRuntime {
                    clock,
                    scope_empty,
                    rehearsal: guard,
                },
                |root, applied, spec, trust| {
                    Device::prepare_with(
                        root,
                        applied,
                        spec,
                        trust,
                        driver.map_or_else(
                            || {
                                canaverald::compute::protected::session_device::MemoryDriver::new(
                                    key.installation,
                                )
                            },
                            |driver| driver.for_installation(key.installation),
                        ),
                    )
                },
            )
        });
        Self {
            root,
            live,
            spec,
            key,
            signer,
            clock_reads,
            scope,
            probed_scope,
        }
    }

    fn wait_scope_probe(&self, mode: usize) {
        use std::sync::atomic::Ordering;
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while self.probed_scope.load(Ordering::Acquire) != mode {
            assert!(
                std::time::Instant::now() < until,
                "scope {mode} was never probed"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn prepare(&mut self, generation: Option<Uuid>) -> (Exact, Heartbeat) {
        let reply = self
            .live
            .apply(Operation::Prepare {
                key: self.key,
                spec: self.spec.clone(),
                replacement: generation,
            })
            .unwrap();
        let Reply::Prepared {
            session,
            heartbeat: Some(heartbeat),
            ..
        } = reply
        else {
            panic!("expected prepared heartbeat: {reply:?}");
        };
        (session.exact, *heartbeat)
    }

    fn start(
        &self,
        exact: Exact,
        heartbeat: Heartbeat,
        required: u64,
        open_until: u64,
    ) -> Operation {
        use canaveral_domain::LeasePosition;
        use canaveral_supervisor::renewal::{LogId, RenewalGrant};
        use rcgen::SigningKey;
        let log = heartbeat.policy.roster;
        let pos = |index| LeasePosition {
            index,
            term: log.term,
            leader: log.leader,
        };
        let envelope = Message::Grant(RenewalGrant {
            heartbeat,
            required_revocation: required,
            issuer: log.leader,
            renewal: LogId {
                index: log.index + 2,
                ..log
            },
        })
        .encode()
        .unwrap();
        let signature = self
            .signer
            .sign(&Message::signing_bytes(&envelope))
            .unwrap();
        Operation::Start {
            exact,
            launch: vm_launch_digest(&self.spec),
            admission: Box::new(LeaseAdmission {
                execution: exact.execution,
                binding: LeaseBinding::Vm,
                permit_id: exact.key.work.permit.id,
                admission: pos(log.index + 1),
                required_revocation: required,
                roster: pos(log.index),
                voter_keys_digest: heartbeat.policy.voter_keys_digest,
            }),
            mesh: MeshReadBack {
                installation: exact.key.installation,
                epoch: exact.key.epoch,
                host: exact.execution.node,
                challenge: heartbeat.request,
                boot: heartbeat.request.origin.boot,
                sampled: heartbeat.request.sent,
                open_until: Instant(open_until),
                gate_open: true,
                replicated: true,
                revision: required,
            },
            signed: SignedRenewal {
                envelope,
                signature,
            },
        }
    }

    fn observe_until(&mut self, exact: Exact, desired: State) {
        let until = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let reply = self.live.apply(Operation::Observe { exact }).unwrap();
            let state = match reply {
                Reply::Observation(session) | Reply::Live { session, .. } => session.state,
                _ => panic!("missing observation: {reply:?}"),
            };
            if state == desired {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "observed {reply:?}, wanted {desired:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn retirement(exact: Exact) -> Operation {
        Operation::Retire {
            exact,
            evidence: Box::new(Retirement::Terminal {
                execution: exact.execution,
                permit: exact.key.work.permit.id,
                position: canaveral_domain::LeasePosition {
                    term: 1,
                    index: 30,
                    leader: Uuid::from_u128(31),
                },
            }),
        }
    }
}

#[test]
fn live_session_requires_durable_dispatch_and_scope_proof_before_retiring() {
    use std::sync::atomic::Ordering;

    let mut trial = Lifecycle::new();
    let (exact, heartbeat) = trial.prepare(None);
    let permit_dir = directories::prepare(&trial.live.directory, exact.key.slot()).unwrap();
    let journal_file = Journal::path(&trial.live.journal.root, exact.key.slot());
    let saved = fs::read(&journal_file).unwrap();
    fs::remove_file(&journal_file).unwrap();
    fs::create_dir(&journal_file).unwrap();
    let start = trial.start(exact, heartbeat, 5, 1_000);
    assert!(matches!(trial.live.apply(start), Err(Failure::Network)));
    trial.observe_until(exact, State::Prepared);

    fs::remove_dir(&journal_file).unwrap();
    private_file::write_durable(&journal_file, &saved, false).unwrap();
    let start = trial.start(exact, heartbeat, 5, 1_000);
    trial.live.apply(start).unwrap();
    trial.observe_until(exact, State::Running);
    assert!(matches!(
        trial.live.apply(Lifecycle::retirement(exact)),
        Ok(Reply::Uncertain)
    ));
    assert!(permit_dir.is_dir());

    let stop = trial.live.apply(Operation::Stop { exact }).unwrap();
    assert!(matches!(stop, Reply::Uncertain));
    trial.observe_until(exact, State::Uncertain);
    assert!(matches!(
        trial.live.apply(Lifecycle::retirement(exact)),
        Ok(Reply::Uncertain)
    ));
    assert!(permit_dir.is_dir());

    trial.scope.store(1, Ordering::Release);
    trial.wait_scope_probe(1);
    // Stop waits for the actor to process the scope sample or exit.
    assert!(matches!(
        trial.live.apply(Operation::Stop { exact }),
        Ok(Reply::Uncertain)
    ));
    assert!(matches!(
        trial.live.apply(Lifecycle::retirement(exact)),
        Ok(Reply::Uncertain)
    ));
    assert!(permit_dir.is_dir());

    let saved = fs::read(&journal_file).unwrap();
    fs::remove_file(&journal_file).unwrap();
    fs::create_dir(&journal_file).unwrap();
    trial.scope.store(2, Ordering::Release);
    trial.wait_scope_probe(2);
    assert!(matches!(
        trial.live.apply(Operation::Stop { exact }),
        Ok(Reply::Uncertain)
    ));
    fs::remove_dir(&journal_file).unwrap();
    private_file::write_durable(&journal_file, &saved, false).unwrap();
    trial.observe_until(exact, State::Stopped);
    assert!(
        matches!(trial.live.apply(Operation::Stop { exact }), Ok(Reply::Observation(SessionView {
        exact: observed, stop_evidence: Some(StopEvidence::ExitConfirmed), ..
    })) if observed == exact)
    );

    // Simulate power loss after the retirement receipt was journaled, before
    // the private directory could be removed.
    let Operation::Retire { evidence, .. } = Lifecycle::retirement(exact) else {
        unreachable!()
    };
    assert!(matches!(
        trial.live.journal.retire(exact, &evidence),
        Ok(Reply::Retired(_))
    ));
    assert!(permit_dir.is_dir());
    let tombstone = fs::read(&journal_file).unwrap();
    assert!(tombstone.len() < 256);
    assert!(serde_json::from_slice::<RetiredEntry>(&tombstone)
        .unwrap()
        .matches(exact));
    drop(trial.live);
    let journal =
        Journal::recover(&trial.root.path().join("sessions"), FencedSlice::fixture()).unwrap();
    let mut recovered = Live::open(trial.root.path(), journal).unwrap();
    assert!(!permit_dir.exists());
    assert!(matches!(
        recovered.apply(Lifecycle::retirement(exact)),
        Ok(Reply::Retired(_))
    ));
    assert!(matches!(
        recovered.apply(Operation::Prepare {
            key: trial.key,
            spec: trial.spec,
            replacement: None,
        }),
        Ok(Reply::Refused(Refusal::Conflict))
    ));
}

#[test]
fn live_refuses_execution_conflicts_and_rechecks_mesh_in_the_run_loop() {
    use std::sync::atomic::Ordering;

    let mut trial = Lifecycle::new();
    let generation = Uuid::new_v4();
    let (exact, heartbeat) = trial.prepare(Some(generation));
    assert!(matches!(
        trial.live.apply(Operation::Prepare {
            key: trial.key,
            spec: trial.spec.clone(),
            replacement: Some(Uuid::new_v4()),
        }),
        Ok(Reply::Refused(Refusal::Conflict))
    ));
    let mut other = trial.key;
    other.work.permit.id += 1;
    assert!(matches!(
        trial.live.apply(Operation::Prepare {
            key: other,
            spec: trial.spec.clone(),
            replacement: Some(generation),
        }),
        Ok(Reply::Refused(Refusal::Conflict))
    ));

    let request = trial.start(exact, heartbeat, 6, 1_000);
    assert!(matches!(
        trial.live.apply(request),
        Ok(Reply::Refused(Refusal::InvalidGrant))
    ));
    // Live's first check sees the last valid nanosecond. The run loop reads
    // the same clock at the deadline, so it must decline to start.
    let end = trial.clock_reads.load(Ordering::Acquire) + 1;
    trial.scope.store(2, Ordering::Release);
    let request = trial.start(exact, heartbeat, 5, end);
    trial.live.apply(request).unwrap();
    trial.observe_until(exact, State::NeverStarted);
}

#[test]
fn new_prepares_use_the_verified_roster_after_rotation_and_restart() {
    use rcgen::SigningKey;

    let mut trial = Lifecycle::new();
    let anchor = trial.live.manifest.as_ref().unwrap().checkpoint.clone();
    let mut checkpoint = anchor.clone();
    checkpoint.position.index += 1;
    checkpoint.predecessor = Some(anchor.id().unwrap());
    // This is the committed checkpoint encoding consumed by Proof::verify.
    let mut statement = b"canaveral/committed-control-checkpoint/1\0".to_vec();
    serde_json::to_writer(&mut statement, &checkpoint).unwrap();
    let signatures = [(
        checkpoint.position.leader,
        trial.signer.sign(&statement).unwrap(),
    )]
    .into();
    let handoff = RosterHandoff {
        anchor,
        steps: vec![canaverald::control_proof::Proof {
            checkpoint: checkpoint.clone(),
            signatures,
        }],
    };
    assert!(matches!(
        trial.live.apply(Operation::Activate {
            exact: None,
            handoff: Box::new(handoff)
        }),
        Ok(Reply::Activated)
    ));
    let (_, heartbeat) = trial.prepare(None);
    assert_eq!(heartbeat.policy.roster.index, checkpoint.position.index);

    drop(trial.live);
    let journal =
        Journal::recover(&trial.root.path().join("sessions"), FencedSlice::fixture()).unwrap();
    let recovered = Live::open(trial.root.path(), journal).unwrap();
    assert_eq!(
        recovered.trust.unwrap().configuration().roster.id.index,
        checkpoint.position.index
    );
}

#[cfg(target_os = "linux")]
#[test]
fn export_systemd_startup_fixture() {
    let Some(directory) = std::env::var_os("CANAVERAL_CI_SUPERVISOR_FIXTURE") else {
        return;
    };
    let directory = PathBuf::from(directory);
    let entry = super::super::tests::fixture(6, Uuid::from_u128(6_221), State::Running);
    Journal::save(
        &Journal::path(&directory, entry.exact.key.slot()),
        &entry,
        false,
    )
    .unwrap();
    fs::write(
        directory.join("generation"),
        entry.exact.execution.execution_generation.to_string(),
    )
    .unwrap();
    fs::write(
        directory.join("canaveral-supervisor.service"),
        canaveral_install::testing::supervisor_definition(),
    )
    .unwrap();
}

#[test]
fn live_session_applies_only_a_verified_promise_for_an_outstanding_heartbeat() {
    use canaveral_supervisor::promise::{ActivationProof, Request, Signed, Statement};
    use canaverald::compute::protected::session_device::MemoryDriver;
    use rcgen::SigningKey;
    use std::sync::atomic::Ordering;

    let peer = Uuid::new_v4();
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let driver = MemoryDriver::new(Uuid::nil());
    let mut trial = Lifecycle::with_peer(Some((peer, &key)), Some(driver.clone()));
    let (exact, first) = trial.prepare(None);
    let start = trial.start(exact, first, 5, 1_000);
    trial.live.apply(start).unwrap();
    trial.observe_until(exact, State::Running);
    let deadline = |trial: &mut Lifecycle| {
        let Reply::Live {
            deadline: Some(deadline),
            ..
        } = trial.live.apply(Operation::Observe { exact }).unwrap()
        else {
            panic!("expected a live deadline");
        };
        deadline
    };
    let old = deadline(&mut trial);
    driver.advance(Duration::from_secs(1));
    let Reply::Heartbeat(heartbeat) = trial
        .live
        .apply(Operation::Record { exact, retry: None })
        .unwrap()
    else {
        panic!("expected an outstanding heartbeat");
    };
    let heartbeat = *heartbeat;
    let activation = heartbeat.policy.roster;
    let sign = |issuer, key: &rcgen::KeyPair, statement| Signed {
        issuer,
        signature: key
            .sign(&Signed::signing_bytes(issuer, &statement).unwrap())
            .unwrap(),
        statement,
    };
    let statement = Statement::Roster(ActivationProof {
        installation: exact.key.installation,
        epoch: exact.key.epoch,
        policy: heartbeat.policy,
        activations: vec![activation],
    });
    let attestations = vec![
        sign(activation.leader, &trial.signer, statement.clone()),
        sign(peer, &key, statement),
    ];
    let deliver = |trial: &mut Lifecycle, heartbeat: Heartbeat, attestations: Vec<Signed>| {
        let reply = sign(
            peer,
            &key,
            Statement::Reserved(Request {
                heartbeat,
                list: 0,
                activation,
            }),
        );
        trial
            .live
            .apply(Operation::Continue {
                exact,
                evidence: Box::new(ContinuationEvidence {
                    heartbeat,
                    attestations,
                    replies: vec![reply],
                }),
            })
            .unwrap()
    };
    assert!(matches!(
        deliver(&mut trial, heartbeat, attestations[..1].to_vec()),
        Reply::Refused(Refusal::InvalidGrant)
    ));
    let mut other = heartbeat;
    other.request.challenge += 1;
    assert!(matches!(
        deliver(&mut trial, other, attestations.clone()),
        Reply::Refused(Refusal::InvalidGrant)
    ));
    assert_eq!(deadline(&mut trial), old);
    assert!(matches!(
        deliver(&mut trial, heartbeat, attestations.clone()),
        Reply::Delivered
    ));
    let until = std::time::Instant::now() + Duration::from_secs(2);
    let extended = loop {
        let observed = deadline(&mut trial);
        if observed.due > old.due {
            break observed;
        }
        assert!(
            std::time::Instant::now() < until,
            "promise deadline never reached the live arm"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(extended.sent, heartbeat.request.sent);
    driver.advance(Duration::from_nanos(
        old.due.0 - heartbeat.request.sent.0 + 1,
    ));
    trial.observe_until(exact, State::Running);
    assert_eq!(deadline(&mut trial), extended);

    driver.advance(Duration::from_nanos(extended.due.0 - old.due.0));
    trial.scope.store(2, Ordering::Release);
    trial.observe_until(exact, State::Stopped);
    assert!(!matches!(
        deliver(&mut trial, heartbeat, attestations),
        Reply::Delivered
    ));
}

#[test]
fn continuation_evidence_names_verified_issuers_only_once_installed() {
    use canaveral_supervisor::promise::{ActivationProof, Request, Signed, Statement};
    use canaverald::compute::protected::session_device::MemoryDriver;
    use rcgen::SigningKey;

    let log = tempfile::NamedTempFile::new().unwrap();
    let writer = log.reopen().unwrap();
    let continuations = || -> Vec<serde_json::Value> {
        placement_records(log.path())
            .into_iter()
            .filter(|record| record["event"] == "continuation")
            .collect()
    };
    let (exact, heartbeat, installed, peer) =
        tracing::subscriber::with_default(crate::supervisor_logger(writer), || {
            let peer = Uuid::new_v4();
            let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
            let driver = MemoryDriver::new(Uuid::nil());
            let mut trial = Lifecycle::with_peer(Some((peer, &key)), Some(driver.clone()));
            let (exact, first) = trial.prepare(None);
            let start = trial.start(exact, first, 5, 1_000);
            trial.live.apply(start).unwrap();
            trial.observe_until(exact, State::Running);
            let deadline = |trial: &mut Lifecycle| {
                let Reply::Live {
                    deadline: Some(deadline),
                    ..
                } = trial.live.apply(Operation::Observe { exact }).unwrap()
                else {
                    panic!("expected a live deadline");
                };
                deadline
            };
            let old = deadline(&mut trial);
            driver.advance(Duration::from_secs(1));
            let Reply::Heartbeat(heartbeat) = trial
                .live
                .apply(Operation::Record { exact, retry: None })
                .unwrap()
            else {
                panic!("expected an outstanding heartbeat");
            };
            let heartbeat = *heartbeat;
            let activation = heartbeat.policy.roster;
            let sign = |issuer, key: &rcgen::KeyPair, statement| Signed {
                issuer,
                signature: key
                    .sign(&Signed::signing_bytes(issuer, &statement).unwrap())
                    .unwrap(),
                statement,
            };
            let proof = Statement::Roster(ActivationProof {
                installation: exact.key.installation,
                epoch: exact.key.epoch,
                policy: heartbeat.policy,
                activations: vec![activation],
            });
            let attestations = vec![
                sign(activation.leader, &trial.signer, proof.clone()),
                sign(peer, &key, proof),
            ];
            let reserved = |heartbeat| {
                Statement::Reserved(Request {
                    heartbeat,
                    list: 0,
                    activation,
                })
            };
            let valid = sign(peer, &key, reserved(heartbeat));
            // The peer's signature under the other voter's name.
            let mut forged = valid.clone();
            forged.issuer = activation.leader;
            let mut other = heartbeat;
            other.request.challenge += 1;
            let mut deliver = |heartbeat, attestations: &[Signed], replies: Vec<Signed>| {
                trial
                    .live
                    .apply(Operation::Continue {
                        exact,
                        evidence: Box::new(ContinuationEvidence {
                            heartbeat,
                            attestations: attestations.to_vec(),
                            replies,
                        }),
                    })
                    .unwrap()
            };
            let refused = [
                deliver(heartbeat, &attestations[..1], vec![valid.clone()]),
                deliver(
                    other,
                    &attestations,
                    vec![sign(peer, &key, reserved(other))],
                ),
                deliver(heartbeat, &attestations, vec![forged.clone()]),
            ];
            for reply in refused {
                assert!(matches!(reply, Reply::Refused(Refusal::InvalidGrant)));
            }
            assert!(continuations().is_empty(), "{:?}", continuations());
            assert!(matches!(
                deliver(
                    heartbeat,
                    &attestations,
                    vec![forged.clone(), valid.clone()]
                ),
                Reply::Delivered
            ));
            // The replay is delivered again but installs nothing new.
            assert!(matches!(
                deliver(heartbeat, &attestations, vec![valid]),
                Reply::Delivered
            ));
            drop(deliver);
            let installed = deadline(&mut trial);
            assert!(installed.due > old.due);
            (exact, heartbeat, installed, peer)
        });
    let records = continuations();
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    let (execution, request) = (heartbeat.execution, heartbeat.request);
    let text = |value: &dyn ToString| serde_json::json!(value.to_string());
    let expected = serde_json::json!({
        "message": "protected VM continuation installed",
        "event": "continuation",
        "execution": text(&exact.execution.execution_generation),
        "boot": text(&request.origin.boot),
        "permit": text(&exact.key.work.permit.id),
        "installation": text(&execution.target.installation),
        "host": text(&execution.target.host),
        "workload": text(&execution.target.workload),
        "epoch": text(&execution.placement.epoch),
        "incarnation": text(&execution.placement.incarnation),
        "generation": text(&execution.placement.generation),
        "supervisor": text(&request.origin.supervisor),
        "challenge": text(&request.challenge),
        "sent_ns": text(&request.sent.0),
        "duration_ns": text(&heartbeat.policy.duration.0),
        "deadline_ns": text(&(request.sent.0 + heartbeat.policy.duration.0)),
        "due_ns": text(&installed.due.0),
        "issuers": text(&peer),
        "installed_ns": record["installed_ns"],
    });
    assert_eq!(record, &expected);
    assert_eq!(execution.generation, exact.execution.execution_generation);
    // The fixture clock counts reads, so only the sample itself is checked.
    ns(record, "installed_ns");
}

/// The placement evidence records `run` writes, read back as the JSON the
/// supervisor journal carries. The subscriber is this thread's scoped
/// default; each run thread inherits it from `spawn_run`.
fn placement_evidence<T>(run: impl FnOnce() -> T) -> (T, Vec<serde_json::Value>) {
    let log = tempfile::NamedTempFile::new().unwrap();
    let writer = log.reopen().unwrap();
    let value = tracing::subscriber::with_default(crate::supervisor_logger(writer), run);
    (value, placement_records(log.path()))
}

fn placement_records(path: &std::path::Path) -> Vec<serde_json::Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["target"] == "canaveral::vm_placement_evidence")
        .map(|event| event["fields"].clone())
        .collect()
}

fn evidence_event<'a>(records: &'a [serde_json::Value], event: &str) -> &'a serde_json::Value {
    let mut matching = records.iter().filter(|record| record["event"] == event);
    let record = matching
        .next()
        .unwrap_or_else(|| panic!("no {event} record: {records:?}"));
    assert!(matching.next().is_none(), "more than one {event} record");
    record
}

fn ns(record: &serde_json::Value, key: &str) -> u64 {
    record[key].as_str().unwrap().parse().unwrap()
}

#[test]
fn placement_evidence_uses_the_supervisor_json_log_contract() {
    let ((exact, boot, deadline), events) = placement_evidence(|| {
        use std::sync::atomic::Ordering;

        let mut trial = Lifecycle::new();
        let (exact, heartbeat) = trial.prepare(None);
        let start = trial.start(exact, heartbeat, 5, 1_000);
        trial.live.apply(start).unwrap();
        trial.observe_until(exact, State::Running);
        assert!(matches!(
            trial.live.apply(Operation::Stop { exact }),
            Ok(Reply::Uncertain)
        ));
        trial.scope.store(2, Ordering::Release);
        trial.observe_until(exact, State::Stopped);
        (
            exact,
            heartbeat.request.origin.boot,
            heartbeat.request.sent.0 + heartbeat.policy.duration.0,
        )
    });
    assert_eq!(events.len(), 3, "{events:?}");
    for event in &events {
        assert_eq!(
            event["execution"],
            exact.execution.execution_generation.to_string()
        );
        assert_eq!(event["boot"], boot.to_string());
    }
    let permit = exact.key.work.permit.id.to_string();
    let launch = evidence_event(&events, "launch");
    assert_eq!(launch["permit"], permit);
    assert_eq!(launch["state"], "running");
    assert!(ns(launch, "dispatched_ns") < ns(launch, "returned_ns"));
    let applied = evidence_event(&events, "deadline");
    assert_eq!(ns(applied, "deadline_ns"), deadline);
    let stop = evidence_event(&events, "stop");
    assert_eq!(stop["permit"], permit);
    assert_eq!(stop["cause"], "requested");
    assert_eq!(ns(stop, "deadline_ns"), deadline);
    let (requested, stopped) = (ns(stop, "requested_ns"), ns(stop, "stopped_ns"));
    assert!(ns(launch, "returned_ns") < requested && requested < stopped);
    assert!(stopped <= deadline);
}

#[test]
fn a_stop_nobody_asked_for_is_recorded_as_unrequested() {
    use canaverald::compute::protected::session_device::MemoryDriver;
    use std::sync::atomic::Ordering;

    let ((exact, deadline), events) = placement_evidence(|| {
        let driver = MemoryDriver::new(Uuid::nil());
        let mut trial = Lifecycle::with_peer(None, Some(driver.clone()));
        let (exact, heartbeat) = trial.prepare(None);
        let start = trial.start(exact, heartbeat, 5, 1_000);
        trial.live.apply(start).unwrap();
        trial.observe_until(exact, State::Running);
        // The supervisor's own deadline ends the run without a Stop.
        driver.advance(Duration::from_nanos(heartbeat.policy.duration.0 + 1));
        trial.scope.store(2, Ordering::Release);
        trial.observe_until(exact, State::Stopped);
        (
            exact,
            heartbeat.request.sent.0 + heartbeat.policy.duration.0,
        )
    });
    let stop = evidence_event(&events, "stop");
    assert_eq!(stop["permit"], exact.key.work.permit.id.to_string());
    assert_eq!(stop["cause"], "unrequested");
    assert!(stop.get("requested_ns").is_none(), "{stop}");
    assert_eq!(ns(stop, "deadline_ns"), deadline);
}

#[test]
fn a_run_its_session_drops_records_its_stop_as_released() {
    use std::sync::atomic::Ordering;

    let log = tempfile::NamedTempFile::new().unwrap();
    let writer = log.reopen().unwrap();
    let (exact, stop) = tracing::subscriber::with_default(crate::supervisor_logger(writer), || {
        let mut trial = Lifecycle::new();
        let (exact, heartbeat) = trial.prepare(None);
        let start = trial.start(exact, heartbeat, 5, 1_000);
        trial.live.apply(start).unwrap();
        trial.observe_until(exact, State::Running);
        trial.scope.store(2, Ordering::Release);
        // Dropping the session's runs disconnects the run loop's inbox.
        trial.live.runs.clear();
        let until = std::time::Instant::now() + Duration::from_secs(4);
        loop {
            let records = placement_records(log.path());
            if let Some(stop) = records.iter().find(|record| record["event"] == "stop") {
                break (exact, stop.clone());
            }
            assert!(
                std::time::Instant::now() < until,
                "no stop record: {records:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    assert_eq!(
        stop["execution"],
        exact.execution.execution_generation.to_string()
    );
    assert_eq!(stop["cause"], "released");
    assert!(ns(&stop, "requested_ns") < ns(&stop, "stopped_ns"));
}
