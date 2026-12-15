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
