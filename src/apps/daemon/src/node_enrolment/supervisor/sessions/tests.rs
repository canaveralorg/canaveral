use super::*;
use crate::node_enrolment::read_frame;
use canaveral_domain::{
    permanent_assignment, Collection, ImageRef, NodeActor, Object, PermanentKind,
    PermanentProtection, ProjectScope, ReportPermit, Resources, VmBoot,
};
use canaveral_supervisor::{
    renewal::{Execution, LeaseDuration, LogId, RenewalPolicy},
    ClockOrigin, Instant, Placement, Request, Target,
};
use std::os::unix::fs::PermissionsExt;
use tokio::io::AsyncWriteExt;

pub(in crate::node_enrolment) fn fixture(permit: u64, boot: Uuid, state: State) -> Entry {
    let id = Uuid::from_u128;
    let object = Object {
        collection: Collection::Permanent {
            project: ProjectScope {
                organisation_id: id(2),
                project_id: id(3),
            },
            resource_kind: PermanentKind::Vm,
        },
        id: id(4),
    };
    let node = NodeActor {
        node_id: id(5),
        incarnation: 2,
    };
    let key = Key {
        installation: id(1),
        epoch: 1,
        work: PermanentWork {
            object,
            replica: 0,
            permit: ReportPermit {
                id: permit,
                reservation_revision: Some(50),
                protection: PermanentProtection::FailoverProtected,
                node,
                generation: 1,
            },
        },
    };
    let workload = permanent_assignment(object, 0);
    let generation = id(100 + u128::from(permit));
    let exact = Exact {
        key,
        execution: ProtectedExecution {
            installation_id: key.installation,
            workload_id: workload,
            node,
            epoch: key.epoch,
            generation: key.work.generation(),
            execution_generation: generation,
            boot_origin: boot,
            supervisor_origin: 1,
        },
    };
    let heartbeat = Heartbeat {
        execution: Execution {
            target: Target {
                installation: key.installation,
                host: node.node_id,
                workload,
            },
            placement: Placement {
                epoch: key.epoch,
                incarnation: node.incarnation,
                generation: key.work.generation(),
            },
            generation,
        },
        request: Request {
            origin: ClockOrigin {
                boot,
                supervisor: 1,
            },
            challenge: 8,
            sent: Instant(20),
        },
        policy: RenewalPolicy {
            roster: LogId {
                term: 1,
                index: 4,
                leader: id(6),
            },
            duration: LeaseDuration(90),
            voter_keys_digest: [8; 32],
        },
        term_floor: 1,
    };
    let spec = VmSpec {
        architecture: "aarch64".into(),
        resources: Resources::default(),
        boot: VmBoot::Linux {
            image: ImageRef { id: id(7) },
        },
        volumes: vec![],
        secrets: vec![],
    };
    Entry {
        exact,
        launch: vm_launch_digest(&spec),
        spec,
        heartbeat,
        state,
    }
}

fn temporary() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap()
}

fn recover(root: &Path) -> Journal {
    Journal::recover(root, FencedSlice::fixture()).unwrap()
}

fn seed(journal: &Journal, entry: &Entry) {
    Journal::save(
        &Journal::path(&journal.root, entry.exact.key.slot()),
        entry,
        false,
    )
    .unwrap();
}

fn request(operation: Operation) -> Frame {
    Frame::V2(Box::new(Versioned {
        version: VERSION,
        request: Uuid::from_u128(101),
        operation,
    }))
}

async fn exchange(journal: &mut Journal, frame: Frame) -> Response {
    let (mut client, server) = UnixStream::pair().unwrap();
    let uid = client.peer_cred().unwrap().uid();
    let client = async {
        write_frame(&mut client, &frame, FRAME_LIMIT).await.unwrap();
        read_frame(&mut client, FRAME_LIMIT).await.unwrap()
    };
    let (host, response) = tokio::join!(answer(server, uid, journal), client);
    host.unwrap();
    response
}

#[tokio::test]
async fn recovery_voids_prepared_and_reports_exact_stops() {
    let boot = Uuid::from_u128(900);
    let temporary = temporary();
    let normal = fixture(1, boot, State::Prepared);
    let previous_boot = fixture(2, Uuid::new_v4(), State::Prepared);
    let possible_run = fixture(3, boot, State::Uncertain);
    let journal = recover(temporary.path());
    for entry in [&normal, &previous_boot, &possible_run] {
        seed(&journal, entry);
    }
    let mut restarted = recover(temporary.path());
    let listed = exchange(&mut restarted, request(Operation::List { after: None })).await;
    let Reply::Sessions {
        sessions,
        next: None,
    } = listed.reply
    else {
        panic!("expected a page")
    };
    assert_eq!(
        sessions,
        [
            SessionView {
                exact: normal.exact,
                state: State::NeverStarted,
                stop_evidence: Some(StopEvidence::AbsenceConfirmed),
            },
            SessionView {
                exact: previous_boot.exact,
                state: State::NeverStarted,
                stop_evidence: Some(StopEvidence::AbsenceConfirmed),
            },
            SessionView {
                exact: possible_run.exact,
                state: State::Stopped,
                stop_evidence: Some(StopEvidence::ExitConfirmed),
            },
        ]
    );
    let on_disk: Entry = serde_json::from_slice(
        &fs::read(Journal::path(
            temporary.path(),
            possible_run.exact.key.slot(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(on_disk.state, State::Stopped);
    for entry in [normal, previous_boot] {
        let reply = exchange(
            &mut restarted,
            request(Operation::Prepare {
                key: entry.exact.key,
                spec: entry.spec,
                replacement: None,
            }),
        )
        .await;
        assert!(
            matches!(reply.reply, Reply::Prepared { session, heartbeat: None, launch }
            if session.exact == entry.exact && session.state == State::NeverStarted && launch == entry.launch)
        );
    }
    let mut wrong = possible_run.exact;
    wrong.execution.execution_generation = Uuid::new_v4();
    assert!(matches!(
        exchange(&mut restarted, request(Operation::Observe { exact: wrong }))
            .await
            .reply,
        Reply::Refused(Refusal::InvalidRequest)
    ));
}

#[tokio::test]
async fn prepare_deduplicates_before_effect_and_keeps_uncertain_transport() {
    let temporary = temporary();
    let mut journal = recover(temporary.path());
    let entry = fixture(1, Uuid::new_v4(), State::Prepared);
    let key = entry.exact.key;
    let reply = journal
        .prepare(key, entry.spec.clone(), || {
            Some((entry.exact.execution, entry.heartbeat))
        })
        .unwrap();
    assert!(matches!(reply, Reply::Prepared { session, .. } if session.exact == entry.exact));
    let (mut client, server) = UnixStream::pair().unwrap();
    let uid = client.peer_cred().unwrap().uid();
    write_frame(
        &mut client,
        &request(Operation::Prepare {
            key,
            spec: entry.spec.clone(),
            replacement: None,
        }),
        FRAME_LIMIT,
    )
    .await
    .unwrap();
    drop(client);
    assert!(matches!(
        answer(server, uid, &mut journal).await,
        Err(Failure::Network)
    ));
    let replay = journal
        .prepare(key, entry.spec.clone(), || panic!("must not reserve again"))
        .unwrap();
    assert!(
        matches!(replay, Reply::Prepared { session, heartbeat: Some(heartbeat), launch } if session.exact == entry.exact && *heartbeat == entry.heartbeat && launch == entry.launch)
    );
    let mut changed_key = key;
    changed_key.work.permit.generation += 1;
    assert!(matches!(
        journal.prepare(changed_key, entry.spec.clone(), || panic!(
            "conflicting permit"
        )),
        Ok(Reply::Refused(Refusal::Conflict))
    ));
    let mut changed_spec = entry.spec;
    changed_spec.architecture = "x86_64".into();
    assert!(matches!(
        journal.prepare(key, changed_spec, || panic!("conflicting spec")),
        Ok(Reply::Refused(Refusal::Conflict))
    ));
}

#[tokio::test(start_paused = true)]
async fn socket_gates_uid_version_framing_and_timeout() {
    let temporary = temporary();
    let mut journal = recover(temporary.path());
    assert!(matches!(
        exchange(
            &mut journal,
            Frame::Hello(Hello {
                versions: vec![1, 2]
            })
        )
        .await
        .reply,
        Reply::Hello
    ));
    let incompatible = Frame::V2(Box::new(Versioned {
        version: VERSION - 1,
        request: Uuid::new_v4(),
        operation: Operation::List { after: None },
    }));
    assert!(matches!(
        exchange(&mut journal, incompatible).await.reply,
        Reply::Refused(Refusal::UnsupportedVersion)
    ));
    let (_client, server) = UnixStream::pair().unwrap();
    let wrong = server.peer_cred().unwrap().uid() ^ 1;
    let start = tokio::time::Instant::now();
    assert!(matches!(
        answer(server, wrong, &mut journal).await,
        Err(Failure::Network)
    ));
    assert_eq!(start.elapsed(), std::time::Duration::ZERO);
    for size in [0, FRAME_LIMIT as u32 + 1] {
        let (mut client, server) = UnixStream::pair().unwrap();
        client.write_u32(size).await.unwrap();
        let uid = client.peer_cred().unwrap().uid();
        assert!(matches!(
            answer(server, uid, &mut journal).await,
            Err(Failure::Network)
        ));
    }
    let (_client, server) = UnixStream::pair().unwrap();
    let uid = server.peer_cred().unwrap().uid();
    assert!(matches!(
        answer(server, uid, &mut journal).await,
        Err(Failure::Network)
    ));
    assert_eq!(start.elapsed(), std::time::Duration::from_secs(3));
}

#[tokio::test]
async fn list_uses_an_exclusive_bounded_cursor() {
    let temporary = temporary();
    let journal = recover(temporary.path());
    for permit in 1..=65 {
        seed(&journal, &fixture(permit, Uuid::new_v4(), State::Stopped));
    }
    let mut journal = recover(temporary.path());
    let first = exchange(&mut journal, request(Operation::List { after: None })).await;
    let Reply::Sessions {
        sessions,
        next: Some(next),
    } = first.reply
    else {
        panic!("expected a page")
    };
    assert_eq!(sessions.len(), PAGE_SIZE);
    assert_eq!(next.permit, 64);
    let last = exchange(&mut journal, request(Operation::List { after: Some(next) })).await;
    let Reply::Sessions {
        sessions,
        next: None,
    } = last.reply
    else {
        panic!("expected last page")
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].exact.key.work.permit.id, 65);
}

#[tokio::test]
async fn interruption_after_fence_never_exposes_an_unwritten_stop() {
    let temporary = temporary();
    let entry = fixture(1, Uuid::new_v4(), State::Running);
    let journal = recover(temporary.path());
    seed(&journal, &entry);
    let opened = Journal::recover_with(temporary.path(), FencedSlice::fixture(), |_, terminal| {
        assert_eq!(terminal.state, State::Stopped);
        Err(io::Error::other(
            "interrupted before terminal journal write",
        ))
    });
    assert!(opened.is_err());
    let path = Journal::path(temporary.path(), entry.exact.key.slot());
    let on_disk: Entry = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(on_disk.state, State::Running);
    let mut restarted = recover(temporary.path());
    assert!(
        matches!(exchange(&mut restarted, request(Operation::Stop { exact: entry.exact })).await.reply,
        Reply::Observation(view) if view.exact == entry.exact && view.stop_evidence == Some(StopEvidence::ExitConfirmed))
    );
}

#[test]
fn an_uncertain_prepare_write_is_resolved_without_restarting() {
    let temporary = temporary();
    let entry = fixture(1, Uuid::new_v4(), State::Prepared);
    let other = fixture(2, Uuid::new_v4(), State::Prepared);
    let mut journal = recover(temporary.path());
    seed(&journal, &entry);
    let key = entry.exact.key;
    // The durable file exists but the reply from persistence failed.
    assert!(journal
        .prepare(key, entry.spec.clone(), || Some((
            entry.exact.execution,
            entry.heartbeat
        )))
        .is_err());
    assert!(
        matches!(journal.prepare(other.exact.key, other.spec, || Some((other.exact.execution, other.heartbeat))),
        Ok(Reply::Prepared { session, .. }) if session.exact == other.exact)
    );
    assert!(
        matches!(journal.prepare(key, entry.spec, || panic!("reuse the exact reservation")),
        Ok(Reply::Prepared { session, .. }) if session.exact == entry.exact)
    );
    // The write failed before the file landed. A retry of the same key
    // completes the original reservation instead of reserving again.
    let third = fixture(3, Uuid::new_v4(), State::Prepared);
    let path = Journal::path(temporary.path(), third.exact.key.slot());
    fs::create_dir(&path).unwrap();
    assert!(journal
        .prepare(third.exact.key, third.spec.clone(), || Some((
            third.exact.execution,
            third.heartbeat
        )))
        .is_err());
    fs::remove_dir(&path).unwrap();
    assert!(
        matches!(journal.prepare(third.exact.key, third.spec, || panic!("reuse the exact reservation")),
        Ok(Reply::Prepared { session, .. }) if session.exact == third.exact)
    );
}

#[tokio::test]
async fn unverified_start_and_retirement_leave_the_exact_journal_intact() {
    use canaveral_domain::{LeaseBinding, LeasePosition};

    let temporary = temporary();
    let mut journal = recover(temporary.path());
    let entry = fixture(1, Uuid::new_v4(), State::Prepared);
    let exact = entry.exact;
    journal
        .prepare(exact.key, entry.spec, || {
            Some((exact.execution, entry.heartbeat))
        })
        .unwrap();
    let position = LeasePosition {
        term: 1,
        index: 4,
        leader: Uuid::from_u128(6),
    };
    let reply = exchange(
        &mut journal,
        request(Operation::Start {
            exact,
            launch: entry.launch,
            mesh: MeshReadBack {
                installation: exact.key.installation,
                epoch: exact.key.epoch,
                host: exact.execution.node,
                challenge: entry.heartbeat.request,
                boot: exact.execution.boot_origin,
                sampled: Instant(21),
                open_until: Instant(100),
                gate_open: true,
                replicated: true,
                revision: 0,
            },
            admission: Box::new(LeaseAdmission {
                execution: exact.execution,
                binding: LeaseBinding::Vm,
                permit_id: exact.key.work.permit.id,
                admission: position,
                required_revocation: 0,
                roster: position,
                voter_keys_digest: [8; 32],
            }),
            signed: super::super::SignedRenewal {
                envelope: vec![],
                signature: vec![],
            },
        }),
    )
    .await;
    assert!(matches!(reply.reply, Reply::Refused(Refusal::InvalidGrant)));
    let mut restarted = recover(temporary.path());
    assert!(matches!(
        exchange(
            &mut restarted,
            request(Operation::Retire {
                exact,
                evidence: Box::new(Retirement::Withdrawal {
                    key: exact.key,
                    position: LeasePosition {
                        index: 0,
                        ..position
                    }
                })
            })
        )
        .await
        .reply,
        Reply::Refused(Refusal::InvalidRequest)
    ));
    assert!(
        matches!(exchange(&mut restarted, request(Operation::Observe { exact })).await.reply,
        Reply::Observation(view) if view.exact == exact && view.state == State::NeverStarted)
    );
    assert!(Journal::path(temporary.path(), exact.key.slot()).is_file());
}

#[test]
fn start_readback_refuses_an_old_revision_closed_gate_or_wrong_origin() {
    let entry = fixture(1, Uuid::new_v4(), State::Prepared);
    let exact = entry.exact;
    let challenge = entry.heartbeat.request;
    let evidence = MeshReadBack {
        installation: exact.key.installation,
        epoch: exact.key.epoch,
        host: exact.execution.node,
        challenge,
        boot: exact.execution.boot_origin,
        sampled: Instant(25),
        open_until: Instant(40),
        gate_open: true,
        replicated: true,
        revision: 12,
    };
    assert!(evidence.current(exact, challenge, Instant(30), 12));
    assert!(!evidence.current(exact, challenge, Instant(30), 13));
    assert!(!evidence.current(exact, challenge, Instant(30), 0));
    assert!(!evidence.current(exact, challenge, Instant(40), 12));
    for wrong in [
        MeshReadBack {
            replicated: false,
            ..evidence
        },
        MeshReadBack {
            gate_open: false,
            ..evidence
        },
        MeshReadBack {
            sampled: Instant(19),
            ..evidence
        },
        MeshReadBack {
            sampled: Instant(31),
            ..evidence
        },
        MeshReadBack {
            boot: Uuid::new_v4(),
            ..evidence
        },
        MeshReadBack {
            host: NodeActor {
                incarnation: evidence.host.incarnation - 1,
                ..evidence.host
            },
            ..evidence
        },
        MeshReadBack {
            challenge: Request {
                challenge: challenge.challenge - 1,
                ..challenge
            },
            ..evidence
        },
    ] {
        assert!(!wrong.current(exact, challenge, Instant(30), 12));
    }
}

#[test]
fn retirement_requires_its_terminal_session_and_fences_replay_after_restart() {
    use canaveral_domain::LeasePosition;
    let temporary = temporary();
    let entry = fixture(1, Uuid::new_v4(), State::Prepared);
    let exact = entry.exact;
    let mut journal = recover(temporary.path());
    let evidence = Retirement::Terminal {
        execution: exact.execution,
        permit: exact.key.work.permit.id,
        position: LeasePosition {
            term: 1,
            index: 10,
            leader: Uuid::new_v4(),
        },
    };
    journal
        .prepare(exact.key, entry.spec.clone(), || {
            Some((exact.execution, entry.heartbeat))
        })
        .unwrap();
    assert!(matches!(
        journal.retire(exact, &evidence).unwrap(),
        Reply::Uncertain
    ));
    journal.state(exact, State::Stopped).unwrap();
    let wrong = Retirement::Revocation {
        installation: exact.key.installation,
        epoch: exact.key.epoch,
        host: NodeActor {
            incarnation: 1,
            ..exact.execution.node
        },
        position: LeasePosition {
            term: 1,
            index: 11,
            leader: Uuid::new_v4(),
        },
    };
    assert!(matches!(
        journal.retire(exact, &wrong).unwrap(),
        Reply::Refused(Refusal::InvalidRequest)
    ));
    assert!(
        matches!(journal.retire(exact, &evidence).unwrap(), Reply::Retired(result) if result == exact)
    );
    let mut reopened = recover(temporary.path());
    assert!(matches!(reopened.list(None), Reply::Sessions { sessions, .. } if sessions.is_empty()));
    assert!(matches!(
        reopened.prepare(exact.key, entry.spec, || panic!("retired permit")),
        Ok(Reply::Refused(Refusal::Conflict))
    ));
    assert!(
        matches!(reopened.retire(exact, &evidence).unwrap(), Reply::Retired(result) if result == exact)
    );
}

#[tokio::test]
async fn an_unknown_operation_closes_without_a_reply() {
    use tokio::io::AsyncReadExt;
    let temporary = temporary();
    let mut journal = recover(temporary.path());
    let (mut client, server) = UnixStream::pair().unwrap();
    let uid = client.peer_cred().unwrap().uid();
    let request = serde_json::json!({
        "version": VERSION,
        "request": Uuid::new_v4(),
        "operation": { "type": "future_operation" },
    });
    write_frame(&mut client, &request, FRAME_LIMIT)
        .await
        .unwrap();
    assert!(matches!(
        answer(server, uid, &mut journal).await,
        Err(Failure::Network)
    ));
    assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
}
