//! A fake installation and profiles of its own, shared by the tests and by
//! `examples/snapshot`. The people and organisations are made up.

use canaveral_console::api::Connection;
use canaveral_sdk::{
    generate_credential,
    stored::{Profile, ProfileName, ProfileStore, SessionStore},
    testing::{FakeApi, FakeResponse},
    ApiOrigin, CredentialKind,
};
use serde_json::{json, Value};
use tempfile::TempDir;

/// A fake installation and profiles in a folder of their own. `store` is the
/// session of the profile `default`.
pub struct Fixture {
    pub api: FakeApi,
    pub profiles: ProfileStore,
    pub store: SessionStore,
    folder: TempDir,
}

impl Fixture {
    /// Nobody has signed in.
    pub fn signed_out() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let profiles = ProfileStore::new(folder.path().join("profiles"));
        Self {
            api: FakeApi::new(),
            store: profiles.session(&ProfileName::default_profile()),
            profiles,
            folder,
        }
    }

    /// The command line tool has signed in to this installation.
    pub fn signed_in() -> Self {
        let fixture = Self::signed_out();
        fixture.save_session_for(fixture.api.client().origin());
        fixture
    }

    pub fn save_session_for(&self, origin: &ApiOrigin) {
        let token = generate_credential(CredentialKind::Session).unwrap();
        self.store.save(origin, token.expose()).unwrap();
    }

    /// The fake installation and the profile `default`, which the Console
    /// follows. A profile that the person switches to reaches the fake
    /// installation too, whatever its address.
    pub fn connection(&self) -> Connection {
        let api = self.api.clone();
        Connection::profile(
            self.api.client(),
            self.profiles.clone(),
            ProfileName::default_profile(),
        )
        .with_clients(move |options| Ok(api.client_with(options)))
    }

    /// Saves a profile without a session.
    pub fn save_profile(&self, name: &str, origin: &str) -> ApiOrigin {
        let origin = ApiOrigin::new(origin.parse().unwrap()).unwrap();
        self.profiles
            .save(&Profile {
                name: ProfileName::new(name).unwrap(),
                origin: origin.clone(),
                account: None,
                ca_certificate: None,
            })
            .unwrap();
        origin
    }

    /// Saves a session for the profile `name` and its address.
    pub fn sign_in_profile(&self, name: &str, origin: &ApiOrigin) {
        let token = generate_credential(CredentialKind::Session).unwrap();
        self.profiles
            .session(&ProfileName::new(name).unwrap())
            .save(origin, token.expose())
            .unwrap();
    }

    /// The fixture's own folder, for files of a test's own.
    pub fn folder(&self) -> &std::path::Path {
        self.folder.path()
    }

    /// The API knows Ada Example, a member of two organisations.
    pub fn answer_me(&self) {
        self.api.reply("getMe", FakeResponse::new(200, me()));
        self.api
            .reply("listOrganisations", FakeResponse::new(200, organisations()));
    }
}

/// The account ID of Ada Example.
pub const ADA: &str = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5";

impl Fixture {
    /// The API accepts the next sign-in, as Ada Example, and answers with a
    /// new session, which this returns.
    pub fn answer_sign_in(&self) -> String {
        let token = generate_credential(CredentialKind::Session).unwrap();
        let token = token.expose().to_owned();
        self.api.reply(
            "signIn",
            FakeResponse::new(
                201,
                json!({
                    "delivery": "bearer",
                    "token": token,
                    "session": {
                        "id": "5e000000-0000-4000-8000-000000000001", "accountId": ADA,
                        "createdAt": 1_765_756_800, "expiresAt": 1_765_843_200,
                    },
                }),
            ),
        );
        token
    }
}

pub fn me() -> Value {
    json!({
        "account": {
            "id": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5", "createdAt": 1_765_756_800,
            "version": 4, "displayName": "Ada Example", "operator": false,
        },
        "memberships": [
            { "id": "6a1b2c3d-0000-4000-8000-000000000001", "createdAt": 1_765_756_800,
              "version": 1, "organisationId": "7e000000-0000-4000-8000-000000000002",
              "accountId": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5",
              "displayName": "Ada Example", "role": "member" },
            { "id": "6a1b2c3d-0000-4000-8000-000000000003", "createdAt": 1_765_756_800,
              "version": 1, "organisationId": "7e000000-0000-4000-8000-000000000001",
              "accountId": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5",
              "displayName": "Ada Example", "role": "owner" },
        ],
    })
}

pub fn organisations() -> Value {
    json!({
        "items": [
            { "id": "7e000000-0000-4000-8000-000000000001", "name": "Example Lab",
              "state": "active", "createdAt": 1, "version": 1, "ownerSetup": "complete",
              "memberCount": 3, "projectCount": 2 },
            { "id": "7e000000-0000-4000-8000-000000000002", "name": "Example Works",
              "state": "active", "createdAt": 1, "version": 1, "ownerSetup": "complete",
              "memberCount": 9, "projectCount": 4 },
        ],
        "nextCursor": null,
        "watchCursor": "c1",
    })
}

/// The ID of Example Lab, the first organisation of [`organisations`].
pub const LAB: &str = "7e000000-0000-4000-8000-000000000001";

impl Fixture {
    /// The API knows Ada Example as an operator, and answers each read of the
    /// Installation screen once.
    pub fn answer_operator(&self) {
        self.api.reply("getMe", FakeResponse::new(200, operator()));
        self.api
            .reply("listOrganisations", FakeResponse::new(200, organisations()));
        self.answer_installation();
    }

    /// The installation and its diagnostics, once each.
    pub fn answer_installation(&self) {
        self.api
            .reply("getInstallation", FakeResponse::new(200, installation()));
        self.api.reply(
            "getInstallationDiagnostics",
            FakeResponse::new(200, diagnostics()),
        );
    }
}

/// Ada Example, as an operator of the installation.
pub fn operator() -> Value {
    let mut me = me();
    me["account"]["operator"] = json!(true);
    me
}

pub fn installation() -> Value {
    json!({
        "id": "1a000000-0000-4000-8000-000000000001", "name": "Example Installation",
        "createdAt": 1_765_756_800, "version": 3,
    })
}

pub fn diagnostics() -> Value {
    json!({
        "daemonVersion": "0.10.0", "nodeId": "4d000000-0000-4000-8000-000000000001",
        "roles": ["control", "host"], "uptimeSeconds": 93_784,
        "store": { "lastApplied": 412, "schemaVersion": 3, "sizeBytes": 2_097_152 },
    })
}

/// Example Lab, as `getOrganisation` answers.
pub fn organisation() -> Value {
    json!({
        "id": LAB, "name": "Example Lab", "state": "active", "createdAt": 1_765_756_800,
        "ownerSetup": "complete", "memberCount": 3, "projectCount": 2,
    })
}

/// A setup credential, made up for this run.
pub fn setup_credential() -> String {
    generate_credential(CredentialKind::Setup)
        .unwrap()
        .expose()
        .to_owned()
}

/// The ID of Node One, the control node of [`nodes`].
pub const NODE_ONE: &str = "4d000000-0000-4000-8000-000000000001";
/// The ID of Node Two, a host that joined later.
pub const NODE_TWO: &str = "4d000000-0000-4000-8000-000000000002";

fn amounts(cpu: u64, memory: u64, disk: u64) -> Value {
    json!({ "cpuMillicores": cpu, "memoryBytes": memory, "diskBytes": disk, "gpuMemoryBytes": 0 })
}

/// Budgets, made up: four CPUs and 8 GiB permanent, two CPUs and 4 GiB
/// ephemeral.
pub fn budgets() -> Value {
    json!({
        "permanent": amounts(4000, 8 << 30, 100 << 30),
        "ephemeral": amounts(2000, 4 << 30, 50 << 30),
        "headroom": amounts(500, 1 << 30, 10 << 30),
    })
}

/// A node as `getNode` answers, made up.
pub fn node(id: &str, name: &str, control: bool) -> Value {
    json!({
        "id": id, "name": name, "createdAt": 1_765_756_800, "version": 5,
        "inventory": {
            "architecture": "aarch64", "platform": "linux", "logicalCpus": 8,
            "memoryBytes": 17_179_869_184_u64, "reportedAt": 1_765_756_800,
            "osName": "Debian", "osVersion": "12",
            "disk": { "availableBytes": 107_374_182_400_u64, "totalBytes": 214_748_364_800_u64 },
        },
        "cluster": {
            "budgets": budgets(), "controlCa": null,
            "identity": {
                "certificateFingerprint": null, "endpoints": ["192.0.2.10:7000"],
                "meshPublicKey": "mesh-key-one", "revision": 2,
            },
            "incarnation": 1, "joinedAt": 1_765_756_800, "ledgerRevision": 12,
            "overCommitted": false, "placement": { "draining": false, "fenced": false },
            "reservationLimit": 1024,
            "roles": { "control": control, "host": ["vm", "container"] },
            "state": "active", "tenancy": { "kind": "shared" }, "updatedAt": 1_765_756_800,
        },
    })
}

pub fn nodes() -> Value {
    json!({
        "items": [node(NODE_ONE, "Node One", true), node(NODE_TWO, "Node Two", false)],
        "nextCursor": null,
        "watchCursor": "n1",
    })
}

/// What the budgets of Node One hold, made up.
pub fn node_usage() -> Value {
    json!({
        "permanent": {
            "configured": amounts(4000, 8 << 30, 100 << 30),
            "reserved": amounts(1500, 2 << 30, 20 << 30),
            "free": amounts(2500, 6 << 30, 80 << 30),
        },
        "ephemeral": {
            "configured": amounts(2000, 4 << 30, 50 << 30),
            "reserved": amounts(0, 0, 0),
            "free": amounts(2000, 4 << 30, 50 << 30),
        },
        "headroom": amounts(500, 1 << 30, 10 << 30),
        "ledgerRevision": 12,
    })
}

pub fn node_defaults() -> Value {
    json!({ "roles": { "control": false, "host": ["container"] }, "budgets": budgets(), "version": 2 })
}

/// The join material, with a made-up address and authority.
pub fn join_material() -> Value {
    json!({
        "installationId": "1a000000-0000-4000-8000-000000000001",
        "endpoints": ["192.0.2.10:7443"],
        "authorities": [{ "fingerprint": "ab".repeat(32), "certificate": "Q0VSVElGSUNBVEU=" }],
    })
}

/// The ID of the available join token of [`join_tokens`].
pub const RACK_TOKEN: &str = "3b000000-0000-4000-8000-000000000001";

pub fn join_tokens() -> Value {
    json!({
        "items": [
            { "id": RACK_TOKEN, "name": "Rack two", "createdAt": 1_765_756_800,
              "expiresAt": 1_765_843_200, "roles": { "control": false, "host": ["vm"] },
              "state": "available", "usedBy": null, "version": 1 },
            { "id": "3b000000-0000-4000-8000-000000000002", "name": null,
              "createdAt": 1_765_756_800, "expiresAt": 1_765_843_200, "roles": null,
              "state": "used", "usedBy": NODE_TWO, "version": 2 },
        ],
        "nextCursor": null,
        "watchCursor": null,
    })
}

/// A control set of Node One alone, with Node Two awaiting confirmation.
pub fn control_set(pending: Value) -> Value {
    json!({
        "current": { "epoch": 3, "index": 412, "term": 2, "leader": NODE_ONE,
                     "voterSets": [[NODE_ONE]] },
        "awaitingConfirmation": [{
            "nodeId": NODE_TWO,
            "lastConfirmed": { "epoch": 2, "index": 40, "term": 1, "leader": NODE_ONE,
                               "voterSets": [[NODE_ONE]] },
        }],
        "pending": pending,
        "progress": [],
    })
}

/// The ID of Ada Example's membership of Example Lab, as an owner.
pub const ADA_IN_LAB: &str = "6a1b2c3d-0000-4000-8000-000000000003";
/// Grace Example, a member of Example Lab.
pub const GRACE: &str = "6a1b2c3d-0000-4000-8000-000000000004";
/// A member of Example Lab whose setup is pending.
pub const PENDING: &str = "6a1b2c3d-0000-4000-8000-000000000005";
/// The setup credential of Grace Example in the audit.
pub const GRACE_SETUP: &str = "5a000000-0000-4000-8000-000000000001";

/// The members of Example Lab, as `listOrganisationMembers` answers.
pub fn members() -> Value {
    json!({
        "items": [
            { "id": ADA_IN_LAB, "createdAt": 1_765_756_800, "version": 1,
              "organisationId": LAB, "accountId": ADA, "displayName": "Ada Example",
              "role": "owner" },
            { "id": GRACE, "createdAt": 1_765_756_800, "version": 2,
              "organisationId": LAB, "accountId": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f6",
              "displayName": "Grace Example", "role": "member" },
            { "id": PENDING, "createdAt": 1_765_800_000, "version": 1,
              "organisationId": LAB, "accountId": null, "displayName": null,
              "role": "member" },
        ],
        "nextCursor": null,
        "watchCursor": "m1",
    })
}

/// The setup audit of Example Lab, as `listSetupAudit` answers.
pub fn setup_audit() -> Value {
    json!({
        "items": [
            { "id": GRACE_SETUP, "createdAt": 1_765_756_800, "version": 2,
              "organisationId": LAB, "memberId": GRACE, "createdBy": ADA,
              "redeemedBy": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f6",
              "expiresAt": 1_765_843_200, "redeemedAt": 1_765_760_400 },
            { "id": "5a000000-0000-4000-8000-000000000002", "createdAt": 1_765_800_000,
              "version": 1, "organisationId": LAB, "memberId": PENDING, "createdBy": ADA,
              "redeemedBy": null, "expiresAt": 1_765_886_400, "redeemedAt": null },
        ],
        "nextCursor": null,
        "watchCursor": "s1",
    })
}

impl Fixture {
    /// The reads of the Nodes screen, once each, with no change waiting in
    /// the control set.
    pub fn answer_nodes(&self) {
        self.answer_nodes_with(Value::Null);
    }

    /// The reads of the Nodes screen, once each, with `pending` as the change
    /// waiting in the control set.
    pub fn answer_nodes_with(&self, pending: Value) {
        self.api.reply("listNodes", FakeResponse::new(200, nodes()));
        self.api
            .reply("getNodeDefaults", FakeResponse::new(200, node_defaults()));
        self.api
            .reply("listJoinTokens", FakeResponse::new(200, join_tokens()));
        self.api
            .reply("getJoinMaterial", FakeResponse::new(200, join_material()));
        self.api.reply(
            "getControlSet",
            FakeResponse::new(200, control_set(pending)),
        );
    }

    /// The reads of the Node screen of Node One, once each.
    pub fn answer_node(&self) {
        self.api.reply(
            "getNode",
            FakeResponse::new(200, node(NODE_ONE, "Node One", true)),
        );
        self.api
            .reply("getNodeUsage", FakeResponse::new(200, node_usage()));
    }

    /// What an owner of Example Lab reads on its screen, once each: its
    /// members and its setup audit.
    pub fn answer_owner_reads(&self) {
        self.api
            .reply("listOrganisationMembers", FakeResponse::new(200, members()));
        self.api
            .reply("listSetupAudit", FakeResponse::new(200, setup_audit()));
    }
}

/// The ID of Example Website, a project of Example Lab.
pub const PROJECT: &str = "9b000000-0000-4000-8000-000000000001";
/// Grace Example's access to Example Website.
pub const GRACE_IN_PROJECT: &str = "8c000000-0000-4000-8000-000000000002";
/// Lin Example, a member of Example Lab without access to Example Website.
pub const LIN: &str = "6a1b2c3d-0000-4000-8000-000000000008";
/// The ID of the deploy key of Example Website.
pub const KEY: &str = "4b000000-0000-4000-8000-000000000001";

/// Example Website, as `getProject` answers.
pub fn project() -> Value {
    json!({
        "id": PROJECT, "name": "Example Website", "createdAt": 1_765_756_800, "version": 3,
        "project": { "organisationId": LAB, "projectId": PROJECT },
    })
}

/// The projects of Example Lab, as `listProjects` answers.
pub fn projects() -> Value {
    json!({
        "items": [
            project(),
            { "id": "9b000000-0000-4000-8000-000000000002", "name": "Example Docs",
              "createdAt": 1_765_843_200, "version": 1,
              "project": { "organisationId": LAB,
                           "projectId": "9b000000-0000-4000-8000-000000000002" } },
        ],
        "nextCursor": null,
        "watchCursor": "p1",
    })
}

/// Who has access to Example Website, as `listProjectMembers` answers.
pub fn project_members() -> Value {
    let scope = json!({ "organisationId": LAB, "projectId": PROJECT });
    json!({
        "items": [
            { "id": "8c000000-0000-4000-8000-000000000001", "createdAt": 1_765_756_800,
              "version": 1, "displayName": "Ada Example", "organisationMemberId": ADA_IN_LAB,
              "project": scope, "role": "owner" },
            { "id": GRACE_IN_PROJECT, "createdAt": 1_765_756_800, "version": 4,
              "displayName": "Grace Example", "organisationMemberId": GRACE,
              "project": scope, "role": "member" },
        ],
        "nextCursor": null,
        "watchCursor": "g1",
    })
}

/// Who can get access to Example Website, as `listGrantCandidates` answers.
pub fn grant_candidates() -> Value {
    json!({
        "items": [ { "membershipId": LIN, "displayName": "Lin Example" } ],
        "nextCursor": null,
    })
}

/// The keys of Example Website, as `listProjectKeys` answers.
pub fn project_keys() -> Value {
    json!({
        "items": [
            { "id": KEY, "name": "Deploy", "createdAt": 1_765_756_800, "version": 2,
              "actions": ["project:read", "permanent:write"],
              "project": { "organisationId": LAB, "projectId": PROJECT } },
        ],
        "nextCursor": null,
        "watchCursor": "k1",
    })
}

impl Fixture {
    /// The projects of Example Lab, once.
    pub fn answer_projects(&self) {
        self.api
            .reply("listProjects", FakeResponse::new(200, projects()));
    }

    /// What the screen of Example Website reads, once each.
    pub fn answer_project(&self) {
        self.api
            .reply("getProject", FakeResponse::new(200, project()));
        self.api.reply(
            "listProjectMembers",
            FakeResponse::new(200, project_members()),
        );
        self.api.reply(
            "listGrantCandidates",
            FakeResponse::new(200, grant_candidates()),
        );
        self.api
            .reply("listProjectKeys", FakeResponse::new(200, project_keys()));
    }
}

impl Fixture {
    /// Who has access to Example Website and who can get it, once each, as a
    /// change to its access reads them again.
    pub fn answer_project_access(&self) {
        self.api.reply(
            "listProjectMembers",
            FakeResponse::new(200, project_members()),
        );
        self.api.reply(
            "listGrantCandidates",
            FakeResponse::new(200, grant_candidates()),
        );
    }
}

/// The ID of Example Builder, a virtual machine of Example Website.
pub const BUILDER: &str = "5c000000-0000-4000-8000-000000000001";
/// The ID of Example Mac, a virtual machine of Example Website that cannot be
/// placed.
pub const MAC: &str = "5c000000-0000-4000-8000-000000000002";
/// The ID of the image both virtual machines boot.
pub const IMAGE: &str = "1b000000-0000-4000-8000-000000000001";

/// Where the permanent resources of Example Website live.
fn scope() -> Value {
    json!({ "organisationId": LAB, "projectId": PROJECT })
}

/// Example Builder, as `getVm` answers, with a field this version does not
/// know in its spec.
pub fn builder() -> Value {
    json!({
        "id": BUILDER, "version": 4, "generation": 2, "state": "desired",
        "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
        "observed": [ { "replica": 0, "state": "ready", "restarts": 1, "exits": 0,
                        "generation": 2, "permitId": 1, "sequence": 7,
                        "stopEvidence": null } ],
        "project": scope(),
        "spec": {
            "name": "Example Builder", "schemaVersion": 1, "future": "kept",
            "workload": { "kind": "vm", "config": {
                "architecture": "x86_64",
                "boot": { "platform": "linux", "image": { "id": IMAGE } },
                "resources": { "cpuMillicores": 2000, "memoryBytes": 4_294_967_296_u64,
                               "diskBytes": 42_949_672_960_u64, "gpuMemoryBytes": 0 },
                "secrets": [], "volumes": [],
            } },
        },
    })
}

/// Example Mac, which no node can take.
pub fn mac() -> Value {
    json!({
        "id": MAC, "version": 1, "generation": 1, "state": "desired",
        "managedBy": { "kind": "stack", "id": "3c000000-0000-4000-8000-000000000001" },
        "drift": null,
        "conditions": [ { "type": "placement_blocked", "reason": "architecture_mismatch" } ],
        "observed": [],
        "project": scope(),
        "spec": {
            "name": "Example Mac", "schemaVersion": 1,
            "workload": { "kind": "vm", "config": {
                "architecture": "aarch64",
                "boot": { "platform": "macos", "image": { "id": IMAGE } },
                "resources": { "cpuMillicores": 4000, "memoryBytes": 8_589_934_592_u64,
                               "diskBytes": 85_899_345_920_u64, "gpuMemoryBytes": 0 },
                "secrets": [], "volumes": [],
            } },
        },
    })
}

/// The virtual machines of Example Website, as `listVms` answers.
pub fn vms() -> Value {
    json!({ "items": [builder(), mac()], "nextCursor": null, "watchCursor": "v1" })
}

/// The ID of Example Web, an HTTPS route of Example Website.
pub const WEB: &str = "6d000000-0000-4000-8000-000000000001";
/// The ID of Example Database, a TCP route of Example Website.
pub const DATABASE: &str = "6d000000-0000-4000-8000-000000000002";
/// The service and the ephemeral request the routes send to.
pub const SERVICE: &str = "2c000000-0000-4000-8000-000000000001";
pub const WAITING: &str = "2e000000-0000-4000-8000-000000000001";
pub const LEASED: &str = "2e000000-0000-4000-8000-000000000002";

/// Example Web, as `getRoute` answers.
pub fn web() -> Value {
    json!({
        "id": WEB, "version": 2, "generation": 3, "state": "desired",
        "managedBy": { "kind": "direct" }, "drift": null, "conditions": [], "observed": [],
        "ingressRoutes": null, "project": scope(),
        "spec": {
            "name": "Example Web", "schemaVersion": 1,
            "workload": { "kind": "route", "config": {
                "listener": { "kind": "https", "hostname": "app.example.com" },
                "backend": { "kind": "service", "serviceId": SERVICE, "port": "http" },
                "audience": "public",
            } },
        },
    })
}

/// Example Database, as `getRoute` answers.
pub fn database() -> Value {
    json!({
        "id": DATABASE, "version": 5, "generation": 2, "state": "desired",
        "managedBy": { "kind": "direct" }, "drift": null, "conditions": [], "observed": [],
        "ingressRoutes": [ { "routeId": DATABASE, "state": "serving", "reason": "serving",
                             "port": 5432, "claimGeneration": 6 } ],
        "project": scope(),
        "spec": {
            "name": "Example Database", "schemaVersion": 1,
            "workload": { "kind": "route", "config": {
                "listener": { "kind": "tcp", "port": 5432 },
                "backend": { "kind": "environment", "requestId": LEASED, "port": 5432 },
                "audience": "mesh_only",
            } },
        },
    })
}

/// The routes of Example Website, as `listRoutes` answers.
pub fn routes() -> Value {
    json!({ "items": [web(), database()], "nextCursor": null, "watchCursor": "r1" })
}

/// The claim of app.example.com, waiting for its proof.
pub fn hostname() -> Value {
    json!({
        "routeId": WEB, "hostname": "app.example.com", "generation": 4, "state": "pending",
        "txtName": "_canaveral.app.example.com", "txtValue": "proof-example-1",
        "nodes": [NODE_ONE], "readyNodes": [], "verification": null,
        "certificate": { "state": "not_requested", "expiresAt": null, "failureReason": null,
                         "lastAttemptAt": null, "wrappingKeyIssue": null },
    })
}

/// The publication of Example Database.
pub fn publication() -> Value {
    json!({ "routeId": DATABASE, "state": "serving", "reason": "serving", "port": 5432,
            "claimGeneration": 6 })
}

fn sizes(cpu: u64, memory: u64) -> Value {
    amounts(cpu, memory, 0)
}

fn ephemeral(id: &str, state: &str, image: &str, lease: Value) -> Value {
    json!({
        "id": id, "version": 3, "generation": 2, "createdAt": 1_765_756_800, "state": state,
        "refusal": null, "lease": lease, "project": scope(),
        "spec": {
            "kind": "linux_sandbox", "workloadKind": "general", "image": image,
            "imageSource": "installation", "architecture": "x86_64",
            "resources": sizes(1000, 2_147_483_648), "durationSeconds": 3600,
            "priority": 1, "preemptible": false, "access": ["internet"],
            "queueDeadline": 1_765_760_400,
        },
    })
}

/// A request of Example Website that waits.
pub fn waiting_request() -> Value {
    ephemeral(WAITING, "waiting", "example/ci", Value::Null)
}

/// A request of Example Website that holds a lease.
pub fn leased_request() -> Value {
    ephemeral(
        LEASED,
        "ready",
        "example/db",
        json!({
            "id": "2f000000-0000-4000-8000-000000000001", "admittedAt": 1_765_757_000,
            "deadline": 1_765_760_600, "maxDeadline": 1_765_771_400, "noticeDeadline": null,
            "fenced": false, "endedAs": null,
        }),
    )
}

/// The ephemeral requests of Example Website, as `listEphemeral` answers.
pub fn ephemeral_requests() -> Value {
    json!({ "items": [waiting_request(), leased_request()], "nextCursor": null,
            "watchCursor": null })
}

/// An ephemeral policy, as each of the policy reads answers.
pub fn ephemeral_policy(waiting: u64) -> Value {
    json!({
        "waiting": { "count": waiting, "resources": sizes(8000, 17_179_869_184) },
        "held": { "count": 2, "resources": sizes(4000, 8_589_934_592) },
        "maxSize": sizes(2000, 4_294_967_296), "maxLifetimeSeconds": 7200,
        "maxQueueSeconds": 1800, "imageSources": ["installation"],
        "networkAccess": ["internet"],
    })
}

impl Fixture {
    /// The projects of Example Lab and the virtual machines of Example
    /// Website, once each.
    pub fn answer_vms(&self) {
        self.answer_projects();
        self.api.reply("listVms", FakeResponse::new(200, vms()));
    }

    /// The projects of Example Lab and the routes of Example Website, once
    /// each.
    pub fn answer_routes(&self) {
        self.answer_projects();
        self.api
            .reply("listRoutes", FakeResponse::new(200, routes()));
    }

    /// What the Queue screen reads for Example Website, once each, for its
    /// owner Ada Example: the requests, the project's policy and the
    /// organisation's. An operator also reads the ceiling.
    pub fn answer_queue(&self, operator: bool) {
        self.answer_projects();
        if operator {
            self.api.reply(
                "getEphemeralQueue",
                FakeResponse::new(200, json!({ "waiting": 3 })),
            );
        }
        self.api.reply(
            "listEphemeral",
            FakeResponse::new(200, ephemeral_requests()),
        );
        self.api.reply(
            "getProjectEphemeralPolicy",
            FakeResponse::new(200, ephemeral_policy(4)),
        );
        self.api.reply(
            "getOrganisationEphemeralPolicy",
            FakeResponse::new(200, ephemeral_policy(6)),
        );
        if operator {
            self.api.reply(
                "getOrganisationEphemeralCeiling",
                FakeResponse::new(200, ephemeral_policy(9)),
            );
        }
    }
}

/// The ID of orders, a PostgreSQL database of Example Website, connected to
/// Example API.
pub const ORDERS: &str = "3d000000-0000-4000-8000-000000000001";
/// The ID of cache, an SQLite database of Example Website, not connected.
pub const CACHE: &str = "3d000000-0000-4000-8000-000000000002";
/// The services of Example Website that a database can be connected to.
/// [`SERVICE`] is Example API.
pub const WORKER: &str = "2c000000-0000-4000-8000-000000000002";

/// A database of Example Website, as `getDatabase` answers.
pub fn managed_database(id: &str, name: &str, engine: &str, service: Option<&str>) -> Value {
    json!({
        "id": id, "version": 4, "project": scope(),
        "spec": { "name": name, "engine": engine },
        "serviceId": service,
    })
}

pub fn orders() -> Value {
    managed_database(ORDERS, "orders", "postgresql", Some(SERVICE))
}

pub fn cache() -> Value {
    managed_database(CACHE, "cache", "sqlite", None)
}

/// The databases of Example Website, as `listDatabases` answers.
pub fn databases() -> Value {
    json!({ "items": [orders(), cache()], "nextCursor": null, "watchCursor": "d1" })
}

/// A service of Example Website, as `listServices` lists it. The Databases
/// screen reads only its state, ID and name, so the rest of its spec is left out.
pub fn service(id: &str, name: &str) -> Value {
    json!({ "id": id, "version": 1, "state": "desired", "spec": { "name": name, "schemaVersion": 1 } })
}

/// The services of Example Website, as `listServices` answers.
pub fn services() -> Value {
    json!({
        "items": [service(SERVICE, "Example API"), service(WORKER, "Example Worker")],
        "nextCursor": null, "watchCursor": null,
    })
}

impl Fixture {
    /// The projects of Example Lab, and the databases and services of
    /// Example Website, once each.
    pub fn answer_databases(&self) {
        self.answer_projects();
        self.api
            .reply("listDatabases", FakeResponse::new(200, databases()));
        self.api
            .reply("listServices", FakeResponse::new(200, services()));
    }
}
