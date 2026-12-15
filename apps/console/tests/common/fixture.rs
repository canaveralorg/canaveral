//! A fake installation and a session file of its own, shared by the tests and
//! by `examples/snapshot`. The people and organisations are made up.

use canaveral_console::api::Connection;
use canaveral_sdk::{
    generate_credential,
    stored::SessionStore,
    testing::{FakeApi, FakeResponse},
    ApiOrigin, CredentialKind,
};
use serde_json::{json, Value};
use tempfile::TempDir;

/// A fake installation and a session file in a folder of its own.
pub struct Fixture {
    pub api: FakeApi,
    pub store: SessionStore,
    _folder: TempDir,
}

impl Fixture {
    /// Nobody has signed in.
    pub fn signed_out() -> Self {
        let folder = tempfile::tempdir().unwrap();
        Self {
            api: FakeApi::new(),
            store: SessionStore::new(folder.path().join("session.json")),
            _folder: folder,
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

    pub fn connection(&self) -> Connection {
        Connection::new(self.api.client(), self.store.clone())
    }

    /// The API knows Ada Example, a member of two organisations.
    pub fn answer_me(&self) {
        self.api.reply("getMe", FakeResponse::new(200, me()));
        self.api
            .reply("listOrganisations", FakeResponse::new(200, organisations()));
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
              "state": "active", "createdAt": 1, "memberCount": 3, "projectCount": 2 },
            { "id": "7e000000-0000-4000-8000-000000000002", "name": "Example Works",
              "state": "active", "createdAt": 1, "memberCount": 9, "projectCount": 4 },
        ],
        "nextCursor": null,
        "watchCursor": "c1",
    })
}
