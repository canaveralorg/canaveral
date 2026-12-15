//! The SDK replays the first-release exchange corpus that the daemon's HTTP
//! tests record: each operation sends exactly the recorded request and
//! decodes the recorded response.

#[path = "support/replay.rs"]
mod replay;

use axum::{
    extract::ws::{CloseFrame, Message, WebSocketUpgrade},
    http::{HeaderMap, Method, Uri},
    response::IntoResponse,
    routing::get,
    Router,
};
use canaveral_sdk::{
    generate_credential, ApiOrigin, ApiResponse, Body, Call, CanaveralClient, ClientOptions,
    CredentialKind, Credentials, Error, GetServiceOptions, ListOptions, Uuid, WatchScope,
};
use replay::{Replay, State};
use serde_json::{json, Value};
use std::sync::Arc;

const PROTOCOL: &str = "canaveral.watch.v1";

/// Exchanges whose request the SDK cannot send, and why.
const NOT_SENT: &[(&str, &str)] = &[
    (
        "editInstallationUnconditional",
        "every SDK edit carries If-Match",
    ),
    (
        "watchWithoutProtocol",
        "the SDK always offers the watch protocol",
    ),
    (
        "watchUnknownProtocol",
        "the SDK always offers the watch protocol",
    ),
];

/// The watch answers with its recorded frames when the protocol is offered.
fn watch(state: Arc<State>) -> Router {
    let handler = move |upgrade: WebSocketUpgrade, method: Method, uri: Uri, headers: HeaderMap| {
        let state = Arc::clone(&state);
        async move {
            let Some(exchange) = state.take(&method, &uri, &headers, &[]) else {
                return axum::http::StatusCode::NOT_IMPLEMENTED.into_response();
            };
            if exchange["response"]["status"] != 101 {
                return replay::respond(exchange);
            }
            let frames = exchange["frames"].as_array().unwrap().clone();
            upgrade
                .protocols([PROTOCOL])
                .on_upgrade(async move |mut socket| {
                    for frame in frames {
                        let message = match frame.get("close") {
                            Some(code) => Message::Close(Some(CloseFrame {
                                code: code.as_u64().unwrap() as u16,
                                reason: "".into(),
                            })),
                            None => Message::Text(frame.to_string().into()),
                        };
                        if socket.send(message).await.is_err() {
                            return;
                        }
                    }
                    while let Some(Ok(_)) = socket.recv().await {}
                })
                .into_response()
        }
    };
    Router::new().route("/api/v1/watch", get(handler))
}

fn client(origin: &str) -> CanaveralClient {
    let token = generate_credential(CredentialKind::Session).unwrap();
    let credentials = Credentials::bearer(token.expose().to_owned()).unwrap();
    let mut options = ClientOptions::new(
        ApiOrigin::new(origin.parse().unwrap()).unwrap(),
        credentials,
    );
    options.read_retries = 0;
    options.mutation_retries = 0;
    CanaveralClient::new(options).unwrap()
}

/// The IDs in a recorded path, in order.
fn ids(exchange: &Value) -> Vec<Uuid> {
    exchange["request"]["path"]
        .as_str()
        .unwrap()
        .split('/')
        .filter_map(|segment| segment.parse().ok())
        .collect()
}

/// The SDK call for a recorded exchange, or `None` when the recorded request
/// carries no precondition that the SDK would send.
fn call(client: &CanaveralClient, exchange: &Value) -> Option<Call> {
    let request = &exchange["request"];
    let id = ids(exchange);
    let version = request["headers"]["if-match"]
        .as_str()
        .map(|tag| tag.trim_matches('"').parse::<u64>().unwrap());
    fn body<T>(request: &Value) -> Body<T> {
        Body::raw(request["body"].clone())
    }
    let call = match exchange["operationId"].as_str().unwrap() {
        "redeemSetup" => client.redeem_setup(body(request)).untyped(),
        "signIn" => client.sign_in(id[0], body(request)).untyped(),
        "signOut" => client.sign_out().untyped(),
        "getMe" => client.get_me().untyped(),
        "editMe" => client.edit_me(version?, body(request)).untyped(),
        "getInstallation" => client.get_installation().untyped(),
        "editInstallation" => client.edit_installation(version?, body(request)).untyped(),
        "getInstallationDiagnostics" => client.get_installation_diagnostics().untyped(),
        "listNodes" => client.list_nodes(ListOptions::default()).untyped(),
        "createOrganisation" => client.create_organisation(id[0], body(request)).untyped(),
        "listOrganisations" => client.list_organisations(ListOptions::default()).untyped(),
        "getOrganisation" => client.get_organisation(id[0]).untyped(),
        "createOrganisationMember" => client
            .create_organisation_member(id[0], id[1], body(request))
            .untyped(),
        "createProject" => client.create_project(id[0], id[1], body(request)).untyped(),
        "editProject" => client
            .edit_project(id[0], id[1], version?, body(request))
            .untyped(),
        "createProjectMember" => client
            .create_project_member(id[0], id[1], id[2], body(request))
            .untyped(),
        "createProjectKey" => client
            .create_project_key(id[0], id[1], id[2], body(request))
            .untyped(),
        "deleteProjectKey" => client
            .delete_project_key(id[0], id[1], id[2], version?)
            .untyped(),
        "createService" => client
            .create_service(id[0], id[1], id[2], body(request))
            .untyped(),
        "editService" => client
            .edit_service(id[0], id[1], id[2], version?, body(request))
            .untyped(),
        "getService" => client
            .get_service(id[0], id[1], id[2], GetServiceOptions::default())
            .untyped(),
        "getEphemeral" => client.get_ephemeral(id[0], id[1], id[2]).untyped(),
        other => panic!("the SDK test has no call for {other}"),
    };
    Some(match request["headers"]["operation-id"].as_str() {
        Some(operation) => call.operation_id(operation.parse().unwrap()),
        None => call,
    })
}

fn header<T: std::str::FromStr>(exchange: &Value, name: &str) -> Option<T> {
    let value = exchange["response"]["headers"][name].as_str()?;
    value.trim_matches('"').parse().ok()
}

/// What the SDK decoded equals what the daemon sent.
fn decoded(exchange: &Value, result: Result<ApiResponse, Error>) {
    let name = &exchange["name"];
    let response = &exchange["response"];
    let status = response["status"].as_u64().unwrap() as u16;
    match result {
        Ok(decoded) => {
            assert_eq!(decoded.status, status, "{name}");
            assert_eq!(decoded.data, response["body"], "{name}");
            assert_eq!(decoded.version, header(exchange, "etag"), "{name}");
            assert_eq!(
                decoded.logical_time,
                header(exchange, "canaveral-logical-time"),
                "{name}"
            );
            assert_eq!(
                decoded.expires_at,
                header(exchange, "canaveral-expires-at"),
                "{name}"
            );
            assert_eq!(
                decoded.remaining_seconds,
                header(exchange, "canaveral-remaining-seconds"),
                "{name}"
            );
        }
        Err(Error::Api(error)) => {
            assert_eq!(error.status, status, "{name}");
            assert_eq!(
                json!(error.problem.code.as_str()),
                response["body"]["code"],
                "{name}"
            );
            assert_eq!(
                error.problem.title.as_deref(),
                response["body"]["title"].as_str(),
                "{name}"
            );
            assert_eq!(
                error.retry_after.as_deref(),
                response["headers"]["retry-after"].as_str(),
                "{name}"
            );
            assert_eq!(error.version, header(exchange, "etag"), "{name}");
        }
        Err(error) => panic!("{name}: {error:?}"),
    }
}

/// Follow a recorded watch and compare its messages with the frames.
async fn follow(client: &CanaveralClient, exchange: &Value) {
    let name = &exchange["name"];
    let id = |field: &str| -> Uuid {
        let query = exchange["request"]["query"].as_str().unwrap();
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{field}=")))
            .unwrap()
            .parse()
            .unwrap()
    };
    let cursor = exchange["request"]["query"]
        .as_str()
        .unwrap()
        .split('&')
        .find_map(|pair| pair.strip_prefix("cursor="))
        .map(str::to_owned);
    let scope = WatchScope::Project {
        organisation_id: id("organisationId"),
        project_id: id("projectId"),
    };
    let mut watch = client.watch_once(scope, cursor).await.unwrap();
    for frame in exchange["frames"].as_array().unwrap() {
        if frame.get("close").is_some() {
            break;
        }
        let next = watch.next().await.unwrap();
        if frame["type"] == "problem" {
            let Err(Error::Api(error)) = next else {
                panic!("{name}: expected the refusal, got {next:?}")
            };
            assert_eq!(
                json!(error.problem.code.as_str()),
                frame["problem"]["code"],
                "{name}"
            );
            continue;
        }
        let message = next.unwrap();
        assert_eq!(&message.body, frame, "{name}");
        assert_eq!(message.cursor, frame["cursor"].as_str().unwrap(), "{name}");
        assert_eq!(message.resource_version, frame["resourceVersion"].as_u64());
    }
}

#[tokio::test]
async fn the_sdk_replays_the_first_release_corpus() {
    let api = Replay::start_with(watch).await;
    let client = client(&api.origin);
    let mut replayed = 0;
    for exchange in replay::corpus() {
        let name = exchange["name"].as_str().unwrap();
        if let Some((_, reason)) = NOT_SENT.iter().find(|(skipped, _)| *skipped == name) {
            assert!(
                exchange["operationId"] == "watch" || call(&client, exchange).is_none(),
                "{name} is skipped because {reason}"
            );
            continue;
        }
        if exchange["operationId"] == "watch" {
            follow(&client, exchange).await;
        } else {
            let call = call(&client, exchange).unwrap_or_else(|| panic!("{name} has no SDK call"));
            decoded(exchange, call.await);
        }
        let requests = api.requests();
        assert_eq!(
            requests,
            [exchange["request"].clone()],
            "{name} on the wire"
        );
        replayed += 1;
    }
    assert_eq!(replayed + NOT_SENT.len(), replay::corpus().len());
}

/// The replay itself refuses what the corpus does not hold.
#[tokio::test]
async fn an_unrecorded_request_is_not_answered() {
    let api = Replay::start().await;
    let client = client(&api.origin);
    let error = client
        .get_organisation(Uuid::from_u128(1))
        .await
        .unwrap_err();
    assert!(!matches!(error, Error::Api(_)), "{error:?}");
}
