//! A protected VM lease binds to the current, committed and placed replica
//! that holds the named permit. Every fixture reaches its state through real
//! apply; only the stale-permit and foreign-object cases write one record
//! directly to stand for state no single command produces.

use super::*;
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
    let Outcome::V1(applied) = crate::apply(tx, command).unwrap();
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
    .map(super::scope::Staged::into_write);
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
        assert_eq!(super::scope::key_owner(key), super::scope::Owner::Compute);
    }
}

#[test]
fn a_vm_exit_restarts_unless_it_names_a_container() {
    assert!(matches!(super::vm_exit_restarts(None), Ok(true)));
    assert!(matches!(
        super::vm_exit_restarts(Some(0)),
        Err(Failure::Rejected(ErrorCode::InvalidRequest))
    ));
}
