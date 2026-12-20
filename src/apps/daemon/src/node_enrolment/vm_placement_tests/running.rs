use super::*;
use canaveral_domain::PermanentConditionType;

impl VmClient {
    async fn report_running(
        &self,
        work: PermanentWork,
        execution: ProtectedExecution,
    ) -> Result<placement::Reply, Failure> {
        self.exchange(placement::Request::ReportVmRunning {
            nonce: Uuid::new_v4(),
            work,
            execution,
        })
        .await
    }
}

async fn operator_view(store: &SqliteStore, operator: Actor, object: Object) -> PermanentResource {
    let View::Resource(Resource::Permanent(value)) = store
        .read(Query {
            actor: operator,
            at: now(),
            kind: QueryKind::Get(Subject::Object(object)),
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("missing protected VM")
    };
    *value
}

fn readiness_pending(value: &PermanentResource) -> bool {
    value
        .conditions
        .iter()
        .any(|condition| condition.kind == PermanentConditionType::ReadinessPending)
}

/// A host-only node reports its admitted protected VM as running to a
/// four-voter roster. The host verifies a pinned voter, not a sole server,
/// and only the exact host, permit and execution change the operator view.
#[tokio::test]
async fn four_voters_record_the_running_report_of_the_exact_protected_vm() {
    let _cluster = CLUSTER.lock().await;
    let FourVoterLab {
        voters,
        stores,
        network: _network,
        old,
        checkpoint,
        source,
        issued: _issued,
        other_key,
        other,
        work,
        revision: _revision,
        listeners,
        lanes: _lanes,
        addresses,
        operator,
    } = start_four_voter_lab_with(true).await;
    assert!(checkpoint.voter_sets.iter().all(|set| set.len() == 4));
    assert_eq!(
        work.permit.protection,
        PermanentProtection::FailoverProtected
    );
    let store = &stores[old];
    let object = work.object;
    // Like the source, wait until the listener accepts the other host.
    drop(
        connect_heartbeat(
            addresses[old],
            &voters[old].ca.certificate,
            (&other_key, &other),
        )
        .await,
    );
    let destination = VmClient {
        key: other_key,
        subject: other.subject,
        state: MemberState::vm_lab(addresses[old], other, &checkpoint),
    };

    // The host admits the exact execution with the committed launch.
    let View::PermanentExecution(view) = store
        .read(Query {
            actor: Actor::Node(source.subject.actor()),
            at: now(),
            kind: QueryKind::PermanentExecution { object, replica: 0 },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("no protected VM")
    };
    let PermanentConfig::Vm(spec) = &view.resource.spec.workload else {
        panic!("not a VM")
    };
    let heartbeat = heartbeat_for(source.subject, &checkpoint);
    let claim = VmClaim {
        launch: Some(canaverald::compute::spec::vm_launch_digest(spec)),
        nonce: Uuid::new_v4(),
        work,
        heartbeat,
        retry: false,
    };
    let reply = source.authorize_with_quorum(store, claim).await;
    assert!(matches!(reply, placement::Reply::Authority { .. }));
    let execution = renewal::execution(heartbeat);
    assert!(
        admission_for_execution(store, execution.execution_generation)
            .await
            .is_some()
    );

    let before = operator_view(store, operator, object).await;
    assert!(before.observed.is_empty());
    assert!(readiness_pending(&before));

    // Another enrolled host, another execution of this permit, a superseded
    // permit and an unprotected permit are each refused by control and
    // leave the operator view unchanged.
    let mut forged = execution;
    forged.execution_generation = Uuid::new_v4();
    let mut superseded = work;
    superseded.permit.id += 1;
    let mut local = work;
    local.permit.protection = PermanentProtection::Local;
    for (case, client, work, execution) in [
        ("host", &destination, work, execution),
        ("execution", &source, work, forged),
        ("permit", &source, superseded, execution),
        ("protection", &source, local, execution),
    ] {
        let refusal = client.report_running(work, execution).await.err();
        assert!(
            matches!(
                refusal,
                Some(Failure::Api(ErrorCode::PermanentReportAuthority))
            ),
            "{case}: {refusal:?}"
        );
    }
    assert_eq!(operator_view(store, operator, object).await, before);

    let nonce = Uuid::new_v4();
    let reply = source
        .exchange(placement::Request::ReportVmRunning {
            nonce,
            work,
            execution,
        })
        .await
        .expect("the exact running report reaches a voter");
    assert!(matches!(
        reply,
        placement::Reply::VmRunning { nonce: echo, recipient, execution: echoed, .. }
            if echo == nonce && recipient == source.subject && echoed == execution
    ));
    let ready = ReplicaReport {
        permit_id: work.permit.id,
        replica: 0,
        generation: work.generation(),
        sequence: 1,
        state: ReplicaState::Ready,
        exits: 0,
        restarts: 0,
        stop_evidence: None,
    };
    let after = operator_view(store, operator, object).await;
    assert_eq!(after.observed, [ready]);
    assert!(!readiness_pending(&after));
    // A retry after a lost reply replays the same command.
    assert!(matches!(
        source.report_running(work, execution).await,
        Ok(placement::Reply::VmRunning { .. })
    ));
    assert_eq!(operator_view(store, operator, object).await, after);
    stop_four_voter_lab(listeners, stores).await;
}

/// The host accepts a running acknowledgement only for its own request,
/// its exact execution and the voter it verified.
#[tokio::test]
async fn vm_running_acknowledgment_binds_the_host_request_and_controller() {
    let HeartbeatTls {
        listener,
        acceptor,
        checkpoint,
        key,
        issued,
        heartbeat,
        ..
    } = heartbeat_tls().await;
    let subject = issued.subject;
    let ca = checkpoint.authorities.values().next().unwrap().clone();
    let state = MemberState::placement_fixture(listener.local_addr().unwrap(), ca, issued)
        .with_placement_checkpoint(checkpoint);
    let client = VmClient {
        state,
        key,
        subject,
    };
    let work = PermanentWork {
        object: host_vm(subject, 0),
        replica: 0,
        permit: ReportPermit {
            id: 1,
            node: subject.actor(),
            generation: VM_GENERATION,
            reservation_revision: Some(2),
            protection: PermanentProtection::FailoverProtected,
        },
    };
    let execution = renewal::execution(heartbeat);
    for case in ["exact", "nonce", "voter", "recipient", "execution", "kind"] {
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(socket).await.unwrap();
            let Request::PlacementV1 {
                request:
                    placement::Request::ReportVmRunning {
                        mut nonce,
                        mut execution,
                        ..
                    },
            } = read_frame(&mut stream, REQUEST_LIMIT).await.unwrap()
            else {
                panic!("expected a VM running report")
            };
            let mut controller = subject.actor();
            let mut recipient = subject;
            match case {
                "nonce" => nonce = Uuid::new_v4(),
                "voter" => controller.incarnation += 1,
                "recipient" => recipient.incarnation += 1,
                "execution" => execution.execution_generation = Uuid::new_v4(),
                "exact" | "kind" => {}
                _ => unreachable!(),
            }
            let reply = if case == "kind" {
                placement::Reply::SharedContainerHost { nonce }
            } else {
                placement::Reply::VmRunning {
                    nonce,
                    controller,
                    recipient,
                    execution,
                }
            };
            write_frame(
                &mut stream,
                &Reply::PlacementV1 { reply },
                placement::REPLY_BYTES,
            )
            .await
            .unwrap();
        };
        let ((), result) = tokio::join!(server, client.report_running(work, execution));
        assert_eq!(result.is_ok(), case == "exact", "{case}");
    }
}
