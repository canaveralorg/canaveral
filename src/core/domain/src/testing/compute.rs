//! A committed, placed virtual machine replica for protected lease tests.
//!
//! A protected `LeaseBinding::Vm` admission names a VM replica that the
//! cluster created, placed and granted a report permit. These builders give
//! the exact API and internal commands for that, in order, so every backend
//! test reaches the same committed state through real apply:
//!
//! 1. [`VmExecutionPlan::tenant`]: the owner creates an organisation and a
//!    project (skip it when the test already has one).
//! 2. [`VmExecutionPlan::create`]: the owner creates a Linux VM.
//! 3. [`VmExecutionPlan::assign`]: the controller places replica 0 on the
//!    host at the host's current capacity ledger revision.
//! 4. [`VmExecutionPlan::permit`]: the controller grants the host a Local
//!    report permit, which carries the reservation revision.
//!
//! The permit ID comes from the store, so [`VmExecutionPlan::placed`] builds
//! the fixture from the applied permit.

use crate::*;
use uuid::Uuid;

/// The resource generation a freshly created VM is at.
pub const VM_GENERATION: Version = 1;

/// The CPU a fixture VM reserves. A host needs at least this much permanent
/// budget.
pub const VM_CPU_MILLICORES: u64 = 10;

/// The committed facts a protected VM admission binds to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VmExecutionFixture {
    pub object: Object,
    pub replica: u16,
    pub workload_id: Uuid,
    pub permit: ReportPermit,
    pub generation: Version,
    pub node: NodeActor,
}

impl VmExecutionFixture {
    pub fn work(&self) -> PermanentWork {
        PermanentWork {
            object: self.object,
            replica: self.replica,
            permit: self.permit,
        }
    }
}

/// The commands that create one VM and place its replica 0 on `node`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VmExecutionPlan {
    pub object: Object,
    /// A session that owns the project.
    pub owner: Actor,
    /// An active control node that places and grants.
    pub controller: NodeActor,
    pub node: NodeActor,
    /// The host's inventory architecture.
    pub architecture: String,
    pub at: Timestamp,
}

/// The Linux VM object `id` in `project`.
pub fn vm_object(project: ProjectScope, id: Uuid) -> Object {
    Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Vm,
        },
        id,
    }
}

/// The smallest valid Linux VM for `architecture`.
pub fn vm_spec(architecture: &str) -> PermanentSpec {
    PermanentSpec {
        schema_version: 1,
        name: "protected-vm".into(),
        workload: PermanentConfig::Vm(VmSpec {
            architecture: architecture.into(),
            resources: Resources {
                cpu_millicores: VM_CPU_MILLICORES,
                ..Resources::default()
            },
            boot: VmBoot::Linux {
                image: ImageRef {
                    id: Uuid::from_u128(0x0f1c_0001),
                },
            },
            volumes: Vec::new(),
            secrets: Vec::new(),
        }),
    }
}

impl VmExecutionPlan {
    pub fn project(&self) -> ProjectScope {
        let Collection::Permanent { project, .. } = self.object.collection else {
            unreachable!("a VM plan names a permanent object");
        };
        project
    }

    /// The workload ID a protected execution of replica 0 carries.
    pub fn workload_id(&self) -> Uuid {
        permanent_assignment(self.object, 0)
    }

    /// The command with a stable operation per plan step, so a test can
    /// resend it after a lost reply and get the original receipt.
    fn command(&self, actor: Actor, step: u128, mutation: Mutation) -> Command {
        let id = Uuid::from_u128(self.object.id.as_u128() ^ (0x0f1c_u128 << 64 | step));
        Command::V2(CommandV2 {
            actor,
            at: self.at,
            operation: Some(Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }),
            if_match: None,
            mutation,
        })
    }

    /// The owner creates the plan's organisation and then its project.
    pub fn tenant(&self) -> [Command; 2] {
        let project = self.project();
        [
            self.command(
                self.owner,
                1,
                Mutation::CreateOrganisation {
                    organisation_id: project.organisation_id,
                    name: "Protected VMs".into(),
                    first_owner_id: Uuid::from_u128(project.organisation_id.as_u128() ^ 1),
                    setup: None,
                },
            ),
            self.command(
                self.owner,
                2,
                Mutation::CreateProject {
                    project,
                    name: "protected-vms".into(),
                    first_owner_id: Uuid::from_u128(project.project_id.as_u128() ^ 1),
                },
            ),
        ]
    }

    pub fn create(&self) -> Command {
        self.command(
            self.owner,
            3,
            Mutation::CreatePermanent {
                object: self.object,
                spec: Box::new(vm_spec(&self.architecture)),
                manager: PermanentManager::Direct,
            },
        )
    }

    /// `ledger_revision` is the host's current capacity ledger revision
    /// (`Node::cluster.ledger_revision`).
    pub fn assign(&self, ledger_revision: Version) -> Command {
        self.command(
            Actor::Node(self.controller),
            4,
            Mutation::AssignPermanent {
                object: self.object,
                replica: 0,
                generation: VM_GENERATION,
                node: self.node,
                expected_revision: ledger_revision,
            },
        )
    }

    pub fn permit(&self) -> Command {
        self.command(
            Actor::Node(self.controller),
            5,
            Mutation::PermitPermanentReport {
                object: self.object,
                replica: 0,
                generation: VM_GENERATION,
                node: self.node,
            },
        )
    }

    /// The fixture for the permit that [`Self::permit`] applied.
    pub fn placed(&self, permit: ReportPermit) -> VmExecutionFixture {
        assert_eq!(permit.node, self.node, "permit for another host");
        assert_eq!(
            permit.generation, VM_GENERATION,
            "permit for another generation"
        );
        assert_eq!(permit.protection, PermanentProtection::Local);
        assert!(
            permit.reservation_revision.is_some(),
            "permit without reservation"
        );
        VmExecutionFixture {
            object: self.object,
            replica: 0,
            workload_id: self.workload_id(),
            permit,
            generation: VM_GENERATION,
            node: self.node,
        }
    }
}
