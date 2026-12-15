#![cfg(unix)]
//! One generated operation, compiled against a real handler.
//!
//! `GetInstallation` is implemented over the domain read path and registered
//! through the generated `register_get_installation`. Its answer must equal
//! what the daemon's router returns for the same request.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use canaveral_api::server::{
    register_get_installation, BoxedCall, Context, GetInstallation, RawRequest, Registrar,
};
use canaveral_api::{GetInstallationParams, GetInstallationResponse, OperationId, Problem};
use canaveral_domain::{
    Actor, Applied, Command, CommandV2, CredentialKind, Fingerprint, MemoryStore, Mutation,
    Operation, Outcome, PasswordHash, Query, QueryKind, Resource, Store, Subject, View,
};
use canaverald::{initialise, serve_ports, ApiPorts, BoundListener, CapabilityPorts, ListenConfig};
use uuid::Uuid;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The real read path: the domain store, asked for the installation.
struct InstallationReader {
    store: Arc<MemoryStore>,
    actor: Actor,
}

/// The explicit conversion from the domain value to the contract's type. The
/// owner adapters own conversions later; this one is deliberately by hand.
fn convert(installation: canaveral_domain::Installation) -> canaveral_api::Installation {
    canaveral_api::Installation {
        created_at: installation.created_at.try_into().unwrap(),
        id: installation.id.to_string().try_into().unwrap(),
        name: installation.name.try_into().unwrap(),
        version: installation.version.try_into().unwrap(),
    }
}

impl GetInstallation for InstallationReader {
    async fn get_installation(
        &self,
        _cx: &Context,
        _params: GetInstallationParams,
    ) -> Result<GetInstallationResponse, Problem> {
        let read = self
            .store
            .read(Query {
                actor: self.actor,
                at: now(),
                kind: QueryKind::Get(Subject::Installation),
            })
            .await
            .unwrap()
            .unwrap();
        let View::Resource(Resource::Installation(installation)) = read.value else {
            panic!("the installation read returned another view")
        };
        Ok(GetInstallationResponse::Ok(convert(installation)))
    }
}

#[derive(Default)]
struct Calls(Mutex<BTreeMap<&'static str, BoxedCall>>);

impl Registrar for Calls {
    fn add(&mut self, operation: &'static canaveral_api::Operation, call: BoxedCall) {
        self.0.lock().unwrap().insert(operation.id.as_str(), call);
    }
}

async fn propose(store: &MemoryStore, actor: Actor, mutation: Mutation) {
    let Outcome::V1(applied) = store
        .propose(Command::V2(CommandV2 {
            actor,
            at: now(),
            operation: Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(b"generated handler test"),
            }),
            if_match: None,
            mutation,
        }))
        .await
        .unwrap();
    if let Applied::Rejected(code) = applied {
        panic!("fixture rejected: {}", code.code());
    }
}

#[tokio::test]
async fn generated_get_installation_matches_the_router() {
    let store = Arc::new(MemoryStore::default());
    let work = tempfile::tempdir().unwrap();
    let setup = initialise(&*store, work.path(), "Canaveral", "Node", false)
        .await
        .unwrap()
        .setup_credential
        .unwrap();

    // Sign an operator in, as tests/http.rs does.
    let setup = CredentialKind::Setup.verifier(&setup).unwrap();
    let account = setup.setup_account_id();
    propose(
        &store,
        Actor::Setup(setup),
        Mutation::RedeemSetup {
            account_id: account,
            display_name: "Test account".into(),
            password: PasswordHash::prepare("canaveral test credential password sentinel").unwrap(),
        },
    )
    .await;
    let token = CredentialKind::Session.generate().unwrap();
    let verifier = CredentialKind::Session.verifier(&token).unwrap();
    propose(
        &store,
        Actor::Internal,
        Mutation::SignIn {
            account_id: account,
            checked_version: 1,
            session_id: Uuid::new_v4(),
            verifier,
            expires_at: now() + 1800,
        },
    )
    .await;

    // What the router answers.
    let listener = BoundListener::bind(ListenConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        ..ListenConfig::default()
    })
    .await
    .unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn({
        let store = store.clone();
        async move {
            let ports = ApiPorts {
                store,
                diagnostics: None,
                capabilities: CapabilityPorts::Refusing,
            };
            serve_ports(listener, ports, async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
        }
    });
    let reply = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
        .get(format!("http://{address}/api/v1/installation"))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    let routed: serde_json::Value = reply.json().await.unwrap();
    let _ = stop.send(());
    server.await.unwrap();

    // What the generated registration answers.
    let mut calls = Calls::default();
    register_get_installation(
        &mut calls,
        Arc::new(InstallationReader {
            store: store.clone(),
            actor: Actor::Session(verifier),
        }),
    );
    let call = calls
        .0
        .lock()
        .unwrap()
        .get(OperationId::GetInstallation.as_str())
        .cloned()
        .expect("the operation is registered");
    let operation = canaveral_api::operation(OperationId::GetInstallation);
    let response = call(Context::new(operation), RawRequest::default()).await;
    assert_eq!(response.status, 200);
    let generated: serde_json::Value = serde_json::from_slice(&response.body).unwrap();

    assert_eq!(generated, routed);
}
