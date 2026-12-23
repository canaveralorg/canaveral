//! Characterisation of today's Identity policy: who may run each Identity
//! mutation and read, how foreign and missing tenants answer, what a receipt
//! replays after a revocation and which lease-key grants are stale. These
//! tests pin current behaviour so that moving the policy can prove it
//! changes nothing. A change to an expected table is a behaviour change.

use super::*;
use crate::store::MemoryTransaction;
use std::collections::{BTreeMap, BTreeSet};

const AT: Timestamp = 1_000;
const CONTROL: NodeActor = NodeActor {
    node_id: Uuid::from_u128(1),
    incarnation: 1,
};
const HOST: NodeActor = NodeActor {
    node_id: Uuid::from_u128(2),
    incarnation: 1,
};
const SECOND: NodeActor = NodeActor {
    node_id: Uuid::from_u128(3),
    incarnation: 1,
};

const ORGANISATION: Uuid = Uuid::from_u128(300);
const PROJECT: ProjectScope = ProjectScope {
    organisation_id: ORGANISATION,
    project_id: Uuid::from_u128(301),
};
/// A second project in the same organisation whose only member is the
/// owner, so that it can be deleted.
const EMPTY_PROJECT: ProjectScope = ProjectScope {
    organisation_id: ORGANISATION,
    project_id: Uuid::from_u128(302),
};
/// Created by the operator with a first-owner setup nobody redeemed.
const PENDING_ORGANISATION: Uuid = Uuid::from_u128(500);
const FOREIGN: Uuid = Uuid::from_u128(400);
const FOREIGN_PROJECT: ProjectScope = ProjectScope {
    organisation_id: FOREIGN,
    project_id: Uuid::from_u128(401),
};
const MISSING: Uuid = Uuid::from_u128(900);
const MISSING_PROJECT: ProjectScope = ProjectScope {
    organisation_id: MISSING,
    project_id: Uuid::from_u128(901),
};

// Organisation members of ORGANISATION, by role in the fixture.
const OWNER_SEAT: Uuid = Uuid::from_u128(310);
const MEMBER_SEAT: Uuid = Uuid::from_u128(311);
const VIEWER_SEAT: Uuid = Uuid::from_u128(312);
/// A redeemed member of the organisation with no project grant.
const OUTSIDER_SEAT: Uuid = Uuid::from_u128(313);
/// An unredeemed seat whose setup credential is the fixture's Setup actor.
const PENDING_SEAT: Uuid = Uuid::from_u128(314);
// Project members of PROJECT.
const OWNER_GRANT: Uuid = Uuid::from_u128(320);
const MEMBER_GRANT: Uuid = Uuid::from_u128(321);
const VIEWER_GRANT: Uuid = Uuid::from_u128(322);
const EMPTY_PROJECT_GRANT: Uuid = Uuid::from_u128(330);
const KEY: Uuid = Uuid::from_u128(340);
const FOREIGN_SEAT: Uuid = Uuid::from_u128(410);
const FOREIGN_GRANT: Uuid = Uuid::from_u128(420);
const FOREIGN_KEY: Uuid = Uuid::from_u128(430);

/// The running ephemeral lease the member submitted, for lease-key claims.
const LEASE: LeaseScope = LeaseScope {
    project: PROJECT,
    request_id: Uuid::from_u128(350),
    lease_id: Uuid::from_u128(351),
};

fn id(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

fn verifier(mark: u8) -> Verifier {
    serde_json::from_value(serde_json::to_value([mark; 32]).unwrap()).unwrap()
}

/// The store keeps whatever hash the daemon prepared; no test checks it.
fn password() -> PasswordHash {
    serde_json::from_value(serde_json::json!("$argon2id$fixture")).unwrap()
}

fn grant(mark: u8) -> SetupGrant {
    SetupGrant {
        id: id(1_000 + u128::from(mark)),
        verifier: verifier(mark),
        expires_at: AT + 1_000,
    }
}

fn inventory() -> NodeInventory {
    NodeInventory {
        platform: HostPlatform::Linux,
        architecture: "aarch64".into(),
        logical_cpus: 2,
        memory_bytes: 1_500,
        gpu_memory_bytes: Some(1_700),
        reported_at: AT,
        disk: Some(DiskInventory {
            total_bytes: 1_600,
            available_bytes: 1_600,
        }),
        os_name: None,
        os_version: None,
        virtualisation: None,
        health: None,
    }
}

fn cpu(millicores: u64) -> Resources {
    Resources {
        cpu_millicores: millicores,
        memory_bytes: 0,
        disk_bytes: 0,
        gpu_memory_bytes: 0,
    }
}

fn node(actor: NodeActor, control: bool, ephemeral: u64) -> Node {
    Node {
        id: actor.node_id,
        name: "Fixture node".into(),
        created_at: AT,
        version: 1,
        inventory: inventory(),
        cluster: Box::new(NodeCluster {
            roles: NodeRoles {
                control,
                host: if ephemeral == 0 {
                    BTreeSet::new()
                } else {
                    BTreeSet::from([HostRole::Vm])
                },
            },
            control_ca: None,
            budgets: NodeBudgets {
                volume_bytes: 0,
                permanent: cpu(200),
                ephemeral: cpu(ephemeral),
                headroom: cpu(100),
                failover_reserve: Some(cpu(150)),
            },
            identity: PublicNodeIdentity {
                mesh_public_key: format!("public-{}", actor.node_id),
                enrolment_public_key: None,
                certificate_fingerprint: Some(format!("cert-{}", actor.node_id)),
                certificate_issuer: None,
                endpoints: vec![],
                revision: 1,
            },
            ..NodeCluster::default()
        }),
    }
}

fn put_node(tx: &mut MemoryTransaction, value: Node) {
    tx.put(
        RecordKey::Subject(Subject::Object(obj(Collection::Nodes, value.id))),
        Record::Resource(Resource::Node(value)),
    )
    .unwrap();
}

fn sandbox() -> EphemeralSpec {
    EphemeralSpec {
        kind: EphemeralKind::LinuxSandbox,
        image: "fixture:1".into(),
        image_source: ImageSource::Installation,
        architecture: "aarch64".into(),
        workload_kind: WorkloadKind::General,
        resources: cpu(300),
        duration_seconds: 100,
        access: BTreeSet::new(),
        priority: 1,
        preemptible: false,
        queue_deadline: AT + 500,
    }
}

/// Applies a command, then checks every state invariant.
fn apply(tx: &mut MemoryTransaction, command: Command) -> Applied {
    let outcome = super::apply(tx, command).unwrap();
    super::assert_invariants(tx, &outcome);
    let Outcome::V1(applied) = outcome;
    applied
}

fn command(actor: Actor, seq: u64, version: Option<Version>, mutation: Mutation) -> CommandV2 {
    CommandV2 {
        actor,
        at: AT,
        if_match: version,
        operation: Some(Operation {
            id: id(u128::from(seq)),
            fingerprint: Fingerprint::of(&seq.to_be_bytes()),
        }),
        mutation,
    }
}

fn run(tx: &mut MemoryTransaction, command: CommandV2) -> Applied {
    apply(tx, Command::V2(command))
}

fn read_as(tx: &impl Reader, actor: Actor, kind: QueryKind) -> Result<View, ErrorCode> {
    read_view(
        tx,
        Query {
            actor,
            at: AT,
            kind,
        },
    )
    .unwrap()
    .map(|view| view.value)
}

fn outcome(applied: &Applied) -> Result<(), ErrorCode> {
    match applied {
        Applied::Rejected(code) => Err(*code),
        _ => Ok(()),
    }
}

/// A matrix cell: `ok`, the HTTP status of the three access refusals
/// (`401` unauthenticated, `403` forbidden, `404` not found), `cred` for
/// invalid credentials, `dup` for already exists, or another refusal's wire
/// code.
fn cell(result: Result<(), ErrorCode>) -> &'static str {
    match result {
        Ok(()) => "ok",
        Err(ErrorCode::Unauthenticated) => "401",
        Err(ErrorCode::Forbidden) => "403",
        Err(ErrorCode::NotFound) => "404",
        Err(ErrorCode::InvalidCredentials) => "cred",
        Err(ErrorCode::AlreadyExists) => "dup",
        Err(code) => code.code(),
    }
}

fn version_of(tx: &impl Reader, object: Object) -> Version {
    match object_resource(tx, object).unwrap() {
        Some(value) => value.version(),
        None => panic!("missing fixture object {object:?}"),
    }
}

fn seat(organisation_id: Uuid, member: Uuid) -> Object {
    obj(Collection::OrganisationMembers { organisation_id }, member)
}

fn project_grant(project: ProjectScope, member: Uuid) -> Object {
    obj(Collection::ProjectMembers { project }, member)
}

fn key_object(project: ProjectScope, key: Uuid) -> Object {
    obj(Collection::ProjectKeys { project }, key)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Who {
    Operator,
    Owner,
    Member,
    Viewer,
    Key,
    Node,
    Setup,
    Anonymous,
    Revoked,
    Foreign,
    Internal,
}

impl Who {
    const ALL: [Self; 11] = [
        Self::Operator,
        Self::Owner,
        Self::Member,
        Self::Viewer,
        Self::Key,
        Self::Node,
        Self::Setup,
        Self::Anonymous,
        Self::Revoked,
        Self::Foreign,
        Self::Internal,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Owner => "owner",
            Self::Member => "member",
            Self::Viewer => "viewer",
            Self::Key => "key",
            Self::Node => "node",
            Self::Setup => "setup",
            Self::Anonymous => "anonymous",
            Self::Revoked => "revoked",
            Self::Foreign => "foreign",
            Self::Internal => "internal",
        }
    }
}

/// An installation built through the public commands: an operator, one
/// organisation with an owner, a member, a viewer, an outsider and a pending
/// seat, a project with a key and a running ephemeral lease the member
/// submitted, an organisation whose first owner never redeemed, and a foreign
/// organisation with its own owner, project and key.
struct World {
    tx: MemoryTransaction,
    actors: BTreeMap<Who, Actor>,
    accounts: BTreeMap<Who, Uuid>,
    /// The generation of the member's running request.
    generation: u64,
    seq: u64,
}

impl World {
    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn send(&mut self, actor: Actor, version: Option<Version>, mutation: Mutation) -> Applied {
        let seq = self.next();
        let applied = run(&mut self.tx, command(actor, seq, version, mutation.clone()));
        assert!(
            !matches!(applied, Applied::Rejected(_)),
            "fixture command {mutation:?} refused: {applied:?}"
        );
        applied
    }

    fn actor(&self, who: Who) -> Actor {
        self.actors[&who]
    }

    /// Redeems `setup` for a new account and signs it in.
    fn redeem(&mut self, setup: &SetupGrant, session: u8) -> (Actor, Uuid) {
        let account_id = setup.verifier.setup_account_id();
        self.send(
            Actor::Setup(setup.verifier),
            None,
            Mutation::RedeemSetup {
                account_id,
                display_name: format!("Account {session}"),
                password: password(),
            },
        );
        (self.sign_in(account_id, session), account_id)
    }

    fn sign_in(&mut self, account_id: Uuid, session: u8) -> Actor {
        let Applied::Session(_) = self.send(
            Actor::Internal,
            None,
            Mutation::SignIn {
                account_id,
                checked_version: 1,
                session_id: id(2_000 + u128::from(session)),
                verifier: verifier(session),
                expires_at: AT + 10_000,
            },
        ) else {
            panic!("sign-in returned no session");
        };
        Actor::Session(verifier(session))
    }

    fn create_seat(&mut self, owner: Actor, member: Uuid, role: OrganisationRole, setup: u8) {
        self.send(
            owner,
            None,
            Mutation::CreateOrganisationMember {
                organisation_id: ORGANISATION,
                member_id: member,
                role,
                setup: grant(setup),
            },
        );
    }

    fn grant_project(&mut self, owner: Actor, member: Uuid, seat: Uuid, role: ProjectRole) {
        self.send(
            owner,
            None,
            Mutation::CreateProjectMember {
                project: PROJECT,
                member_id: member,
                organisation_member_id: seat,
                role,
            },
        );
    }

    /// Submits, admits and readies a request for `actor`, then returns the
    /// request's generation.
    fn running_lease(&mut self, actor: Actor, scope: LeaseScope) -> u64 {
        self.send(
            actor,
            None,
            Mutation::SubmitEphemeral {
                project: scope.project,
                request_id: scope.request_id,
                spec: sandbox(),
            },
        );
        let Ok(View::EphemeralAdmission(Some(expected))) = read_as(
            &self.tx,
            Actor::Node(CONTROL),
            QueryKind::PlanEphemeralAdmission,
        ) else {
            panic!("no admission for the fixture lease");
        };
        self.send(
            Actor::Node(CONTROL),
            None,
            Mutation::AdmitEphemeral {
                expected,
                lease_id: scope.lease_id,
            },
        );
        let generation = request(&self.tx, scope).generation;
        self.send(
            Actor::Node(HOST),
            None,
            Mutation::ReadyEphemeral {
                project: scope.project,
                request_id: scope.request_id,
                generation,
                lease_id: scope.lease_id,
            },
        );
        generation
    }
}

fn request(tx: &impl Reader, scope: LeaseScope) -> EphemeralRequest {
    let object = obj(
        Collection::Ephemeral {
            project: scope.project,
        },
        scope.request_id,
    );
    match object_resource(tx, object).unwrap() {
        Some(Resource::Ephemeral(value)) => *value,
        other => panic!("no ephemeral request: {other:?}"),
    }
}

fn world() -> World {
    let mut world = World {
        tx: MemoryTransaction::default(),
        actors: BTreeMap::new(),
        accounts: BTreeMap::new(),
        generation: 0,
        seq: 0,
    };
    let bootstrap = grant(1);
    world.send(
        Actor::Internal,
        None,
        Mutation::Initialise {
            control_only: false,
            lab_loss_timing: false,
            protected_host_failover: false,
            installation_id: id(90),
            node_id: CONTROL.node_id,
            installation_name: "Fixture installation".into(),
            node_name: "Fixture node".into(),
            inventory: inventory(),
            operator_setup: bootstrap.clone(),
        },
    );
    put_node(&mut world.tx, node(CONTROL, true, 0));
    put_node(&mut world.tx, node(HOST, false, 1_000));
    put_node(&mut world.tx, node(SECOND, false, 0));
    let (operator, operator_id) = world.redeem(&bootstrap, 1);

    let first_owner = grant(2);
    world.send(
        operator,
        None,
        Mutation::CreateOrganisation {
            organisation_id: ORGANISATION,
            name: "Fixture organisation".into(),
            first_owner_id: OWNER_SEAT,
            setup: Some(first_owner.clone()),
        },
    );
    let (owner, owner_id) = world.redeem(&first_owner, 2);
    for (project, first_owner_id) in [(PROJECT, OWNER_GRANT), (EMPTY_PROJECT, EMPTY_PROJECT_GRANT)]
    {
        world.send(
            owner,
            None,
            Mutation::CreateProject {
                project,
                name: "Fixture project".into(),
                first_owner_id,
            },
        );
    }
    world.create_seat(owner, MEMBER_SEAT, OrganisationRole::Member, 3);
    world.create_seat(owner, VIEWER_SEAT, OrganisationRole::Member, 4);
    world.create_seat(owner, OUTSIDER_SEAT, OrganisationRole::Member, 5);
    world.create_seat(owner, PENDING_SEAT, OrganisationRole::Member, 6);
    let (member, member_id) = world.redeem(&grant(3), 3);
    let (viewer, viewer_id) = world.redeem(&grant(4), 4);
    let (_, outsider_id) = world.redeem(&grant(5), 5);
    world.grant_project(owner, MEMBER_GRANT, MEMBER_SEAT, ProjectRole::Member);
    world.grant_project(owner, VIEWER_GRANT, VIEWER_SEAT, ProjectRole::Viewer);
    world.send(
        owner,
        None,
        Mutation::CreateProjectKey {
            project: PROJECT,
            key_id: KEY,
            name: "Fixture key".into(),
            actions: vec![
                KeyAction::ProjectRead,
                KeyAction::EphemeralUse,
                KeyAction::PermanentWrite,
            ],
            verifier: verifier(7),
        },
    );
    // A session that has been signed out.
    let revoked = world.sign_in(outsider_id, 8);
    world.send(revoked, None, Mutation::SignOut);

    world.send(
        operator,
        None,
        Mutation::CreateOrganisation {
            organisation_id: PENDING_ORGANISATION,
            name: "Pending organisation".into(),
            first_owner_id: id(510),
            setup: Some(grant(9)),
        },
    );
    let foreign_owner = grant(10);
    world.send(
        operator,
        None,
        Mutation::CreateOrganisation {
            organisation_id: FOREIGN,
            name: "Foreign organisation".into(),
            first_owner_id: FOREIGN_SEAT,
            setup: Some(foreign_owner.clone()),
        },
    );
    let (foreign, foreign_id) = world.redeem(&foreign_owner, 10);
    world.send(
        foreign,
        None,
        Mutation::CreateProject {
            project: FOREIGN_PROJECT,
            name: "Foreign project".into(),
            first_owner_id: FOREIGN_GRANT,
        },
    );
    world.send(
        foreign,
        None,
        Mutation::CreateProjectKey {
            project: FOREIGN_PROJECT,
            key_id: FOREIGN_KEY,
            name: "Foreign key".into(),
            actions: vec![KeyAction::ProjectRead],
            verifier: verifier(11),
        },
    );
    world.generation = world.running_lease(member, LEASE);

    world.actors = BTreeMap::from([
        (Who::Operator, operator),
        (Who::Owner, owner),
        (Who::Member, member),
        (Who::Viewer, viewer),
        (Who::Key, Actor::ProjectKey(verifier(7))),
        (Who::Node, Actor::Node(HOST)),
        (Who::Setup, Actor::Setup(grant(6).verifier)),
        (Who::Anonymous, Actor::Anonymous),
        (Who::Revoked, revoked),
        (Who::Foreign, foreign),
        (Who::Internal, Actor::Internal),
    ]);
    world.accounts = BTreeMap::from([
        (Who::Operator, operator_id),
        (Who::Owner, owner_id),
        (Who::Member, member_id),
        (Who::Viewer, viewer_id),
        (Who::Foreign, foreign_id),
    ]);
    world
}

/// Renders a matrix with one row per case and one column per actor.
fn render(rows: &[(&str, Vec<&str>)]) -> String {
    let mut out = String::new();
    let header: Vec<&str> = Who::ALL.iter().map(|who| who.label()).collect();
    for (label, cells) in std::iter::once(&("case", header)).chain(rows) {
        out.push_str(label);
        for cell in cells {
            out.push(' ');
            out.push_str(cell);
        }
        out.push('\n');
    }
    out
}

/// Compares two matrices cell by cell, ignoring alignment.
fn assert_matrix(actual: &str, expected: &str) {
    let normalise = |text: &str| -> Vec<Vec<String>> {
        text.lines()
            .map(|line| {
                line.split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .filter(|cells| !cells.is_empty())
            .collect()
    };
    assert!(
        normalise(actual) == normalise(expected),
        "matrix changed; actual:\n{actual}"
    );
}

fn mutation_rows(world: &World) -> Vec<(&'static str, Mutation, Option<Version>)> {
    let tx = &world.tx;
    // The audit row of the pending seat's setup credential.
    let setup_audit = obj(
        Collection::SetupCredentials {
            organisation_id: ORGANISATION,
        },
        grant(6).id,
    );
    vec![
        (
            "create-organisation",
            Mutation::CreateOrganisation {
                organisation_id: id(600),
                name: "New organisation".into(),
                first_owner_id: id(601),
                setup: Some(grant(60)),
            },
            None,
        ),
        (
            "edit-organisation",
            Mutation::EditOrganisation {
                organisation_id: ORGANISATION,
                state: OrganisationState::Disabled,
            },
            Some(version_of(tx, obj(Collection::Organisations, ORGANISATION))),
        ),
        (
            "create-organisation-member",
            Mutation::CreateOrganisationMember {
                organisation_id: ORGANISATION,
                member_id: id(602),
                role: OrganisationRole::Member,
                setup: grant(61),
            },
            None,
        ),
        (
            "edit-organisation-member",
            Mutation::EditOrganisationMember {
                organisation_id: ORGANISATION,
                member_id: MEMBER_SEAT,
                role: OrganisationRole::Owner,
            },
            Some(version_of(tx, seat(ORGANISATION, MEMBER_SEAT))),
        ),
        (
            "issue-setup",
            Mutation::IssueSetup {
                organisation_id: ORGANISATION,
                member_id: PENDING_SEAT,
                setup: grant(62),
                note: None,
            },
            None,
        ),
        (
            "issue-first-owner-setup",
            Mutation::IssueFirstOwnerSetup {
                organisation_id: PENDING_ORGANISATION,
                setup: grant(63),
                note: None,
            },
            None,
        ),
        (
            "create-project",
            Mutation::CreateProject {
                project: ProjectScope {
                    organisation_id: ORGANISATION,
                    project_id: id(603),
                },
                name: "New project".into(),
                first_owner_id: id(604),
            },
            None,
        ),
        (
            "edit-project",
            Mutation::EditProject {
                project: PROJECT,
                name: "Renamed project".into(),
            },
            Some(version_of(tx, project_object(PROJECT))),
        ),
        (
            "create-project-member",
            Mutation::CreateProjectMember {
                project: PROJECT,
                member_id: id(605),
                organisation_member_id: OUTSIDER_SEAT,
                role: ProjectRole::Member,
            },
            None,
        ),
        (
            "edit-project-member",
            Mutation::EditProjectMember {
                project: PROJECT,
                member_id: MEMBER_GRANT,
                role: ProjectRole::Viewer,
            },
            Some(version_of(tx, project_grant(PROJECT, MEMBER_GRANT))),
        ),
        (
            "create-project-key",
            Mutation::CreateProjectKey {
                project: PROJECT,
                key_id: id(606),
                name: "New key".into(),
                actions: vec![KeyAction::ProjectRead],
                verifier: verifier(64),
            },
            None,
        ),
        (
            "delete-project",
            Mutation::Delete {
                object: project_object(EMPTY_PROJECT),
            },
            Some(version_of(tx, project_object(EMPTY_PROJECT))),
        ),
        (
            "delete-organisation-member",
            Mutation::Delete {
                object: seat(ORGANISATION, OUTSIDER_SEAT),
            },
            Some(version_of(tx, seat(ORGANISATION, OUTSIDER_SEAT))),
        ),
        (
            "delete-project-member",
            Mutation::Delete {
                object: project_grant(PROJECT, VIEWER_GRANT),
            },
            Some(version_of(tx, project_grant(PROJECT, VIEWER_GRANT))),
        ),
        (
            "delete-project-key",
            Mutation::Delete {
                object: key_object(PROJECT, KEY),
            },
            Some(version_of(tx, key_object(PROJECT, KEY))),
        ),
        (
            "delete-organisation",
            Mutation::Delete {
                object: obj(Collection::Organisations, ORGANISATION),
            },
            Some(version_of(tx, obj(Collection::Organisations, ORGANISATION))),
        ),
        (
            "delete-setup-audit",
            Mutation::Delete {
                object: setup_audit,
            },
            Some(version_of(tx, setup_audit)),
        ),
        (
            "edit-me",
            Mutation::EditMe {
                display_name: "Renamed account".into(),
            },
            Some(1),
        ),
        (
            "redeem-setup",
            Mutation::RedeemSetup {
                account_id: grant(6).verifier.setup_account_id(),
                display_name: "Redeemed account".into(),
                password: password(),
            },
            None,
        ),
        (
            "accept-setup",
            Mutation::AcceptSetup {
                verifier: grant(6).verifier,
            },
            None,
        ),
        (
            "sign-in",
            Mutation::SignIn {
                account_id: world.accounts[&Who::Owner],
                checked_version: 1,
                session_id: id(607),
                verifier: verifier(65),
                expires_at: AT + 100,
            },
            None,
        ),
        ("sign-out", Mutation::SignOut, None),
        (
            "issue-lease-key",
            Mutation::IssueLeaseKey {
                scope: LEASE,
                generation: world.generation,
                previous: None,
                verifier: verifier(66),
            },
            None,
        ),
    ]
}

/// Each cell is the outcome of one command from one actor against a fresh
/// copy of the world. See [`cell`] for the notation.
const MUTATION_MATRIX: &str = "
case                        operator  owner  member  viewer  key   node  setup  anonymous  revoked  foreign  internal
create-organisation         ok        403    403     403     403   401   401    401        401      403      403
edit-organisation           ok        403    403     403     404   401   401    401        401      404      404
create-organisation-member  403       ok     403     403     404   401   401    401        401      404      404
edit-organisation-member    404       ok     404     404     404   401   401    401        401      404      404
issue-setup                 404       ok     404     404     404   401   401    401        401      404      404
issue-first-owner-setup     ok        404    404     404     404   401   401    401        401      404      404
create-project              403       ok     403     403     404   401   401    401        401      404      404
edit-project                404       ok     403     403     403   401   401    401        401      404      404
create-project-member       404       ok     403     403     403   401   401    401        401      404      404
edit-project-member         404       ok     404     404     404   401   401    401        401      404      404
create-project-key          404       ok     403     403     403   401   401    401        401      404      404
delete-project              404       ok     404     404     404   401   401    401        401      404      404
delete-organisation-member  404       ok     404     404     404   401   401    401        401      404      404
delete-project-member       404       ok     404     404     404   401   401    401        401      404      404
delete-project-key          404       ok     404     404     404   401   401    401        401      404      404
delete-organisation         404       404    404     404     404   404   404    404        404      404      404
delete-setup-audit          404       404    404     404     404   404   404    404        404      404      404
edit-me                     ok        ok     ok      ok      403   401   401    401        401      ok       403
redeem-setup                cred      cred   cred    cred    cred  cred  ok     cred       cred     cred     cred
accept-setup                ok        dup    dup     dup     cred  cred  cred   cred       cred     ok       cred
sign-in                     403       403    403     403     403   401   401    401        401      403      ok
sign-out                    ok        ok     ok      ok      403   401   401    401        401      ok       403
issue-lease-key             404       404    ok      403     404   401   401    401        401      404      404
";

#[test]
fn identity_mutation_matrix_for_every_actor() {
    let base = world();
    let mut rows = Vec::new();
    for (label, mutation, version) in mutation_rows(&base) {
        let cells = Who::ALL
            .iter()
            .map(|&who| {
                let mut tx = base.tx.clone();
                let applied = run(
                    &mut tx,
                    command(base.actor(who), 10_000, version, mutation.clone()),
                );
                cell(outcome(&applied))
            })
            .collect();
        rows.push((label, cells));
    }
    assert_matrix(&render(&rows), MUTATION_MATRIX);
}

enum Case {
    Command(Mutation),
    Read(QueryKind),
}

/// The same Identity commands and reads aimed at `organisation_id` and
/// `project`, naming the foreign fixture's seat, grant, key and setup IDs.
/// Versions are the foreign objects' current ones, so a missing target
/// differs from a foreign one only in its parent.
fn tenant_cases(
    world: &World,
    organisation_id: Uuid,
    project: ProjectScope,
) -> Vec<(&'static str, Case, Option<Version>)> {
    let tx = &world.tx;
    let foreign_seat = seat(FOREIGN, FOREIGN_SEAT);
    let foreign_grant = project_grant(FOREIGN_PROJECT, FOREIGN_GRANT);
    let foreign_key = key_object(FOREIGN_PROJECT, FOREIGN_KEY);
    let get = |object| Case::Read(QueryKind::Get(Subject::Object(object)));
    let list = |collection| {
        Case::Read(QueryKind::List {
            collection,
            after: None,
            limit: 10,
        })
    };
    vec![
        (
            "edit-organisation",
            Case::Command(Mutation::EditOrganisation {
                organisation_id,
                state: OrganisationState::Disabled,
            }),
            Some(version_of(tx, obj(Collection::Organisations, FOREIGN))),
        ),
        (
            "create-organisation-member",
            Case::Command(Mutation::CreateOrganisationMember {
                organisation_id,
                member_id: id(700),
                role: OrganisationRole::Member,
                setup: grant(70),
            }),
            None,
        ),
        (
            "edit-organisation-member",
            Case::Command(Mutation::EditOrganisationMember {
                organisation_id,
                member_id: FOREIGN_SEAT,
                role: OrganisationRole::Member,
            }),
            Some(version_of(tx, foreign_seat)),
        ),
        (
            "issue-setup",
            Case::Command(Mutation::IssueSetup {
                organisation_id,
                member_id: FOREIGN_SEAT,
                setup: grant(71),
                note: None,
            }),
            None,
        ),
        (
            "issue-first-owner-setup",
            Case::Command(Mutation::IssueFirstOwnerSetup {
                organisation_id,
                setup: grant(72),
                note: None,
            }),
            None,
        ),
        (
            "create-project",
            Case::Command(Mutation::CreateProject {
                project: ProjectScope {
                    organisation_id,
                    project_id: id(701),
                },
                name: "Probe".into(),
                first_owner_id: id(702),
            }),
            None,
        ),
        (
            "edit-project",
            Case::Command(Mutation::EditProject {
                project,
                name: "Probe".into(),
            }),
            Some(version_of(tx, project_object(FOREIGN_PROJECT))),
        ),
        (
            "create-project-member",
            Case::Command(Mutation::CreateProjectMember {
                project,
                member_id: id(703),
                organisation_member_id: FOREIGN_SEAT,
                role: ProjectRole::Member,
            }),
            None,
        ),
        (
            "edit-project-member",
            Case::Command(Mutation::EditProjectMember {
                project,
                member_id: FOREIGN_GRANT,
                role: ProjectRole::Owner,
            }),
            Some(version_of(tx, foreign_grant)),
        ),
        (
            "create-project-key",
            Case::Command(Mutation::CreateProjectKey {
                project,
                key_id: id(704),
                name: "Probe".into(),
                actions: vec![KeyAction::ProjectRead],
                verifier: verifier(73),
            }),
            None,
        ),
        (
            "delete-project",
            Case::Command(Mutation::Delete {
                object: project_object(project),
            }),
            Some(version_of(tx, project_object(FOREIGN_PROJECT))),
        ),
        (
            "delete-organisation-member",
            Case::Command(Mutation::Delete {
                object: seat(organisation_id, FOREIGN_SEAT),
            }),
            Some(version_of(tx, foreign_seat)),
        ),
        (
            "delete-project-member",
            Case::Command(Mutation::Delete {
                object: project_grant(project, FOREIGN_GRANT),
            }),
            Some(version_of(tx, foreign_grant)),
        ),
        (
            "delete-project-key",
            Case::Command(Mutation::Delete {
                object: key_object(project, FOREIGN_KEY),
            }),
            Some(version_of(tx, foreign_key)),
        ),
        (
            "issue-lease-key",
            Case::Command(Mutation::IssueLeaseKey {
                scope: LeaseScope { project, ..LEASE },
                generation: world.generation,
                previous: None,
                verifier: verifier(74),
            }),
            None,
        ),
        (
            "get-organisation",
            get(obj(Collection::Organisations, organisation_id)),
            None,
        ),
        (
            "get-organisation-member",
            get(seat(organisation_id, FOREIGN_SEAT)),
            None,
        ),
        (
            "get-setup-audit",
            get(obj(
                Collection::SetupCredentials { organisation_id },
                grant(10).id,
            )),
            None,
        ),
        ("get-project", get(project_object(project)), None),
        (
            "get-project-member",
            get(project_grant(project, FOREIGN_GRANT)),
            None,
        ),
        (
            "get-project-key",
            get(key_object(project, FOREIGN_KEY)),
            None,
        ),
        (
            "list-organisation-members",
            list(Collection::OrganisationMembers { organisation_id }),
            None,
        ),
        (
            "list-projects",
            list(Collection::Projects { organisation_id }),
            None,
        ),
        (
            "list-project-members",
            list(Collection::ProjectMembers { project }),
            None,
        ),
        (
            "list-project-keys",
            list(Collection::ProjectKeys { project }),
            None,
        ),
        (
            "grant-candidates",
            Case::Read(QueryKind::GrantCandidates {
                project,
                after: None,
                limit: 10,
            }),
            None,
        ),
        (
            "lease-key-previous",
            Case::Read(QueryKind::LeaseKeyPrevious {
                scope: LeaseScope { project, ..LEASE },
            }),
            None,
        ),
    ]
}

fn attempt(
    tx: &MemoryTransaction,
    actor: Actor,
    case: &Case,
    version: Option<Version>,
) -> Result<(), ErrorCode> {
    match case {
        Case::Command(mutation) => {
            let mut tx = tx.clone();
            outcome(&run(
                &mut tx,
                command(actor, 10_000, version, mutation.clone()),
            ))
        }
        Case::Read(kind) => read_as(tx, actor, kind.clone()).map(|_| ()),
    }
}

#[test]
fn foreign_and_missing_tenants_are_indistinguishable() {
    let world = world();
    let foreign = tenant_cases(&world, FOREIGN, FOREIGN_PROJECT);
    let missing = tenant_cases(&world, MISSING, MISSING_PROJECT);
    let mut distinguishable = Vec::new();
    for who in Who::ALL {
        // The foreign organisation is this actor's own.
        if who == Who::Foreign {
            continue;
        }
        let actor = world.actor(who);
        for ((label, there, version), (_, absent, _)) in foreign.iter().zip(&missing) {
            let there = attempt(&world.tx, actor, there, *version);
            let absent = attempt(&world.tx, actor, absent, *version);
            if there == absent {
                // The API answers both with the same problem document.
                let problem = |result: Result<(), ErrorCode>| {
                    result
                        .err()
                        .map(|code| serde_json::to_vec(&Problem::from(code)).unwrap())
                };
                assert_eq!(problem(there), problem(absent), "{who:?} {label}");
                assert!(there.is_err(), "{who:?} {label} reached a foreign tenant");
            } else {
                distinguishable.push(format!(
                    "{} {label} {} {}",
                    who.label(),
                    cell(there),
                    cell(absent)
                ));
            }
        }
    }
    // Only an operator, who administers every organisation, can tell a
    // foreign organisation from a missing one. Nobody can tell a foreign
    // project, member, key or lease from a missing one.
    assert_eq!(
        distinguishable,
        [
            "operator edit-organisation ok 404",
            "operator create-organisation-member 403 404",
            "operator issue-first-owner-setup first_owner_setup_complete 404",
            "operator create-project 403 404",
            "operator get-organisation ok 404",
            "operator list-organisation-members 403 404",
            "operator list-projects 403 404",
        ]
    );
}

#[test]
fn receipts_replay_after_their_target_is_revoked_but_not_after_the_actor_is() {
    let mut world = world();
    let owner = world.actor(Who::Owner);
    let member = world.actor(Who::Member);
    let replay = |tx: &MemoryTransaction, command: &CommandV2| {
        read_as(
            tx,
            command.actor,
            QueryKind::Replay(Box::new(command.clone())),
        )
    };

    // A project key deleted after it was created: the create replays its
    // recorded reply and does not create the key again.
    let key = key_object(PROJECT, id(800));
    let create_key = command(
        owner,
        801,
        None,
        Mutation::CreateProjectKey {
            project: PROJECT,
            key_id: key.id,
            name: "Revoked key".into(),
            actions: vec![KeyAction::ProjectRead],
            verifier: verifier(80),
        },
    );
    let created = run(&mut world.tx, create_key.clone());
    assert!(matches!(
        created,
        Applied::Resource(Resource::ProjectKey(_))
    ));
    world.send(owner, Some(1), Mutation::Delete { object: key });
    assert_eq!(
        read_as(&world.tx, Actor::ProjectKey(verifier(80)), QueryKind::Me),
        Err(ErrorCode::Unauthenticated)
    );
    assert_eq!(run(&mut world.tx, create_key.clone()), created);
    assert_eq!(object_resource(&world.tx, key).unwrap(), None);
    assert_eq!(
        replay(&world.tx, &create_key),
        Ok(View::Replay(Some(created.into())))
    );
    // Another operation with the same body is new work and is refused.
    let mut again = create_key.clone();
    again.operation.as_mut().unwrap().id = id(802);
    assert_eq!(
        run(&mut world.tx, again),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );

    // A setup credential revoked by deleting its seat: the issue replays.
    let pending = seat(ORGANISATION, PENDING_SEAT);
    let issue = command(
        owner,
        803,
        None,
        Mutation::IssueSetup {
            organisation_id: ORGANISATION,
            member_id: PENDING_SEAT,
            setup: grant(81),
            note: None,
        },
    );
    assert_eq!(run(&mut world.tx, issue.clone()), Applied::Empty);
    let version = version_of(&world.tx, pending);
    world.send(owner, Some(version), Mutation::Delete { object: pending });
    assert_eq!(
        read_as(
            &world.tx,
            Actor::Setup(grant(81).verifier),
            QueryKind::CheckSetup
        ),
        Err(ErrorCode::InvalidCredentials)
    );
    assert_eq!(run(&mut world.tx, issue.clone()), Applied::Empty);
    assert_eq!(
        replay(&world.tx, &issue),
        Ok(View::Replay(Some(Applied::Empty.into())))
    );

    // An actor who loses the role the command needed: the retry is judged
    // as new work and refused before its receipt is read.
    let promote = |world: &mut World, role| {
        let version = version_of(&world.tx, seat(ORGANISATION, MEMBER_SEAT));
        world.send(
            owner,
            Some(version),
            Mutation::EditOrganisationMember {
                organisation_id: ORGANISATION,
                member_id: MEMBER_SEAT,
                role,
            },
        );
    };
    promote(&mut world, OrganisationRole::Owner);
    let create_project = command(
        member,
        804,
        None,
        Mutation::CreateProject {
            project: ProjectScope {
                organisation_id: ORGANISATION,
                project_id: id(805),
            },
            name: "Member project".into(),
            first_owner_id: id(806),
        },
    );
    let project = run(&mut world.tx, create_project.clone());
    assert!(matches!(project, Applied::Resource(Resource::Project(_))));
    assert_eq!(run(&mut world.tx, create_project.clone()), project);
    promote(&mut world, OrganisationRole::Member);
    assert_eq!(
        run(&mut world.tx, create_project.clone()),
        Applied::Rejected(ErrorCode::Forbidden)
    );
    assert_eq!(
        replay(&world.tx, &create_project),
        Err(ErrorCode::Forbidden)
    );

    // A signed-out session: its own sign-out and its earlier commands no
    // longer replay.
    let edit_me = command(
        member,
        807,
        Some(1),
        Mutation::EditMe {
            display_name: "Renamed member".into(),
        },
    );
    let renamed = run(&mut world.tx, edit_me.clone());
    assert!(matches!(renamed, Applied::Resource(Resource::Account(_))));
    let sign_out = command(member, 808, None, Mutation::SignOut);
    assert_eq!(run(&mut world.tx, sign_out.clone()), Applied::Empty);
    for retry in [&edit_me, &sign_out] {
        assert_eq!(
            run(&mut world.tx, retry.clone()),
            Applied::Rejected(ErrorCode::Unauthenticated)
        );
        assert_eq!(replay(&world.tx, retry), Err(ErrorCode::Unauthenticated));
    }

    // A redeemed setup credential no longer authenticates, so its redemption
    // cannot replay either.
    let mut fresh = self::world();
    let redeem = command(
        Actor::Setup(grant(6).verifier),
        809,
        None,
        Mutation::RedeemSetup {
            account_id: grant(6).verifier.setup_account_id(),
            display_name: "Pending account".into(),
            password: password(),
        },
    );
    assert!(matches!(
        run(&mut fresh.tx, redeem.clone()),
        Applied::Resource(Resource::Account(_))
    ));
    assert_eq!(
        run(&mut fresh.tx, redeem.clone()),
        Applied::Rejected(ErrorCode::InvalidCredentials)
    );
    assert_eq!(
        replay(&fresh.tx, &redeem),
        Err(ErrorCode::InvalidCredentials)
    );
}

#[test]
fn stale_lease_grants_are_refused() {
    let world = world();
    let member = world.actor(Who::Member);
    let claim = |scope, generation, previous, mark| {
        command(
            member,
            900 + u64::from(mark),
            None,
            Mutation::IssueLeaseKey {
                scope,
                generation,
                previous,
                verifier: verifier(mark),
            },
        )
    };
    let previous = |tx: &MemoryTransaction, actor, scope| {
        read_as(tx, actor, QueryKind::LeaseKeyPrevious { scope })
    };
    let current = world.generation;
    assert_eq!(
        previous(&world.tx, member, LEASE),
        Ok(View::LeaseKeyPrevious(None))
    );

    // Another generation of the same request ID.
    let mut tx = world.tx.clone();
    assert_eq!(
        run(&mut tx, claim(LEASE, current + 1, None, 90)),
        Applied::Rejected(ErrorCode::EphemeralTransition)
    );
    // A lease ID that is not the request's current lease.
    let other_lease = LeaseScope {
        lease_id: id(901),
        ..LEASE
    };
    assert_eq!(
        run(&mut tx, claim(other_lease, current, None, 91)),
        Applied::Rejected(ErrorCode::NotFound)
    );
    assert_eq!(
        previous(&tx, member, other_lease),
        Ok(View::LeaseKeyPrevious(None))
    );
    // A precondition naming a key that was never issued.
    assert_eq!(
        run(
            &mut tx,
            claim(LEASE, current, Some(Fingerprint::of(&[0; 32])), 92)
        ),
        Applied::Rejected(ErrorCode::LeaseKeyClaimRaced)
    );
    assert_eq!(
        previous(&tx, member, LEASE),
        Ok(View::LeaseKeyPrevious(None))
    );
    // The first claim wins. Any later operation is refused, with or without
    // the winner's fingerprint, and the winner stays the issued key.
    assert_eq!(
        run(&mut tx, claim(LEASE, current, None, 93)),
        Applied::Empty
    );
    let issued = Fingerprint::of(verifier(93).as_bytes());
    for later in [
        claim(LEASE, current, None, 94),
        claim(LEASE, current, Some(issued), 95),
    ] {
        assert_eq!(
            run(&mut tx, later),
            Applied::Rejected(ErrorCode::LeaseKeyAlreadyIssued)
        );
    }
    // A retry of the winning operation replays against the issued key: it
    // learns its key was issued only when it names that key's fingerprint.
    let retry = |previous| claim(LEASE, current, previous, 93);
    assert_eq!(
        run(&mut tx, retry(None)),
        Applied::Rejected(ErrorCode::LeaseKeyClaimRaced)
    );
    assert_eq!(
        run(&mut tx, retry(Some(Fingerprint::of(&[1; 32])))),
        Applied::Rejected(ErrorCode::LeaseKeyClaimRaced)
    );
    assert_eq!(
        run(&mut tx, retry(Some(issued))),
        Applied::Rejected(ErrorCode::LeaseKeyAlreadyIssued)
    );
    assert_eq!(
        previous(&tx, member, LEASE),
        Ok(View::LeaseKeyPrevious(Some(issued)))
    );
    // Only the submitter learns the fingerprint, whoever else asks.
    for who in Who::ALL {
        if who != Who::Member {
            assert_eq!(
                previous(&tx, world.actor(who), LEASE),
                Err(ErrorCode::NotFound),
                "{who:?}"
            );
        }
    }

    // The submitter demoted to viewer, or removed from the project.
    let mut demoted = world.tx.clone();
    let version = version_of(&demoted, project_grant(PROJECT, MEMBER_GRANT));
    run(
        &mut demoted,
        command(
            world.actor(Who::Owner),
            910,
            Some(version),
            Mutation::EditProjectMember {
                project: PROJECT,
                member_id: MEMBER_GRANT,
                role: ProjectRole::Viewer,
            },
        ),
    );
    assert_eq!(
        run(&mut demoted, claim(LEASE, current, None, 96)),
        Applied::Rejected(ErrorCode::Forbidden)
    );
    let mut removed = world.tx.clone();
    let grant_object = project_grant(PROJECT, MEMBER_GRANT);
    let version = version_of(&removed, grant_object);
    assert_eq!(
        run(
            &mut removed,
            command(
                world.actor(Who::Owner),
                911,
                Some(version),
                Mutation::Delete {
                    object: grant_object
                },
            ),
        ),
        Applied::Empty
    );
    assert_eq!(
        run(&mut removed, claim(LEASE, current, None, 97)),
        Applied::Rejected(ErrorCode::NotFound)
    );
    // The fingerprint query checks only who registered the request.
    assert_eq!(
        previous(&removed, member, LEASE),
        Ok(View::LeaseKeyPrevious(None))
    );

    // A released lease.
    let mut released = world.tx.clone();
    assert!(matches!(
        run(
            &mut released,
            command(
                member,
                912,
                None,
                Mutation::ReleaseEphemeral {
                    project: PROJECT,
                    request_id: LEASE.request_id,
                    generation: current,
                },
            ),
        ),
        Applied::Resource(Resource::Ephemeral(_))
    ));
    assert_eq!(
        run(&mut released, claim(LEASE, current, None, 98)),
        Applied::Rejected(ErrorCode::NotFound)
    );
    assert_eq!(previous(&released, member, LEASE), Err(ErrorCode::NotFound));

    // A lease a project key registered, claimed after the key was deleted.
    let mut keyed = self::world();
    let key = keyed.actor(Who::Key);
    let scope = LeaseScope {
        project: PROJECT,
        request_id: id(920),
        lease_id: id(921),
    };
    let generation = keyed.running_lease(key, scope);
    let key_claim = |mark| {
        command(
            key,
            900 + u64::from(mark),
            None,
            Mutation::IssueLeaseKey {
                scope,
                generation,
                previous: None,
                verifier: verifier(mark),
            },
        )
    };
    assert_eq!(
        previous(&keyed.tx, key, scope),
        Ok(View::LeaseKeyPrevious(None))
    );
    assert_eq!(previous(&keyed.tx, member, scope), Err(ErrorCode::NotFound));
    let mut deleted = keyed.tx.clone();
    let version = version_of(&deleted, key_object(PROJECT, KEY));
    assert_eq!(
        run(
            &mut deleted,
            command(
                keyed.actor(Who::Owner),
                922,
                Some(version),
                Mutation::Delete {
                    object: key_object(PROJECT, KEY)
                },
            ),
        ),
        Applied::Empty
    );
    assert_eq!(
        run(&mut deleted, key_claim(99)),
        Applied::Rejected(ErrorCode::Unauthenticated)
    );
    assert_eq!(previous(&deleted, key, scope), Err(ErrorCode::NotFound));
    assert_eq!(run(&mut keyed.tx, key_claim(99)), Applied::Empty);
}

/// Each cell is the outcome of one read from one actor. See [`cell`].
/// Grant candidates and the lease-key fingerprint answer `404` to every
/// refused actor, signed in or not.
const READ_MATRIX: &str = "
case                            operator  owner  member  viewer  key   node  setup  anonymous  revoked  foreign  internal
me                              ok        ok     ok      ok      403   401   401    401        401      ok       403
check-setup                     cred      cred   cred    cred    cred  cred  ok     cred       cred     cred     cred
login                           403       403    403     403     403   401   401    401        401      403      ok
login-missing                   403       403    403     403     403   401   401    401        401      403      cred
session                         ok        ok     ok      ok      403   401   401    401        401      ok       403
grant-candidates                404       ok     404     404     404   404   404    404        404      404      404
grant-candidates-empty-project  404       ok     404     404     404   404   404    404        404      404      404
lease-key-previous              404       404    ok      404     404   404   404    404        404      404      404
";

#[test]
fn identity_read_matrix_for_every_actor() {
    let world = world();
    let rows = [
        ("me", QueryKind::Me),
        ("check-setup", QueryKind::CheckSetup),
        (
            "login",
            QueryKind::Login {
                account_id: world.accounts[&Who::Owner],
            },
        ),
        (
            "login-missing",
            QueryKind::Login {
                account_id: id(990),
            },
        ),
        ("session", QueryKind::Session),
        (
            "grant-candidates",
            QueryKind::GrantCandidates {
                project: PROJECT,
                after: None,
                limit: 10,
            },
        ),
        (
            "grant-candidates-empty-project",
            QueryKind::GrantCandidates {
                project: EMPTY_PROJECT,
                after: None,
                limit: 10,
            },
        ),
        (
            "lease-key-previous",
            QueryKind::LeaseKeyPrevious { scope: LEASE },
        ),
    ];
    let rendered: Vec<_> = rows
        .iter()
        .map(|(label, kind)| {
            let cells = Who::ALL
                .iter()
                .map(|&who| cell(read_as(&world.tx, world.actor(who), kind.clone()).map(|_| ())))
                .collect();
            (*label, cells)
        })
        .collect();
    assert_matrix(&render(&rendered), READ_MATRIX);

    // What the permitted reads return.
    let View::Me(me) = read_as(&world.tx, world.actor(Who::Owner), QueryKind::Me).unwrap() else {
        panic!("no owner account");
    };
    assert_eq!(me.account.id, world.accounts[&Who::Owner]);
    assert_eq!(
        me.memberships
            .iter()
            .map(|member| (member.organisation_id, member.id, member.role))
            .collect::<Vec<_>>(),
        [(ORGANISATION, OWNER_SEAT, OrganisationRole::Owner)]
    );
    let View::Me(me) = read_as(&world.tx, world.actor(Who::Operator), QueryKind::Me).unwrap()
    else {
        panic!("no operator account");
    };
    assert!(me.account.operator && me.memberships.is_empty());
    assert_eq!(
        read_as(&world.tx, world.actor(Who::Setup), QueryKind::CheckSetup),
        Ok(View::SetupUsable)
    );
    assert_eq!(
        read_as(
            &world.tx,
            Actor::Internal,
            QueryKind::Login {
                account_id: world.accounts[&Who::Owner],
            }
        ),
        Ok(View::Login {
            account_id: world.accounts[&Who::Owner],
            version: 1,
            password: password(),
        })
    );
    let View::Session(session) =
        read_as(&world.tx, world.actor(Who::Member), QueryKind::Session).unwrap()
    else {
        panic!("no member session");
    };
    assert_eq!(
        (session.id, session.account_id, session.expires_at),
        (id(2_003), world.accounts[&Who::Member], AT + 10_000)
    );
    // Candidates are the organisation's redeemed seats, by seat ID; the
    // pending seat has no account yet.
    let View::GrantCandidates(page) = read_as(
        &world.tx,
        world.actor(Who::Owner),
        QueryKind::GrantCandidates {
            project: PROJECT,
            after: None,
            limit: 10,
        },
    )
    .unwrap() else {
        panic!("no grant candidates");
    };
    assert_eq!(
        page.items
            .iter()
            .map(|item| (item.membership_id, item.display_name.as_str()))
            .collect::<Vec<_>>(),
        [
            (OWNER_SEAT, "Account 2"),
            (MEMBER_SEAT, "Account 3"),
            (VIEWER_SEAT, "Account 4"),
            (OUTSIDER_SEAT, "Account 5"),
        ]
    );
    assert_eq!(page.next_after, None);
}

fn code<T>(decision: Decision<T>) -> Result<T, ErrorCode> {
    decision.map_err(|failure| match failure {
        Failure::Rejected(code) => code,
        Failure::Store(error) => panic!("store error {error:?}"),
    })
}

fn identity_of(world: &World, who: Who) -> Identity {
    identify(&world.tx, world.actor(who), AT).unwrap()
}

#[test]
fn a_grant_names_the_actor_action_and_target_it_was_decided_for() {
    let world = world();
    let owner = identity_of(&world, Who::Owner);
    let grant = code(grant::authorize(
        &world.tx,
        owner,
        Action::ReadPermanent,
        Target::Project(PROJECT),
    ))
    .unwrap();
    assert_eq!(
        grant.actor(),
        grant::GrantActor::Account {
            id: world.accounts[&Who::Owner],
            operator: false,
        }
    );
    assert_eq!(grant.action(), Action::ReadPermanent);
    assert!(matches!(grant.target(), Target::Project(project) if project == PROJECT));

    let internal = code(grant::authorize(
        &world.tx,
        Identity::Internal,
        Action::Internal,
        Target::Public,
    ))
    .unwrap();
    assert_eq!(internal.actor(), grant::GrantActor::Internal);
    let node = identity_of(&world, Who::Node);
    assert_eq!(node.grant_actor(), grant::GrantActor::Node(HOST));
}

#[test]
fn check_answers_exactly_what_authorize_decides() {
    let world = world();
    let targets = [
        Target::Public,
        Target::Installation,
        Target::Organisation(ORGANISATION),
        Target::Organisation(FOREIGN),
        Target::Project(PROJECT),
        Target::Project(FOREIGN_PROJECT),
        Target::Project(MISSING_PROJECT),
        Target::Object(project_grant(PROJECT, MEMBER_GRANT)),
        Target::Object(key_object(PROJECT, KEY)),
    ];
    let actions = [
        Action::ReadMe,
        Action::ReadPermanent,
        Action::PublishIngress,
        Action::ManageProjectMembers,
        Action::ConfigureIngress,
        Action::Internal,
    ];
    for who in Who::ALL {
        let identity = identity_of(&world, who);
        for target in targets {
            for action in actions {
                let checked = code(check(&world.tx, identity, action, target));
                let granted = code(grant::authorize(&world.tx, identity, action, target).map(drop));
                assert_eq!(checked, granted, "{who:?} {action:?}");
            }
        }
    }
}

#[test]
fn project_membership_is_only_a_persons_own_grant() {
    let world = world();
    let membership = |who| {
        code(grant::project_membership(
            &world.tx,
            identity_of(&world, who),
            PROJECT,
        ))
        .map(|(object, member)| (object, member.role))
    };
    assert_eq!(
        membership(Who::Owner),
        Ok((project_grant(PROJECT, OWNER_GRANT), ProjectRole::Owner))
    );
    assert_eq!(
        membership(Who::Member),
        Ok((project_grant(PROJECT, MEMBER_GRANT), ProjectRole::Member))
    );
    assert_eq!(
        membership(Who::Viewer),
        Ok((project_grant(PROJECT, VIEWER_GRANT), ProjectRole::Viewer))
    );
    for who in [
        Who::Key,
        Who::Node,
        Who::Setup,
        Who::Anonymous,
        Who::Internal,
    ] {
        assert_eq!(membership(who), Err(ErrorCode::Forbidden), "{who:?}");
    }
    assert_eq!(membership(Who::Foreign), Err(ErrorCode::NotFound));
}

#[test]
fn receipt_principals_name_people_by_account() {
    let world = world();
    assert_eq!(
        identity_of(&world, Who::Owner).receipt_principal(),
        Some(ReceiptPrincipal::Account(world.accounts[&Who::Owner]))
    );
    assert_eq!(
        identity_of(&world, Who::Node).receipt_principal(),
        Some(ReceiptPrincipal::Node(HOST))
    );
    for who in [Who::Key, Who::Anonymous, Who::Revoked, Who::Internal] {
        assert_eq!(
            identity_of(&world, who).receipt_principal(),
            None,
            "{who:?}"
        );
    }
}

/// A world whose member holds a running lease with an issued key, and whose
/// nodes are enrolled so that a bulk check can pass.
fn keyed_lease() -> (MemoryTransaction, Timestamp, Verifier) {
    let mut world = world();
    let member = world.actor(Who::Member);
    let key = verifier(60);
    world.send(
        member,
        None,
        Mutation::IssueLeaseKey {
            scope: LEASE,
            generation: world.generation,
            previous: None,
            verifier: key,
        },
    );
    for actor in [CONTROL, HOST] {
        let mut value = node(
            actor,
            actor == CONTROL,
            if actor == CONTROL { 0 } else { 1_000 },
        );
        value.cluster.identity.enrolment_public_key = Some("fixture".into());
        put_node(&mut world.tx, value);
    }
    let deadline = request(&world.tx, LEASE).lease.unwrap().deadline;
    (world.tx, deadline - 1, key)
}

/// Rewrites the lease request in a copy of the state.
fn with_request(
    tx: &MemoryTransaction,
    edit: impl FnOnce(&mut EphemeralRequest),
) -> MemoryTransaction {
    let mut copy = tx.clone();
    let mut value = request(tx, LEASE);
    edit(&mut value);
    copy.put(
        RecordKey::Subject(Subject::Object(obj(
            Collection::Ephemeral {
                project: LEASE.project,
            },
            LEASE.request_id,
        ))),
        Record::Resource(Resource::Ephemeral(Box::new(value))),
    )
    .unwrap();
    copy
}

/// Removes the lease owner's project grant in a copy of the state.
fn without_owner_access(tx: &MemoryTransaction) -> MemoryTransaction {
    let mut copy = tx.clone();
    copy.put(
        RecordKey::Subject(Subject::Object(project_grant(PROJECT, MEMBER_GRANT))),
        Record::Tombstone,
    )
    .unwrap();
    copy
}

#[test]
fn lease_key_check_refuses_in_a_fixed_order() {
    let (tx, at, key) = keyed_lease();
    let target = LeaseTarget {
        scope: LEASE,
        node: HOST,
    };
    let check = |tx: &MemoryTransaction, key, lifecycle| {
        code(lease_key::check_key(tx, at, LEASE, key, lifecycle))
    };
    assert_eq!(check(&tx, key, true), Ok(target));
    let noticed = |value: &mut EphemeralRequest| {
        value.lease.as_mut().unwrap().notice_deadline = Some(at + 1);
    };
    let fenced_node = |tx: &MemoryTransaction| {
        let mut copy = tx.clone();
        let mut value = node(HOST, false, 1_000);
        value.cluster.identity.enrolment_public_key = Some("fixture".into());
        value.cluster.placement.fenced = true;
        put_node(&mut copy, value);
        copy
    };

    // A wrong verifier is refused before anything else is read, so an ended
    // lease notice cannot show through it.
    let noticed_tx = with_request(&tx, noticed);
    assert_eq!(
        check(&noticed_tx, verifier(61), true),
        Err(ErrorCode::NotFound)
    );
    // The owner's access is checked before the notice.
    assert_eq!(
        check(&without_owner_access(&noticed_tx), key, true),
        Err(ErrorCode::NotFound)
    );
    // An ended lease and a stale generation are not found.
    let ended = with_request(&tx, |value| {
        value.lease.as_mut().unwrap().ended_as = Some(EphemeralState::Released);
    });
    assert_eq!(check(&ended, key, true), Err(ErrorCode::NotFound));
    let stale = with_request(&tx, |value| value.generation += 1);
    assert_eq!(check(&stale, key, true), Err(ErrorCode::NotFound));
    // A notice ends a lifecycle use before the node is looked at; a plain
    // use goes on to the node.
    let noticed_fenced = fenced_node(&noticed_tx);
    assert_eq!(
        check(&noticed_fenced, key, true),
        Err(ErrorCode::CapabilityLeaseEnded)
    );
    assert_eq!(check(&noticed_fenced, key, false), Err(ErrorCode::NotFound));
    // An unready request is unavailable before the node is looked at.
    let unready = with_request(&tx, |value| value.state = EphemeralState::Admitted);
    assert_eq!(
        check(&fenced_node(&unready), key, true),
        Err(ErrorCode::CapabilityUnavailable)
    );
    // A node that no longer serves the lease's incarnation is not found.
    let mut moved = tx.clone();
    let mut value = node(HOST, false, 1_000);
    value.cluster.identity.enrolment_public_key = Some("fixture".into());
    value.cluster.incarnation += 1;
    put_node(&mut moved, value);
    assert_eq!(check(&moved, key, true), Err(ErrorCode::NotFound));
    assert_eq!(
        check(&fenced_node(&tx), key, true),
        Err(ErrorCode::NotFound)
    );
}

#[test]
fn bulk_lease_check_refuses_in_a_fixed_order() {
    use BulkLeaseRefusal::*;
    let (tx, at, key) = keyed_lease();
    let target = LeaseTarget {
        scope: LEASE,
        node: HOST,
    };
    let bulk = |tx: &MemoryTransaction, at, target, key| {
        code(lease_key::check_bulk(tx, at, CONTROL, target, key)).unwrap()
    };
    assert_eq!(bulk(&tx, at, target, key), Ok(at + 1));
    let wrong = verifier(61);

    // The control node's authority comes first.
    let mut control = node(CONTROL, false, 0);
    control.cluster.identity.enrolment_public_key = Some("fixture".into());
    let mut no_control = tx.clone();
    put_node(&mut no_control, control);
    assert_eq!(
        bulk(&no_control, at, target, wrong),
        Err(ControlAuthorityRevoked)
    );
    // Then the tenant, then the lease, then the credential.
    let other_tenant = LeaseTarget {
        scope: LeaseScope {
            project: FOREIGN_PROJECT,
            ..LEASE
        },
        ..target
    };
    assert_eq!(bulk(&tx, at, other_tenant, wrong), Err(WrongTenant));
    let other_lease = LeaseTarget {
        scope: LeaseScope {
            lease_id: id(902),
            ..LEASE
        },
        ..target
    };
    assert_eq!(bulk(&tx, at, other_lease, wrong), Err(WrongExecution));
    // The credential comes before the node it names.
    let other_node = LeaseTarget {
        node: CONTROL,
        ..target
    };
    assert_eq!(bulk(&tx, at, other_node, wrong), Err(Revoked));
    assert_eq!(bulk(&tx, at, other_node, key), Err(WrongExecution));
    let stale_node = LeaseTarget {
        node: NodeActor {
            incarnation: HOST.incarnation + 1,
            ..HOST
        },
        ..target
    };
    assert_eq!(
        bulk(&without_owner_access(&tx), at, stale_node, key),
        Err(Revoked)
    );
    assert_eq!(bulk(&tx, at, stale_node, key), Err(StaleIncarnation));
    // A fenced lease is reported before its deadline, and an expired one
    // before it is called revoked or unavailable.
    let fenced = with_request(&tx, |value| value.lease.as_mut().unwrap().fenced = true);
    assert_eq!(bulk(&fenced, at + 5, target, key), Err(Fenced));
    let ended = with_request(&tx, |value| {
        value.lease.as_mut().unwrap().ended_as = Some(EphemeralState::Released);
    });
    assert_eq!(bulk(&ended, at + 5, target, key), Err(Expired));
    assert_eq!(bulk(&ended, at, target, key), Err(Revoked));
    // A request that is not yet ready is unavailable only once nothing else
    // refuses it.
    let unready = with_request(&tx, |value| value.state = EphemeralState::Admitted);
    assert_eq!(bulk(&unready, at, target, key), Err(TargetUnavailable));
    let unready_ended = with_request(&unready, |value| {
        value.lease.as_mut().unwrap().ended_as = Some(EphemeralState::Released);
    });
    assert_eq!(bulk(&unready_ended, at, target, key), Err(Revoked));
}

#[test]
fn identity_answers_account_write_only_and_operator_queries() {
    let world = world();
    let expected = [
        // (who, account, write only, operator)
        (Who::Operator, true, false, true),
        (Who::Owner, true, false, false),
        (Who::Member, true, false, false),
        (Who::Key, false, false, false),
        (Who::Node, false, false, false),
        (Who::Anonymous, false, false, false),
        (Who::Revoked, false, false, false),
        (Who::Internal, false, false, false),
    ];
    for (who, has_account, write_only, operator) in expected {
        let identity = identity_of(&world, who);
        assert_eq!(identity.account().is_some(), has_account, "{who:?}");
        assert_eq!(identity.write_only(), write_only, "{who:?}");
        assert_eq!(identity.is_operator(), operator, "{who:?}");
    }
    let id = Uuid::from_u128(77);
    let person = Identity::Person {
        account: id,
        operator: false,
        rules: ProjectRules::OwnersBuild,
    };
    assert_eq!(person.account(), Some(id));
    let key = |read| Identity::Key {
        object: key_object(PROJECT, KEY),
        read,
        ephemeral_use: false,
        permanent_write: true,
    };
    assert!(key(false).write_only());
    assert!(!key(true).write_only());
    assert_eq!(key(false).account(), None);
}

/// Identity stages the writes of a project delete and of a setup redeem in
/// the order it used before its records moved behind its owner view. The
/// expected key sequences and digests were recorded on the commit before.
#[test]
fn identity_staged_writes_keep_their_order() {
    let world = world();
    let tx = &world.tx;
    let staged = |actor: Actor, version: Option<Version>, mutation: Mutation| {
        let command = command(actor, 900, version, mutation);
        let identity = identify(tx, actor, command.at).unwrap();
        let plan = prepare(tx, identity, &command).ok().unwrap();
        let kinds = plan
            .writes
            .iter()
            .map(|(key, _)| {
                serde_json::to_value(key).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        let digest = Fingerprint::of(&serde_json::to_vec(&plan.writes).unwrap())
            .bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        (kinds, digest)
    };
    let delete = staged(
        world.actor(Who::Owner),
        Some(version_of(tx, project_object(EMPTY_PROJECT))),
        Mutation::Delete {
            object: project_object(EMPTY_PROJECT),
        },
    );
    let setup = grant(6).verifier;
    let redeem = staged(
        Actor::Setup(setup),
        None,
        Mutation::RedeemSetup {
            account_id: setup.setup_account_id(),
            display_name: "Pending member".into(),
            password: password(),
        },
    );
    let owned = |kinds: &[&str]| {
        kinds
            .iter()
            .map(|kind| kind.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        delete,
        (
            owned(&[
                "project_grant",
                "organisation_watch_revision",
                "project_watch_revision",
                "subject",
                "subject",
                "subject",
                "ingress_permission",
                "ingress_delegation",
                "ingress_budget",
                "ephemeral_history",
                "ephemeral_refusals",
                "ephemeral_usage",
                "ephemeral_policy",
                "ephemeral_service",
            ]),
            "58d6fb66969d3642cf9ecb834b81ec23463a8c85a67ab82a6e4bac90fd4583a6".to_owned()
        )
    );
    assert_eq!(
        redeem,
        (
            owned(&[
                "subject",
                "password",
                "organisation_grant",
                "account_memberships",
                "pending_setup",
                "subject",
                "subject",
                "setup",
            ]),
            "81ddc69a0a9aae48d454a83610363ae0e5cc6abf0f7099d30d7d1d7893856cc5".to_owned()
        )
    );
}
