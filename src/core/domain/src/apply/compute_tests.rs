//! A protected VM lease binds to the current, committed and placed replica
//! that holds the named permit. Every fixture reaches its state through real
//! apply; the stale-permit, foreign-object and legacy stop cases write records
//! directly to stand for state no single command produces.

use crate::apply::*;
use crate::cluster_records::protected::check_admission;
use crate::store::MemoryTransaction;
use crate::testing::compute::{vm_object, VmExecutionFixture, VmExecutionPlan};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    OnceLock,
};

const AT: Timestamp = 1_000;
const INSTALLATION: Uuid = Uuid::from_u128(0xc0_0001);
const NODE: Uuid = Uuid::from_u128(0xc0_0002);
const PROJECT: ProjectScope = ProjectScope {
    organisation_id: Uuid::from_u128(0xc0_0003),
    project_id: Uuid::from_u128(0xc0_0004),
};

fn credential(kind: CredentialKind) -> Verifier {
    kind.verifier(&kind.generate().unwrap()).unwrap()
}

fn step(tx: &mut MemoryTransaction, command: Command) -> Applied {
    // Every command that retires an admission must have selected FULL
    // durability before the store started applying its Raft batch.
    let requires_full = crate::may_retire_vm(&command);
    let retired = |db: &MemoryTransaction| {
        db.rows()
            .values()
            .filter(|row| matches!(row,Record::LeaseLedger(ledger) if ledger.retired()))
            .count()
    };
    let before = retired(tx);
    let Outcome::V1(applied) = crate::apply(tx, command).unwrap();
    assert!(
        requires_full || retired(tx) == before,
        "retirement on the replayable apply path"
    );
    assert_invariants(tx, &applied);
    applied
}

fn internal(mutation: Mutation) -> Command {
    Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: AT,
        operation: None,
        if_match: None,
        mutation,
    })
}

/// An API command with its own operation.
fn actor_command(actor: Actor, version: Option<Version>, mutation: Mutation) -> Command {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = Uuid::from_u128(0xc0_9000_0000 + u128::from(NEXT.fetch_add(1, Ordering::Relaxed)));
    Command::V2(CommandV2 {
        actor,
        at: AT,
        operation: Some(Operation {
            id,
            fingerprint: Fingerprint::of(id.as_bytes()),
        }),
        if_match: version,
        mutation,
    })
}

struct World {
    tx: MemoryTransaction,
    owner: Actor,
    node: NodeActor,
}

/// One installation whose only node is the controller and a VM host with a
/// permanent budget, and an owner session for one project.
fn world() -> World {
    static PASSWORD: OnceLock<PasswordHash> = OnceLock::new();
    let mut tx = MemoryTransaction::default();
    let setup = credential(CredentialKind::Setup);
    let Applied::Resource(Resource::Node(local)) = step(
        &mut tx,
        internal(Mutation::Initialise {
            control_only: false,
            lab_loss_timing: false,
            protected_host_failover: false,
            installation_id: INSTALLATION,
            node_id: NODE,
            installation_name: "Compute".into(),
            node_name: "host".into(),
            inventory: NodeInventory {
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 2,
                memory_bytes: 4096,
                disk: None,
                os_name: None,
                os_version: None,
                health: None,
                gpu_memory_bytes: None,
                virtualisation: None,
                reported_at: AT,
            },
            operator_setup: SetupGrant {
                id: Uuid::from_u128(0xc0_0010),
                verifier: setup,
                expires_at: AT + 1_000,
            },
        }),
    ) else {
        panic!("no local node");
    };
    let node = NodeActor {
        node_id: NODE,
        incarnation: local.cluster.incarnation,
    };
    let account_id = setup.setup_account_id();
    assert!(matches!(
        step(
            &mut tx,
            actor_command(
                Actor::Setup(setup),
                None,
                Mutation::RedeemSetup {
                    account_id,
                    display_name: "Owner".into(),
                    password: PASSWORD
                        .get_or_init(|| PasswordHash::prepare("compute fixture password").unwrap())
                        .clone(),
                },
            ),
        ),
        Applied::Resource(_)
    ));
    let session = credential(CredentialKind::Session);
    assert!(matches!(
        step(
            &mut tx,
            actor_command(
                Actor::Internal,
                None,
                Mutation::SignIn {
                    account_id,
                    checked_version: 1,
                    session_id: Uuid::from_u128(0xc0_0011),
                    verifier: session,
                    expires_at: AT + 1_000,
                },
            ),
        ),
        Applied::Session(_)
    ));
    let owner = Actor::Session(session);
    assert!(matches!(
        step(
            &mut tx,
            actor_command(
                owner,
                Some(local.version),
                Mutation::ConfigureNode {
                    node,
                    name: None,
                    roles: Some(NodeRoles {
                        control: true,
                        host: [HostRole::Vm].into(),
                    }),
                    tenancy: None,
                    budgets: Some(NodeBudgets {
                        permanent: Resources {
                            cpu_millicores: 100,
                            ..Resources::default()
                        },
                        ..NodeBudgets::default()
                    }),
                },
            ),
        ),
        Applied::Resource(_)
    ));
    let mut world = World { tx, owner, node };
    for command in world.plan(1).tenant() {
        assert!(matches!(step(&mut world.tx, command), Applied::Resource(_)));
    }
    world
}

impl World {
    fn version(&self, object: Object) -> Version {
        let Some(Record::Resource(Resource::Permanent(value))) = self
            .tx
            .get(&RecordKey::Subject(Subject::Object(object)))
            .unwrap()
        else {
            panic!("no VM {object:?}");
        };
        value.version
    }

    fn plan(&self, number: u128) -> VmExecutionPlan {
        VmExecutionPlan {
            object: vm_object(PROJECT, Uuid::from_u128(0xc0_1000 + number)),
            owner: self.owner,
            controller: self.node,
            node: self.node,
            architecture: "aarch64".into(),
            at: AT,
        }
    }

    fn place(&mut self, number: u128) -> VmExecutionFixture {
        let plan = self.plan(number);
        assert!(matches!(
            step(&mut self.tx, plan.create()),
            Applied::Resource(_)
        ));
        let revision =
            mutation::cluster_view::ledger(&OwnerView::reader(&self.tx), self.node.node_id)
                .unwrap()
                .revision;
        assert!(matches!(
            step(&mut self.tx, plan.assign(revision)),
            Applied::Resource(_)
        ));
        let Applied::PermanentPermit(permit) = step(&mut self.tx, plan.permit()) else {
            panic!("no VM permit");
        };
        plan.placed(permit)
    }
}

fn admission_for(vm: &VmExecutionFixture) -> LeaseAdmission {
    let position = LeasePosition {
        term: 1,
        index: 20,
        leader: NODE,
    };
    LeaseAdmission {
        execution: ProtectedExecution {
            installation_id: INSTALLATION,
            workload_id: vm.workload_id,
            node: vm.node,
            generation: vm.generation,
            execution_generation: Uuid::from_u128(0xc0_2000),
            epoch: LEASE_EPOCH,
            boot_origin: Uuid::from_u128(0xc0_2001),
            supervisor_origin: 1,
        },
        binding: LeaseBinding::Vm,
        permit_id: vm.permit.id,
        admission: LeasePosition {
            index: 21,
            ..position
        },
        required_revocation: 20,
        roster: position,
        voter_keys_digest: [3; 32],
    }
}

fn check(tx: &MemoryTransaction, admission: &LeaseAdmission) -> Result<(), LeaseRefusal> {
    check_admission(tx, admission, &crate::apply::execution::Bindings).unwrap()
}

#[test]
fn current_vm_work_is_admitted() {
    let mut world = world();
    let vm = world.place(1);
    let admission = admission_for(&vm);
    assert_eq!(check(&world.tx, &admission), Ok(()));
    assert_eq!(
        step(
            &mut world.tx,
            internal(Mutation::AdmitProtectedExecution { admission })
        ),
        Applied::Empty
    );
}

#[test]
fn a_stale_vm_permit_is_refused() {
    let mut world = world();
    let vm = world.place(1);
    let admission = admission_for(&vm);
    // A later grant for the same replica replaces the execution's permit.
    world
        .tx
        .put(
            RecordKey::PermanentPermit(vm.object, vm.replica),
            Record::PermanentPermit(ReportPermit {
                id: vm.permit.id + 1,
                ..vm.permit
            }),
        )
        .unwrap();
    assert_eq!(
        check(&world.tx, &admission),
        Err(LeaseRefusal::ExecutionMismatch)
    );
    // A permit ID that was never this replica's is refused the same way.
    world
        .tx
        .put(
            RecordKey::PermanentPermit(vm.object, vm.replica),
            Record::PermanentPermit(vm.permit),
        )
        .unwrap();
    assert_eq!(check(&world.tx, &admission), Ok(()));
    assert_eq!(
        check(
            &world.tx,
            &LeaseAdmission {
                permit_id: vm.permit.id + 1,
                ..admission
            }
        ),
        Err(LeaseRefusal::ExecutionMismatch)
    );
}

#[test]
fn a_wrong_vm_generation_is_refused() {
    let mut world = world();
    let vm = world.place(1);
    let mut admission = admission_for(&vm);
    admission.execution.generation += 1;
    assert_eq!(
        check(&world.tx, &admission),
        Err(LeaseRefusal::ExecutionMismatch)
    );
    assert!(matches!(
        step(
            &mut world.tx,
            internal(Mutation::AdmitProtectedExecution { admission })
        ),
        Applied::Rejected(ErrorCode::InvalidRequest)
    ));
}

#[test]
fn a_deleting_vm_is_refused() {
    let mut world = world();
    let vm = world.place(1);
    let admission = admission_for(&vm);
    let version = world.version(vm.object);
    let deleted = step(
        &mut world.tx,
        actor_command(
            world.owner,
            Some(version),
            Mutation::DeletePermanent { object: vm.object },
        ),
    );
    assert!(!matches!(deleted, Applied::Rejected(_)), "{deleted:?}");
    let Some(Record::Resource(Resource::Permanent(value))) = world
        .tx
        .get(&RecordKey::Subject(Subject::Object(vm.object)))
        .unwrap()
    else {
        panic!("the deleting VM is gone");
    };
    assert_eq!(value.state, PermanentState::Deleting);
    assert_eq!(check(&world.tx, &admission), Err(LeaseRefusal::NotAdmitted));
}

#[test]
fn a_permit_for_another_replica_or_vm_is_refused() {
    let mut world = world();
    let vm = world.place(1);
    let other = world.place(2);
    let admission = admission_for(&vm);
    for changed in [
        // Replica 1 of the same VM has no reservation.
        LeaseAdmission {
            execution: ProtectedExecution {
                workload_id: permanent_assignment(vm.object, 1),
                ..admission.execution
            },
            ..admission
        },
        // Another VM's current permit does not cover this replica.
        LeaseAdmission {
            permit_id: other.permit.id,
            ..admission
        },
        // Nor does this replica's permit cover the other VM.
        LeaseAdmission {
            execution: ProtectedExecution {
                workload_id: other.workload_id,
                ..admission.execution
            },
            ..admission
        },
    ] {
        assert_eq!(
            check(&world.tx, &changed),
            Err(LeaseRefusal::ExecutionMismatch),
            "{changed:?}"
        );
    }
    assert_eq!(check(&world.tx, &admission_for(&other)), Ok(()));
}

#[test]
fn a_service_behind_the_workload_is_refused() {
    let mut world = world();
    let vm = world.place(1);
    let service = Object {
        collection: Collection::Permanent {
            project: PROJECT,
            resource_kind: PermanentKind::Service,
        },
        id: vm.object.id,
    };
    let workload_id = permanent_assignment(service, 0);
    world
        .tx
        .put(
            RecordKey::PermanentReservation(workload_id),
            Record::PermanentReservation(PermanentReservation {
                object: service,
                replica: 0,
                generation: vm.generation,
                node: vm.node,
            }),
        )
        .unwrap();
    let mut admission = admission_for(&vm);
    admission.execution.workload_id = workload_id;
    assert_eq!(
        check(&world.tx, &admission),
        Err(LeaseRefusal::ExecutionMismatch)
    );
}

#[test]
fn renewal_after_a_vm_edit_is_refused() {
    let mut world = world();
    let vm = world.place(1);
    let admission = admission_for(&vm);
    assert_eq!(
        step(
            &mut world.tx,
            internal(Mutation::AdmitProtectedExecution { admission })
        ),
        Applied::Empty
    );
    let renewal = LeaseRenewal {
        execution: admission.execution,
        challenge: 1,
        sent_nanos: 10,
        roster: admission.roster,
        voter_keys_digest: admission.voter_keys_digest,
        duration_nanos: LEASE_DURATION_NS,
        term_floor: 1,
        permit_id: admission.permit_id,
        admission: admission.admission,
        required_revocation: admission.required_revocation,
    };
    assert_eq!(check_lease_renewal(&world.tx, &renewal).unwrap(), Ok(()));
    let version = world.version(vm.object);
    let edited = step(
        &mut world.tx,
        actor_command(
            world.owner,
            Some(version),
            Mutation::EditPermanent {
                object: vm.object,
                patch: serde_json::json!({"name":"renamed-vm"}),
                manager: PermanentManager::Direct,
            },
        ),
    );
    let Applied::Resource(Resource::Permanent(value)) = edited else {
        panic!("edit refused: {edited:?}");
    };
    assert_eq!(value.generation, vm.generation + 1);
    assert_eq!(
        check_lease_renewal(&world.tx, &renewal).unwrap(),
        Err(LeaseRefusal::NotAdmitted)
    );
    assert_eq!(
        step(
            &mut world.tx,
            internal(Mutation::RenewProtectedExecution {
                renewal,
                committing_term: 1,
            })
        ),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
}

fn admit_vm(tx: &mut MemoryTransaction, admission: LeaseAdmission) {
    assert_eq!(
        step(
            tx,
            internal(Mutation::AdmitProtectedExecution { admission })
        ),
        Applied::Empty
    );
    assert_eq!(
        lease_admission(tx, admission.execution.execution_generation).unwrap(),
        Some(admission)
    );
}

fn vm_report(vm: VmExecutionFixture) -> ReplicaReport {
    ReplicaReport {
        permit_id: vm.permit.id,
        replica: vm.replica,
        generation: vm.generation,
        sequence: 1,
        state: ReplicaState::Starting,
        exits: 0,
        restarts: 0,
        stop_evidence: None,
    }
}

fn report_vm(tx: &mut MemoryTransaction, vm: VmExecutionFixture, report: ReplicaReport) -> Applied {
    step(
        tx,
        actor_command(
            Actor::Node(vm.node),
            None,
            Mutation::ReportPermanent {
                object: vm.object,
                report,
            },
        ),
    )
}

fn update_vm(
    tx: &mut MemoryTransaction,
    work: PermanentWork,
    update: PermanentRunUpdate,
) -> Applied {
    step(
        tx,
        actor_command(
            Actor::Node(work.node()),
            None,
            Mutation::UpdatePermanentRun { work, update },
        ),
    )
}

#[test]
fn confirmed_vm_stop_retires_only_its_admission_and_is_idempotent() {
    let mut world = world();
    let vm = world.place(1);
    let other = world.place(2);
    let admission = admission_for(&vm);
    let id = admission.execution.execution_generation;
    let mut unrelated = admission_for(&other);
    unrelated.execution.execution_generation = Uuid::from_u128(0xc0_2002);
    let other_id = unrelated.execution.execution_generation;
    admit_vm(&mut world.tx, admission);
    admit_vm(&mut world.tx, unrelated);

    let stopped = ReplicaReport {
        state: ReplicaState::Stopped,
        stop_evidence: Some(StopEvidence::ExitConfirmed),
        ..vm_report(vm)
    };
    let applied = report_vm(&mut world.tx, vm, stopped.clone());
    assert_eq!(
        applied,
        Applied::Recorded {
            version: world.version(vm.object)
        }
    );
    let Some(Record::Resource(Resource::Permanent(value))) = world
        .tx
        .get(&RecordKey::Subject(Subject::Object(vm.object)))
        .unwrap()
    else {
        panic!("missing VM")
    };
    assert_eq!(value.observed, vec![stopped.clone()]);
    assert_eq!(lease_admission(&world.tx, id).unwrap(), None);
    assert_eq!(
        lease_admission(&world.tx, other_id).unwrap(),
        Some(unrelated)
    );

    // A fresh operation exercises duplicate-stop handling beyond receipt replay.
    let retry = report_vm(&mut world.tx, vm, stopped);
    assert_eq!(retry, applied);
    assert_eq!(world.version(vm.object), value.version);
    assert_eq!(lease_admission(&world.tx, id).unwrap(), None);
    assert_eq!(
        lease_admission(&world.tx, other_id).unwrap(),
        Some(unrelated)
    );

    // A different execution UUID cannot revive the stopped VM's permit.
    let mut reused_permit = admission;
    reused_permit.execution.execution_generation = Uuid::from_u128(0xc0_2003);
    assert_eq!(
        step(
            &mut world.tx,
            internal(Mutation::AdmitProtectedExecution {
                admission: reused_permit
            })
        ),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );

    // A current, unused permit cannot revive the retired execution UUID.
    let replacement = world.place(3);
    let replay = admission_for(&replacement);
    assert_eq!(replay.execution.execution_generation, id);
    assert_eq!(check(&world.tx, &replay), Ok(()));
    assert_eq!(
        step(
            &mut world.tx,
            internal(Mutation::AdmitProtectedExecution { admission: replay })
        ),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    assert_eq!(lease_admission(&world.tx, id).unwrap(), None);
}

#[test]
fn nonterminal_and_rejected_vm_reports_preserve_admission() {
    let mut world = world();
    let vm = world.place(1);
    let other = world.place(2);
    let admission = admission_for(&vm);
    let id = admission.execution.execution_generation;
    admit_vm(&mut world.tx, admission);

    let starting = vm_report(vm);
    let applied = report_vm(&mut world.tx, vm, starting.clone());
    let Applied::Resource(Resource::Permanent(value)) = applied else {
        panic!("start report refused: {applied:?}");
    };
    assert_eq!(value.observed, vec![starting.clone()]);
    assert_eq!(lease_admission(&world.tx, id).unwrap(), Some(admission));

    let stopped = ReplicaReport {
        state: ReplicaState::Stopped,
        stop_evidence: Some(StopEvidence::AbsenceConfirmed),
        ..starting
    };
    for (report, error) in [
        (stopped.clone(), ErrorCode::PermanentReportStale),
        (
            ReplicaReport {
                sequence: 2,
                ..stopped.clone()
            },
            ErrorCode::PermanentReportAuthority,
        ),
        (
            ReplicaReport {
                sequence: 2,
                generation: vm.generation + 1,
                ..stopped.clone()
            },
            ErrorCode::PermanentReportStale,
        ),
        (
            ReplicaReport {
                sequence: 2,
                permit_id: other.permit.id,
                ..stopped.clone()
            },
            ErrorCode::PermanentReportAuthority,
        ),
        (
            ReplicaReport {
                sequence: 2,
                stop_evidence: None,
                ..stopped
            },
            ErrorCode::InvalidRequest,
        ),
    ] {
        assert_eq!(
            report_vm(&mut world.tx, vm, report),
            Applied::Rejected(error)
        );
        assert_eq!(lease_admission(&world.tx, id).unwrap(), Some(admission));
    }
}

#[test]
fn vm_run_absence_retires_admission_when_it_projects_stopped() {
    let mut world = world();
    let vm = world.place(1);
    let work = vm.work();
    let admission = admission_for(&vm);
    let id = admission.execution.execution_generation;
    admit_vm(&mut world.tx, admission);

    assert_eq!(
        update_vm(
            &mut world.tx,
            work,
            PermanentRunUpdate::Track { retiring: false }
        ),
        Applied::Empty
    );
    assert_eq!(
        update_vm(
            &mut world.tx,
            work,
            PermanentRunUpdate::MarkDispatched {
                operation_id: Uuid::new_v4(),
                unstarted: true,
            },
        ),
        Applied::Empty
    );
    let absent = |sequence| {
        PermanentRunUpdate::Observe(PermanentObservation {
            sequence,
            exits: 0,
            restarts: 0,
            uncertain_if_live: true,
            state: PermanentObservationState::Absent,
        })
    };
    let live = update_vm(&mut world.tx, work, absent(1));
    let Applied::Resource(Resource::Permanent(value)) = live else {
        panic!("live absence report refused: {live:?}");
    };
    assert_eq!(
        value.observed,
        vec![ReplicaReport {
            state: ReplicaState::Uncertain,
            ..vm_report(vm)
        }]
    );
    assert_eq!(lease_admission(&world.tx, id).unwrap(), Some(admission));

    let tracking = update_vm(
        &mut world.tx,
        work,
        PermanentRunUpdate::Track { retiring: true },
    );
    let Applied::Resource(Resource::Permanent(tracked)) = tracking else {
        panic!("track refused: {tracking:?}")
    };
    assert_eq!(tracked.observed, value.observed);
    assert_eq!(lease_admission(&world.tx, id).unwrap(), Some(admission));
    let wrong = PermanentWork {
        replica: vm.replica + 1,
        ..work
    };
    for (work, observation, error) in [
        (work, absent(1), ErrorCode::PermanentReportStale),
        (wrong, absent(2), ErrorCode::PermanentReportAuthority),
    ] {
        assert_eq!(
            update_vm(&mut world.tx, work, observation),
            Applied::Rejected(error)
        );
        assert_eq!(lease_admission(&world.tx, id).unwrap(), Some(admission));
    }

    let retired = update_vm(&mut world.tx, work, absent(2));
    let Applied::Resource(Resource::Permanent(value)) = retired else {
        panic!("retiring absence report refused: {retired:?}");
    };
    assert_eq!(
        value.observed,
        vec![ReplicaReport {
            sequence: 2,
            state: ReplicaState::Stopped,
            stop_evidence: Some(StopEvidence::AbsenceConfirmed),
            ..vm_report(vm)
        }]
    );
    assert_eq!(lease_admission(&world.tx, id).unwrap(), None);

    assert_eq!(
        update_vm(&mut world.tx, work, PermanentRunUpdate::Cleaned),
        Applied::Empty
    );
    assert!(permanent::runs(&world.tx, vm.object).unwrap().is_empty());
    assert_eq!(lease_admission(&world.tx, id).unwrap(), None);
}

#[test]
fn cleaning_an_unobserved_admitted_vm_requires_absence_evidence() {
    let mut world = world();
    let vm = world.place(1);
    let work = vm.work();
    let admission = admission_for(&vm);
    let id = admission.execution.execution_generation;
    admit_vm(&mut world.tx, admission);

    assert_eq!(
        update_vm(
            &mut world.tx,
            work,
            PermanentRunUpdate::Track { retiring: true }
        ),
        Applied::Empty
    );
    assert_eq!(lease_admission(&world.tx, id).unwrap(), Some(admission));

    assert_eq!(
        update_vm(&mut world.tx, work, PermanentRunUpdate::Cleaned),
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    assert!(permanent::runs(&world.tx, vm.object)
        .unwrap()
        .contains_key(&work.permit.id));
    assert_eq!(lease_admission(&world.tx, id).unwrap(), Some(admission));

    let update = |execution| PermanentRunUpdate::AbandonVmStart {
        execution,
        start_challenge: Some(1),
    };
    let mut wrong = admission.execution;
    wrong.execution_generation = Uuid::new_v4();
    assert_eq!(
        update_vm(&mut world.tx, work, update(wrong)),
        Applied::Rejected(ErrorCode::PermanentReportAuthority)
    );
    assert_eq!(lease_admission(&world.tx, id).unwrap(), Some(admission));
    let mut dispatched = world.tx.clone();
    assert_eq!(
        update_vm(
            &mut dispatched,
            work,
            PermanentRunUpdate::MarkDispatched {
                operation_id: Uuid::new_v4(),
                unstarted: false,
            },
        ),
        Applied::Empty
    );
    assert_eq!(
        update_vm(&mut dispatched, work, update(admission.execution)),
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    assert_eq!(lease_admission(&dispatched, id).unwrap(), Some(admission));

    let Applied::Resource(Resource::Permanent(value)) =
        update_vm(&mut world.tx, work, update(admission.execution))
    else {
        panic!("abandoned start was not accepted");
    };
    assert_eq!(
        value.observed[0].stop_evidence,
        Some(StopEvidence::AbsenceConfirmed)
    );
    assert!(permanent::runs(&world.tx, vm.object).unwrap().is_empty());
    assert_eq!(lease_admission(&world.tx, id).unwrap(), None);
    assert_eq!(check(&world.tx, &admission), Err(LeaseRefusal::NotAdmitted));
}

#[test]
fn abandonment_accepts_the_initial_grant_but_refuses_a_later_renewal() {
    let mut world = world();
    let vm = world.place(1);
    let work = vm.work();
    let admission = admission_for(&vm);
    admit_vm(&mut world.tx, admission);

    let renewal = LeaseRenewal {
        execution: admission.execution,
        challenge: 1,
        sent_nanos: 10,
        roster: admission.roster,
        voter_keys_digest: admission.voter_keys_digest,
        duration_nanos: LEASE_DURATION_NS,
        term_floor: admission.admission.term,
        permit_id: admission.permit_id,
        admission: admission.admission,
        required_revocation: admission.required_revocation,
    };
    let renew = |tx: &mut MemoryTransaction, renewal| {
        assert_eq!(
            step(
                tx,
                internal(Mutation::RenewProtectedExecution {
                    renewal,
                    committing_term: admission.admission.term,
                })
            ),
            Applied::Empty
        );
    };
    renew(&mut world.tx, renewal);
    let update = PermanentRunUpdate::AbandonVmStart {
        execution: admission.execution,
        start_challenge: Some(renewal.challenge),
    };
    let mut lost_grant = world.tx.clone();
    assert!(matches!(
        update_vm(&mut lost_grant, work, update),
        Applied::Resource(Resource::Permanent(_))
    ));
    assert_eq!(
        lease_admission(&lost_grant, admission.execution.execution_generation).unwrap(),
        None
    );

    let later = LeaseRenewal {
        challenge: renewal.challenge + 1,
        sent_nanos: renewal.sent_nanos + 1,
        ..renewal
    };
    renew(&mut world.tx, later);
    assert_eq!(
        update_vm(&mut world.tx, work, update),
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    assert_eq!(
        lease_admission(&world.tx, admission.execution.execution_generation).unwrap(),
        Some(admission)
    );
    assert_eq!(check_lease_renewal(&world.tx, &later).unwrap(), Ok(()));
}

#[test]
fn abandonment_before_admission_closes_the_permit_to_a_delayed_request() {
    let mut world = world();
    let vm = world.place(1);
    let admission = admission_for(&vm);
    let update = PermanentRunUpdate::AbandonVmStart {
        execution: admission.execution,
        start_challenge: Some(1),
    };
    assert!(matches!(
        update_vm(&mut world.tx, vm.work(), update),
        Applied::Resource(Resource::Permanent(_))
    ));
    assert_eq!(check(&world.tx, &admission), Err(LeaseRefusal::NotAdmitted));
}

#[test]
fn abandonment_requires_the_committed_epoch() {
    let mut world = world();
    let vm = world.place(1);
    let mut execution = admission_for(&vm).execution;
    world
        .tx
        .put(RecordKey::InstallationEpoch, Record::InstallationEpoch(2))
        .unwrap();
    let update = |execution| PermanentRunUpdate::AbandonVmStart {
        execution,
        start_challenge: Some(1),
    };
    assert_eq!(
        update_vm(&mut world.tx, vm.work(), update(execution)),
        Applied::Rejected(ErrorCode::PermanentReportAuthority)
    );
    execution.epoch = 2;
    assert!(matches!(
        update_vm(&mut world.tx, vm.work(), update(execution)),
        Applied::Resource(Resource::Permanent(_))
    ));
}

fn ledger_revision(world: &World) -> Version {
    mutation::cluster_view::ledger(&OwnerView::reader(&world.tx), world.node.node_id)
        .unwrap()
        .revision
}

#[test]
fn execution_and_node_fences_retire_only_the_excluded_vm_admissions() {
    let mut world = world();
    let mut runs = Vec::new();
    for number in 1..=3 {
        let vm = world.place(number);
        let mut admission = admission_for(&vm);
        admission.execution.execution_generation = Uuid::from_u128(0xc0_4000 + number);
        admit_vm(&mut world.tx, admission);
        runs.push((vm, admission));
    }
    let actor = Actor::Node(world.node);
    let first = runs[0].0;
    let fence = |permit_id| {
        actor_command(
            actor,
            None,
            Mutation::FencePermanentExecution {
                object: first.object,
                replica: 0,
                permit_id,
            },
        )
    };
    assert_eq!(
        step(&mut world.tx, fence(runs[1].0.permit.id)),
        Applied::Rejected(ErrorCode::PermanentReportAuthority)
    );
    assert_eq!(
        lease_admission(&world.tx, runs[0].1.execution.execution_generation).unwrap(),
        Some(runs[0].1)
    );
    assert_eq!(step(&mut world.tx, fence(first.permit.id)), Applied::Empty);
    assert_eq!(step(&mut world.tx, fence(first.permit.id)), Applied::Empty);
    let hold = |expected_revision| {
        actor_command(
            actor,
            None,
            Mutation::SetPlacementHold {
                node: first.node,
                expected_revision,
                hold: PlacementHold {
                    fenced: true,
                    draining: false,
                },
            },
        )
    };
    let revision = ledger_revision(&world);
    assert!(matches!(
        step(&mut world.tx, hold(revision - 1)),
        Applied::Rejected(_)
    ));
    for (vm, admission) in &runs {
        assert_eq!(
            lease_admission(&world.tx, admission.execution.execution_generation).unwrap(),
            (vm.object != first.object).then_some(*admission)
        );
    }
    let result = step(&mut world.tx, hold(revision));
    assert!(!matches!(result, Applied::Rejected(_)), "{result:?}");
    for (vm, admission) in runs {
        assert_eq!(
            lease_admission(&world.tx, admission.execution.execution_generation).unwrap(),
            None
        );
        assert!(world
            .tx
            .get(&RecordKey::PermanentReservation(permanent_assignment(
                vm.object, vm.replica
            )))
            .unwrap()
            .is_none());
    }
}

#[test]
fn release_repairs_a_legacy_stop_without_changing_receipt_replay() {
    for fresh_stop in [true, false] {
        let mut world = world();
        let vm = world.place(1);
        let admission = admission_for(&vm);
        let id = admission.execution.execution_generation;
        admit_vm(&mut world.tx, admission);
        let ledger = world
            .tx
            .rows()
            .iter()
            .find(|(key, _)| matches!(key, RecordKey::LeaseAdmission(_)))
            .map(|(key, row)| (key.clone(), row.clone()))
            .unwrap();
        let actor = Actor::Node(vm.node);
        let report = ReplicaReport {
            state: ReplicaState::Stopped,
            stop_evidence: Some(StopEvidence::ExitConfirmed),
            ..vm_report(vm)
        };
        let stop = actor_command(
            actor,
            None,
            Mutation::ReportPermanent {
                object: vm.object,
                report: report.clone(),
            },
        );
        let unassign = |expected_revision| {
            actor_command(
                actor,
                None,
                Mutation::Unassign {
                    node: vm.node,
                    expected_revision,
                    workload_id: permanent_assignment(vm.object, vm.replica),
                },
            )
        };
        let revision = ledger_revision(&world);
        assert_eq!(
            step(&mut world.tx, unassign(revision)),
            Applied::Rejected(ErrorCode::PermanentBusy)
        );
        let result = step(&mut world.tx, stop.clone());
        assert!(matches!(result, Applied::Recorded { .. }));
        // Before VM retirement, the recorded stop and its receipt coexisted
        // with a live admission. A receipt replay must remain read-only.
        world.tx.put(ledger.0, ledger.1).unwrap();
        assert_eq!(step(&mut world.tx, stop), result);
        assert_eq!(lease_admission(&world.tx, id).unwrap(), Some(admission));
        if fresh_stop {
            assert_eq!(report_vm(&mut world.tx, vm, report), result);
            assert_eq!(lease_admission(&world.tx, id).unwrap(), None);
        }
        let released = step(&mut world.tx, unassign(revision));
        assert!(!matches!(released, Applied::Rejected(_)), "{released:?}");
        assert_eq!(lease_admission(&world.tx, id).unwrap(), None);
    }
}

#[test]
fn the_vm_view_stages_only_vm_records_as_compute() {
    let object = |resource_kind| Object {
        collection: Collection::Permanent {
            project: PROJECT,
            resource_kind,
        },
        id: Uuid::from_u128(0xc0_0010),
    };
    for kind in [PermanentKind::Service, PermanentKind::Route] {
        assert!(super::VmView::of(object(kind)).is_none(), "{kind:?}");
    }
    assert!(super::VmView::of(Object {
        collection: Collection::PermanentReconcile,
        id: Uuid::from_u128(0xc0_0010),
    })
    .is_none());

    let vm = object(PermanentKind::Vm);
    let view = super::VmView::of(vm).unwrap();
    let restart = PermanentRestart {
        generation: 2,
        attempts: 1,
        retry_at: Some(3),
    };
    let writes = [
        view.runs(None),
        view.restart(1, Some(restart)),
        view.restart(1, None),
        view.protection(Some(PermanentProtection::Local)),
    ]
    .map(scope::Staged::into_write);
    assert_eq!(
        writes,
        [
            (RecordKey::PermanentRuns(vm), Record::Pruned),
            (
                RecordKey::PermanentRestart(vm, 1),
                Record::PermanentRestart(restart)
            ),
            (RecordKey::PermanentRestart(vm, 1), Record::Pruned),
            (
                RecordKey::PermanentProtection(vm),
                Record::PermanentProtection(PermanentProtection::Local)
            ),
        ]
    );
    for (key, _) in &writes {
        assert_eq!(scope::key_owner(key), scope::Owner::Compute);
    }
}
