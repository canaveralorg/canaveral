//! What the client does with the API's answers, against the API in memory.

use canaveral_sdk::{
    collect_pages,
    testing::{FakeApi, FakeResponse, FakeStream},
    ApiOrigin, Body, Call, CanaveralClient, CapabilityCall, CapabilitySession, ClientOptions,
    CredentialKind, Credentials, Error, ErrorCode, ListOptions, UncertainMutationError,
    UncertainReason, Uuid, WatchEvent, WatchKind, WatchScope,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

fn credentials(kind: CredentialKind) -> Credentials {
    let token = canaveral_sdk::generate_credential(kind).unwrap();
    let token = token.expose().to_owned();
    match kind {
        CredentialKind::ProjectKey => Credentials::project_key(token),
        CredentialKind::LeaseKey => Credentials::lease_key(token),
        _ => Credentials::bearer(token),
    }
    .unwrap()
}

/// A signed-in client that repeats nothing by itself.
fn client(api: &FakeApi) -> CanaveralClient {
    let origin = ApiOrigin::new("http://localhost".parse().unwrap()).unwrap();
    let mut options = ClientOptions::new(origin, credentials(CredentialKind::Session));
    options.read_retries = 0;
    options.mutation_retries = 0;
    api.client_with(options)
}

fn uncertain<T>(result: Result<T, Error>) -> UncertainMutationError {
    match result {
        Err(Error::UncertainMutation(error)) => *error,
        Err(error) => panic!("expected an unknown outcome, got {error:?}"),
        Ok(_) => panic!("expected an unknown outcome, got a success"),
    }
}

#[tokio::test]
async fn database_binding_sends_explicit_null_and_decodes_a_write_receipt() {
    use canaveral_sdk::types::{BindDatabaseResponse, DatabaseBinding};

    let api = FakeApi::new();
    let organisation = Uuid::new_v4();
    let project = Uuid::new_v4();
    let database = Uuid::new_v4();
    let service = Uuid::new_v4();
    for (version, service_id) in [(1, Some(service)), (2, None)] {
        api.reply(
            "bindDatabase",
            FakeResponse::new(200, json!({"version": version + 1}))
                .header("ETag", &format!("\"{}\"", version + 1)),
        );
        let response = client(&api)
            .bind_database(
                organisation,
                project,
                database,
                version,
                DatabaseBinding { service_id },
            )
            .await
            .unwrap();
        let BindDatabaseResponse::PermanentWriteReceipt(receipt) = response.value().unwrap().value
        else {
            panic!("expected a database write receipt");
        };
        assert_eq!(receipt.version, version + 1);
        assert_eq!(response.untyped().version, Some(version + 1));
        let request = api.requests().pop().unwrap();
        assert_eq!(
            request.path,
            format!("/organisations/{organisation}/projects/{project}/databases/{database}")
        );
        assert_eq!(request.expected_version, Some(version));
        assert!(request.operation_id.is_some());
        assert_eq!(request.body, json!({"serviceId": service_id}));
    }
}

#[tokio::test]
async fn a_response_keeps_unknown_fields_and_reports_its_headers() {
    let api = FakeApi::new();
    let body = json!({"name": "Research", "introducedLater": {"deep": [1]}});
    let response = FakeResponse::new(200, body.clone())
        .header("ETag", "\"7\"")
        .header("Canaveral-Logical-Time", "100")
        .header("Canaveral-Expires-At", "160")
        .header("Canaveral-Remaining-Seconds", "60");
    api.reply("getMe", response);
    let response = client(&api).get_me().await.unwrap();
    assert_eq!(response.data, body);
    assert_eq!(response.version, Some(7));
    assert_eq!(response.logical_time, Some(100));
    assert_eq!(response.expires_at, Some(160));
    assert_eq!(response.remaining_seconds, Some(60));
    assert!(!format!("{response:?}").contains("Research"));
    let wrong: Result<Vec<u8>, _> = response.decode();
    assert!(matches!(wrong, Err(Error::InvalidResponse(error)) if error.status == 200));
}

#[tokio::test]
async fn a_refusal_is_typed_and_a_different_body_is_not_a_refusal() {
    let api = FakeApi::new();
    let client = client(&api);
    let node = Uuid::new_v4();
    let conflict = FakeResponse::problem(412, "version_conflict").header("ETag", "\"9\"");
    api.reply("editNode", conflict);
    let error = client
        .edit_node(node, 4, Body::raw(json!({})))
        .await
        .unwrap_err()
        .clone();
    assert_eq!(error.code(), Some(&ErrorCode::VersionConflict));
    assert_eq!(error.status(), Some(412));
    assert_eq!(error.current_version(), Some(9));
    assert!(!error.is_transient());

    let limited = FakeResponse::problem(429, "rate_limited").header("Retry-After", "7");
    api.reply("getMe", limited);
    let error = client.get_me().await.unwrap_err();
    assert_eq!(error.retry_after(), Some(Duration::from_secs(7)));
    assert!(error.is_transient());

    let mut leader = FakeResponse::problem(421, "control_leader_required");
    leader = leader.header("Canaveral-Leader", "192.0.2.1:8443");
    api.reply("getMe", leader);
    let error = client.get_me().await.unwrap_err();
    let leader = error.api_error().unwrap().leader.unwrap();
    assert_eq!(leader.to_string(), "192.0.2.1:8443");

    api.reply("getMe", FakeResponse::new(502, json!("proxy")));
    let error = client.get_me().await.unwrap_err();
    assert!(matches!(&error, Error::InvalidResponse(error) if error.status == 502));
    assert!(error.code().is_none() && error.is_transient());
}

#[tokio::test(start_paused = true)]
async fn an_unknown_outcome_stays_unknown_until_the_operation_succeeds() {
    let api = FakeApi::new();
    let client = client(&api);
    let organisation = Uuid::new_v4();
    let body = json!({"name": "Research"});
    let call = client.create_organisation(organisation, Body::raw(body.clone()));

    api.disconnect("createOrganisation");
    let lost = uncertain(call.send().await);
    assert_eq!(lost.reason, UncertainReason::Transport);
    assert!(lost.can_retry() && lost.retry_at.is_some());

    api.reply(
        "createOrganisation",
        FakeResponse::problem(503, "unavailable"),
    );
    let failed = uncertain(lost.retry().await);
    assert_eq!(failed.reason, UncertainReason::Server);

    // The session expired, which says nothing about the first request.
    let expired = FakeResponse::problem(401, "unauthenticated");
    api.reply("createOrganisation", expired);
    let refused = uncertain(failed.retry().await);
    assert_eq!(refused.reason, UncertainReason::Refused);
    let code = &refused.api_error.as_ref().unwrap().problem.code;
    assert_eq!(code, &ErrorCode::Unauthenticated);

    // A replay needs a session of the same account: a key is another
    // principal, and so is another account.
    let account = Uuid::from_u128(7);
    let key = credentials(CredentialKind::ProjectKey);
    let unsent = uncertain(refused.retry_with(key, account).await);
    assert!(matches!(unsent.cause, Error::InvalidRequest { .. }));
    let me = |id: u128| FakeResponse::new(200, json!({"account": {"id": Uuid::from_u128(id)}}));
    api.reply("getMe", me(8));
    let session = credentials(CredentialKind::Session);
    let other = uncertain(refused.retry_with(session.clone(), account).await);
    assert!(matches!(other.cause, Error::InvalidRequest { .. }));

    api.reply("getMe", me(7));
    api.reply("createOrganisation", FakeResponse::new(201, json!({})));
    let replay = refused.retry_with(session, account).await;
    assert_eq!(replay.unwrap().status, 201);

    let requests: Vec<_> = api
        .requests()
        .into_iter()
        .filter(|request| request.operation != "getMe")
        .collect();
    assert_eq!(requests.len(), 4);
    assert!(requests[0].operation_id.is_some());
    assert_eq!(requests[0].operation_id, lost.operation_id);
    assert_eq!(requests[0].body, body);
    assert!(requests.iter().all(|request| *request == requests[0]));
}

#[tokio::test]
async fn a_cancelled_mutation_can_be_asked_for_again() {
    let api = FakeApi::new();
    let client = client(&api);
    let call = client.revoke_join_token(Uuid::new_v4(), 3);
    assert!(!call.may_have_committed());

    api.hang("revokeJoinToken");
    let waiting = tokio::spawn(call.clone().send());
    while api.requests().is_empty() {
        tokio::task::yield_now().await;
    }
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    assert!(call.may_have_committed());
    // Naming the ID it already has keeps what the call showed.
    let id = api.requests()[0].operation_id.unwrap();
    assert!(call.clone().operation_id(id).may_have_committed());
    assert!(!call
        .clone()
        .operation_id(Uuid::new_v4())
        .may_have_committed());

    // Only a success settles it now.
    let missing = FakeResponse::problem(404, "not_found");
    api.reply("revokeJoinToken", missing);
    let refused = uncertain(call.clone().send().await);
    assert_eq!(refused.reason, UncertainReason::Refused);
    api.reply("revokeJoinToken", FakeResponse::new(204, Value::Null));
    assert_eq!(call.send().await.unwrap().status, 204);

    let requests = api.requests();
    assert_eq!(requests[0].expected_version, Some(3));
    assert!(requests.iter().all(|request| *request == requests[0]));
}

#[tokio::test]
async fn a_late_refusal_keeps_what_another_attempt_showed() {
    let api = FakeApi::new();
    let call = client(&api).create_organisation(Uuid::new_v4(), Body::raw(json!({})));
    let late = api.reply_later("createOrganisation");
    api.reply("createOrganisation", FakeResponse::new(201, json!({})));
    let first = tokio::spawn(call.clone().send());
    while api.requests().is_empty() {
        tokio::task::yield_now().await;
    }
    // A second clone sends the same operation, and it commits.
    call.clone().send().await.unwrap();
    // Then the first attempt is refused before the daemon looked it up.
    late.send(FakeResponse::problem(401, "unauthenticated"));
    let first = uncertain(first.await.unwrap());
    assert_eq!(first.reason, UncertainReason::Refused);
    assert!(call.may_have_committed());
}

#[tokio::test]
async fn no_retry_after_value_overflows_the_clock() {
    let api = FakeApi::new();
    let call = client(&api).create_organisation(Uuid::new_v4(), Body::raw(json!({})));
    let busy =
        FakeResponse::problem(503, "unavailable").header("retry-after", "18446744073709551615");
    api.reply("createOrganisation", busy.clone());
    let error = uncertain(call.send().await);
    let latest = std::time::SystemTime::now() + Duration::from_secs(60 * 60);
    assert!(error.retry_at.unwrap() <= latest);
    assert_eq!(
        error.cause.retry_after(),
        Some(Duration::from_secs(60 * 60))
    );

    // A watch waits no longer either.
    let client = client(&api);
    let mut watch = client.watch_resources(WatchScope::Installation, None);
    api.reply("watchResources", busy);
    let event = tokio::time::timeout(Duration::from_secs(1), watch.next()).await;
    assert!(matches!(event, Ok(Some(Ok(WatchEvent::Reconnecting)))));
}

#[tokio::test]
async fn a_definite_refusal_leaves_nothing_uncertain() {
    let api = FakeApi::new();
    let call = client(&api).create_organisation(Uuid::new_v4(), Body::raw(json!({})));
    for _ in 0..2 {
        let denied = FakeResponse::problem(403, "permission_denied");
        api.reply("createOrganisation", denied);
        let error = call.clone().send().await.unwrap_err();
        assert!(matches!(error, Error::Api(error) if error.status == 403));
        assert!(!call.may_have_committed());
    }
}

#[tokio::test]
async fn sign_in_is_never_replayed() {
    let api = FakeApi::new();
    let call = api
        .client()
        .sign_in(Uuid::new_v4(), Body::raw(json!({"password": "hunter2"})));
    assert!(!format!("{call:?}").contains("hunter2"));
    api.disconnect("signIn");
    let error = uncertain(call.clone().send().await);
    assert!(!error.can_retry());
    uncertain(error.retry().await);
    uncertain(call.send().await);
    assert_eq!(api.requests().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_default_client_repeats_once() {
    let api = FakeApi::new();
    let client = api.client();
    api.reply("getMe", FakeResponse::problem(408, "request_timeout"));
    api.reply("getMe", FakeResponse::new(200, json!({})));
    client.get_me().await.unwrap();
    api.reply("getMe", FakeResponse::problem(503, "unavailable"));
    client.get_me().await.unwrap_err();
    assert_eq!(api.requests().len(), 3);

    api.disconnect("createOrganisation");
    api.disconnect("createOrganisation");
    uncertain(
        client
            .create_organisation(Uuid::new_v4(), Body::raw(json!({})))
            .await,
    );
    let requests = api.requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[3], requests[4]);
}

#[tokio::test]
async fn pages_are_collected_with_the_first_checkpoint() {
    let api = FakeApi::new();
    let client = client(&api);
    let page = |item: u8, next: Option<&str>, watch: &str| {
        FakeResponse::new(
            200,
            json!({"items": [item], "nextCursor": next, "watchCursor": watch}),
        )
    };
    api.reply("listOrganisations", page(1, Some("second"), "w1"));
    api.reply("listOrganisations", page(2, None, "w2"));
    let list = client.clone();
    let collected = collect_pages(move |cursor| {
        let limit = Some(200);
        list.list_organisations(ListOptions { cursor, limit })
    })
    .await
    .unwrap();
    assert_eq!(collected.items, [json!(1), json!(2)]);
    assert_eq!(collected.watch_cursor.as_deref(), Some("w1"));
    let requests = api.requests();
    let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    assert_eq!(requests[0].query, [pair("limit", "200")]);
    let second = [pair("cursor", "second"), pair("limit", "200")];
    assert_eq!(requests[1].query, second);
}

fn checkpoint(cursor: &str) -> Value {
    json!({"version": 1, "type": "checkpoint", "cursor": cursor})
}

fn upsert(cursor: &str, id: Uuid, version: u64) -> Value {
    json!({
        "version": 1, "type": "upsert", "cursor": cursor, "subject": {"kind": "node", "id": id},
        "resourceVersion": version, "resource": {"name": "mac-1"},
    })
}

fn last_cursor(api: &FakeApi) -> Option<String> {
    let request = api.requests().pop().unwrap();
    let mut query = request.query.into_iter();
    query.find(|(name, _)| name == "cursor").map(|pair| pair.1)
}

#[tokio::test(start_paused = true)]
async fn a_watch_relists_resumes_and_reports_its_state() {
    let api = FakeApi::new();
    let mut watch = client(&api).watch_resources(WatchScope::Installation, None);
    let mut next = async || watch.next().await.unwrap().unwrap();

    let first = api.accept("watchResources");
    first.send(checkpoint("c1"));
    assert_eq!(next().await, WatchEvent::Relist);
    assert_eq!(last_cursor(&api), None);
    assert_eq!(next().await, WatchEvent::Live);
    assert!(matches!(next().await, WatchEvent::Message(one) if one.kind == WatchKind::Checkpoint));
    let node = Uuid::new_v4();
    first.send(upsert("c2", node, 4));
    let WatchEvent::Message(message) = next().await else {
        panic!("expected a message");
    };
    assert_eq!(message.kind, WatchKind::Upsert);
    assert_eq!(message.resource_version, Some(4));
    assert_eq!(message.body["resource"]["name"], "mac-1");
    let subject = message.subject.unwrap();
    assert_eq!((subject.kind.as_str(), subject.id), ("node", node));

    // A lost connection resumes after the last message.
    drop(first);
    assert_eq!(next().await, WatchEvent::Reconnecting);
    api.reply("watchResources", FakeResponse::problem(503, "unavailable"));
    assert_eq!(next().await, WatchEvent::Reconnecting);
    let second = api.accept("watchResources");
    second.send(checkpoint("c3"));
    assert_eq!(next().await, WatchEvent::Live);
    assert_eq!(last_cursor(&api).as_deref(), Some("c2"));
    assert!(matches!(next().await, WatchEvent::Message(_)));

    // An expired cursor starts again.
    second.send(json!({"type": "problem", "problem": {
        "status": 410, "code": "cursor_expired", "title": "Cursor expired",
    }}));
    assert_eq!(next().await, WatchEvent::Reconnecting);
    let third = api.accept("watchResources");
    third.send(checkpoint("c9"));
    assert_eq!(next().await, WatchEvent::Relist);
    assert_eq!(last_cursor(&api), None);
    assert_eq!(next().await, WatchEvent::Live);
    assert!(matches!(next().await, WatchEvent::Message(_)));

    third.close(4401);
    assert_eq!(next().await, WatchEvent::SignedOut);
    assert!(watch.next().await.is_none());
}

#[tokio::test]
async fn a_watch_ends_without_access_and_on_a_message_it_cannot_read() {
    let api = FakeApi::new();
    let client = client(&api);
    let scope = WatchScope::Project {
        organisation_id: Uuid::new_v4(),
        project_id: Uuid::new_v4(),
    };
    let denied = FakeResponse::problem(403, "permission_denied");
    api.reply("watchResources", denied);
    let mut watch = client.watch_resources(scope, Some("c1".into()));
    let event = watch.next().await.unwrap().unwrap();
    assert_eq!(event, WatchEvent::AccessLost);
    assert!(watch.next().await.is_none());
    assert_eq!(api.requests()[0].query.len(), 4);

    let id = Uuid::new_v4();
    let without = |field: &str| {
        let mut frame = upsert("c2", id, 3);
        frame.as_object_mut().unwrap().remove(field);
        frame
    };
    let mut delete = without("resource");
    delete["type"] = json!("delete");
    let mut newer = checkpoint("c2");
    newer["version"] = json!(2);
    // Each is a protocol error: the cursor never moves past a change that
    // the SDK cannot read completely.
    for frame in [
        json!({"version": 1, "type": "rename", "cursor": "c2"}),
        json!({"version": 1, "type": "delete", "cursor": "c2"}),
        without("resource"),
        without("resourceVersion"),
        without("version"),
        {
            delete.as_object_mut().unwrap().remove("resourceVersion");
            delete
        },
        newer,
    ] {
        api.accept("watchResources").send(frame);
        let mut watch = client.watch_resources(scope, Some("c1".into()));
        let error = watch.next().await.unwrap().unwrap_err();
        assert!(matches!(error, Error::InvalidResponse(_)), "{error:?}");
        assert!(watch.next().await.is_none());
    }
}

#[tokio::test]
async fn a_watch_message_over_the_limit_ends_the_watch() {
    let api = FakeApi::new();
    let server = api.accept("watchResources");
    server.send(checkpoint("c1"));
    server.send(checkpoint(&"c".repeat(128 * 1024)));
    let mut watch = client(&api).watch_resources(WatchScope::Installation, None);
    assert_eq!(watch.next().await.unwrap().unwrap(), WatchEvent::Relist);
    assert_eq!(watch.next().await.unwrap().unwrap(), WatchEvent::Live);
    assert!(matches!(
        watch.next().await,
        Some(Ok(WatchEvent::Message(_)))
    ));
    // The same message would come again after a reconnect, so it is final.
    let error = watch.next().await.unwrap().unwrap_err();
    assert!(
        matches!(error, Error::ResponseTooLarge { limit: 131072 }),
        "{error:?}"
    );
    assert!(!error.is_transient());
    assert!(watch.next().await.is_none());
}

#[tokio::test]
async fn dropping_a_stream_closes_it() {
    let api = FakeApi::new();
    let mut server = api.accept("watchResources");
    server.send(checkpoint("c1"));
    let mut watch = client(&api).watch_resources(WatchScope::Installation, None);
    watch.next().await.unwrap().unwrap();
    drop(watch);
    assert_eq!(server.receive().await, None);
}

fn session(api: &FakeApi) -> CapabilitySession {
    let id = Uuid::new_v4;
    let key = credentials(CredentialKind::LeaseKey);
    client(api).capability_session(id(), id(), id(), id(), key)
}

fn operation(name: &str, mutation: Option<u64>) -> CapabilityCall {
    CapabilityCall {
        channel: Uuid::nil(),
        operation: name.into(),
        mutation,
        arguments: json!({}),
    }
}

#[tokio::test]
async fn capability_operations_carry_the_identity_they_need() {
    let api = FakeApi::new();
    let session = session(&api);
    for (name, mutation, path, named) in [
        ("files.read", None, "files.read", false),
        ("files.mkdir", Some(2), "files.write", false),
        ("lifecycle.restart", None, "lifecycle.restart", true),
        ("../../key", None, "..%2F..%2Fkey", false),
    ] {
        api.reply("invokeCapability", FakeResponse::new(200, json!({})));
        session.invoke(operation(name, mutation)).await.unwrap();
        let request = api.requests().pop().unwrap();
        assert!(request.path.ends_with(&format!("/capabilities/{path}")));
        assert_eq!(request.operation_id.is_some(), named, "{name}");
        assert_eq!(request.body["request"]["operation"], name);
        assert_eq!(
            request.body["request"].get("mutation"),
            mutation.map(|id| json!(id)).as_ref()
        );
    }

    // A numbered mutation is replayed by its number, and a read is not.
    api.disconnect("invokeCapability");
    let lost = uncertain(session.invoke(operation("files.write", Some(3))).await);
    assert!(lost.operation_id.is_none() && lost.can_retry());
    api.disconnect("invokeCapability");
    let error = session.invoke(operation("files.read", None)).await;
    assert!(matches!(error, Err(Error::Transport(_))));
}

#[tokio::test]
async fn a_capability_connection_carries_calls_in_turn() {
    let api = FakeApi::new();
    let mut server = api.accept("streamCapabilities");
    let mut connection = session(&api).connect().await.unwrap();
    server.send(json!({"type": "result", "value": {"bytes": 3}}));
    let value = connection.call(operation("files.write", Some(1))).await;
    assert_eq!(value.unwrap(), json!({"bytes": 3}));
    let sent = server.receive().await.unwrap();
    assert_eq!(sent["request"]["version"], 1);
    assert_eq!(sent["request"]["mutation"], 1);
    server.send(json!({"type": "problem", "problem": {
        "status": 409, "code": "capability_replaced", "title": "Replaced",
    }}));
    let error = connection.call(operation("files.read", None)).await;
    assert_eq!(error.unwrap_err().status(), Some(409));
}

#[tokio::test(start_paused = true)]
async fn a_call_that_stops_waiting_closes_its_connection() {
    let api = FakeApi::new();
    let mut server = api.accept("streamCapabilities");
    let mut connection = session(&api).connect().await.unwrap();
    // The caller drops the call after the request went out.
    let read = connection.call(operation("files.read", None));
    assert!(tokio::time::timeout(Duration::from_millis(10), read)
        .await
        .is_err());
    assert!(server.receive().await.is_some());
    // Its reply arrives late and must not answer the next call.
    server.send(json!({"type": "result", "value": "the first call's"}));
    assert!(!connection.is_usable());
    let next = connection.call(operation("files.read", None)).await;
    assert!(
        matches!(next, Err(Error::InvalidRequest { .. })),
        "{next:?}"
    );
    assert_eq!(server.receive().await, None, "the connection is closed");

    // The same after the call's own time limit.
    let server = api.accept("streamCapabilities");
    let mut connection = session(&api).connect().await.unwrap();
    let read = connection.call(operation("files.read", None)).await;
    assert!(matches!(read, Err(Error::Transport(_))));
    server.send(json!({"type": "result", "value": "late"}));
    let next = connection.call(operation("files.read", None)).await;
    assert!(
        matches!(next, Err(Error::InvalidRequest { .. })),
        "{next:?}"
    );

    // A refusal is a whole reply, so the connection stays.
    let server = api.accept("streamCapabilities");
    let mut connection = session(&api).connect().await.unwrap();
    server.send(json!({"type": "problem", "problem": {"status": 404, "code": "not_found"}}));
    server.send(json!({"type": "result", "value": 2}));
    assert!(matches!(
        connection.call(operation("files.read", None)).await,
        Err(Error::Api(_))
    ));
    assert_eq!(
        connection
            .call(operation("files.read", None))
            .await
            .unwrap(),
        2
    );
}

#[tokio::test(start_paused = true)]
async fn a_capability_request_has_one_time_limit() {
    let api = FakeApi::new();
    let _server = api.accept("streamCapabilities");
    let session = session(&api);
    let request = session.request(operation("files.read", None)).await;
    assert!(matches!(request, Err(Error::Transport(_))));
}

#[tokio::test(start_paused = true)]
async fn a_terminal_is_followed_to_its_end() {
    let api = FakeApi::new();
    let mut server = api.accept("streamCapabilities");
    for (offset, data, eof) in [
        (5, "aGk=", false),
        (7, "", false),
        (7, "IQ==", false),
        (8, "", true),
    ] {
        server.send(json!({"type": "result", "value": {
            "earliest": 0, "output": {"offset": offset, "data": data, "eof": eof},
        }}));
    }
    let mut output = session(&api).terminal_output(Uuid::nil(), 1, 5);
    let mut text = Vec::new();
    while let Some(read) = output.next().await {
        text.extend(read.unwrap().output.data);
    }
    assert_eq!(text, b"hi!");
    for cursor in [5, 7, 7, 8] {
        let sent = server.receive().await.unwrap();
        let arguments = json!({"session": 1, "cursor": cursor});
        assert_eq!(sent["request"]["arguments"], arguments);
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_is_followed_until_its_output_ends() {
    let api = FakeApi::new();
    let server = api.accept("streamCapabilities");
    let range =
        |offset: u64, data: &str, eof: bool| json!({"offset": offset, "data": data, "eof": eof});
    for (state, stdout, eof) in [
        ("running", range(0, "aGk=", false), false),
        ("running", range(2, "", false), false),
        ("exited", range(2, "IQ==", false), false),
        ("exited", range(3, "", true), true),
    ] {
        server.send(json!({"type": "result", "value": {
            "state": state, "code": (state == "exited").then_some(0), "signal": null,
            "failure": null, "stdout": stdout, "stderr": range(0, "", eof),
        }}));
    }
    let mut output = session(&api).command_output(Uuid::nil(), 1, 0, 0);
    let mut reads = Vec::new();
    while let Some(read) = output.next().await {
        reads.push(read.unwrap());
    }
    assert_eq!(reads.len(), 3);
    let text: Vec<_> = reads
        .iter()
        .flat_map(|read| read.stdout.data.clone())
        .collect();
    assert_eq!(text, b"hi!");
    assert_eq!(reads[2].code, Some(0));
}

/// A valid PNG of grey RGB pixels: IHDR, one stored zlib block, IEND.
fn png(width: u32, height: u32) -> Vec<u8> {
    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    0xedb8_8320 ^ (crc >> 1)
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(image: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
        image.extend((data.len() as u32).to_be_bytes());
        let start = image.len();
        image.extend(kind);
        image.extend(data);
        let sum = crc(&image[start..]);
        image.extend(sum.to_be_bytes());
    }
    let mut header = Vec::new();
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    // Each row starts with filter type 0.
    let mut rows = Vec::new();
    for _ in 0..height {
        rows.push(0);
        rows.extend(std::iter::repeat_n(0x80, width as usize * 3));
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &rows {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    let length = rows.len() as u16;
    let mut data = vec![0x78, 0x01, 1];
    data.extend(length.to_le_bytes());
    data.extend((!length).to_le_bytes());
    data.extend(&rows);
    data.extend(((b << 16) | a).to_be_bytes());
    let mut image = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut image, b"IHDR", &header);
    chunk(&mut image, b"IDAT", &data);
    chunk(&mut image, b"IEND", &[]);
    image
}

fn send_image(server: &FakeStream, sequence: u64, image: &[u8], width: u32) {
    server.send(json!({"type": "frame", "frame": {
        "sequence": sequence, "width": width, "height": 2, "mime": "image/png",
        "manifest": {"bytes": image.len(), "sha256": format!("{:x}", Sha256::digest(image))},
    }}));
    for chunk in image.chunks(40) {
        server.send_binary(chunk.to_vec());
    }
    server.send(json!({"type": "frame_end", "sequence": sequence}));
}

#[tokio::test]
async fn a_display_yields_complete_images_and_grants_credit_for_each() {
    let api = FakeApi::new();
    let mut server = api.accept("streamCapabilities");
    server.send(json!({"type": "open"}));
    server.send(json!({"type": "resize", "width": 3, "height": 2}));
    let credit = json!({"type": "credit", "bytes": 4 * 1024 * 1024});
    let mut images = session(&api).display_frames(Uuid::nil(), 8);
    // The API sends an image only after the credit for it.
    let (first, ()) = tokio::join!(images.next(), async {
        let subscription = server.receive().await.unwrap();
        assert_eq!(subscription["request"]["operation"], "display.frames");
        assert_eq!(subscription["request"]["arguments"]["view"], 8);
        assert_eq!(server.receive().await.unwrap(), credit);
        send_image(&server, 1, &png(3, 2), 3);
    });
    let first = first.unwrap().unwrap();
    assert_eq!((first.sequence, first.width, first.height), (1, 3, 2));
    assert_eq!(first.png, png(3, 2));

    // No credit for the second image until the caller asks for it.
    tokio::task::yield_now().await;
    assert_eq!(server.try_receive(), None);
    let (second, ()) = tokio::join!(images.next(), async {
        assert_eq!(server.receive().await.unwrap(), credit);
        send_image(&server, 2, &png(3, 2), 3);
    });
    assert_eq!(second.unwrap().unwrap().sequence, 2);
    assert_eq!(server.try_receive(), None);
    drop(images);
    assert_eq!(server.receive().await, None);
}

#[tokio::test]
async fn a_display_refuses_an_image_that_its_manifest_does_not_describe() {
    let capture = async |prepare: fn(&FakeStream)| {
        let api = FakeApi::new();
        let server = api.accept("streamCapabilities");
        server.send(json!({"type": "open"}));
        prepare(&server);
        session(&api).capture_display(Uuid::nil(), 8).await
    };
    assert_eq!(
        capture(|server| send_image(server, 1, &png(3, 2), 3))
            .await
            .unwrap()
            .sequence,
        1
    );
    // The header disagrees with the announced width.
    let error = capture(|server| send_image(server, 1, &png(3, 2), 4)).await;
    assert!(matches!(error, Err(Error::IntegrityMismatch)));
    let error = capture(|server| {
        server.send(json!({"type": "frame", "frame": {
            "sequence": 1, "width": 3, "height": 2, "mime": "image/png",
            "manifest": {"bytes": png(3, 2).len(), "sha256": "0".repeat(64)},
        }}));
        server.send_binary(png(3, 2));
        server.send(json!({"type": "frame_end", "sequence": 1}));
    })
    .await;
    assert!(matches!(error, Err(Error::IntegrityMismatch)));
    let error = capture(|server| {
        server.send(json!({"type": "frame", "frame": {
            "sequence": 1, "width": 3, "height": 2, "mime": "image/png",
            "manifest": {"bytes": 4 * 1024 * 1024 + 1, "sha256": "0".repeat(64)},
        }}));
    })
    .await;
    assert!(matches!(error, Err(Error::ResponseTooLarge { .. })));
    let error = capture(|server| server.send_binary(vec![1])).await;
    assert!(matches!(error, Err(Error::InvalidResponse(_))));
    let error = capture(|server| server.close(1000)).await;
    assert!(matches!(error, Err(Error::InvalidResponse(_))));
}

/// `get_open_api` reads the contract that the daemon was built with.
#[tokio::test]
async fn the_daemon_contract_is_read_with_get_open_api() {
    let api = FakeApi::new();
    let contract: Value =
        serde_json::from_str(include_str!("../../../core/api/openapi.json")).unwrap();
    api.reply("getOpenApi", FakeResponse::new(200, contract.clone()));
    let response = client(&api).get_open_api().await.unwrap();
    assert_eq!(response.data, contract);
    let document: canaveral_sdk::types::GetOpenApiResponse = response.decode().unwrap();
    assert!(document.contains_key("paths"));
    let request = &api.requests()[0];
    assert_eq!(request.operation, "getOpenApi");
    assert_eq!(request.path, "/openapi.json");
    assert!(request.query.is_empty());
    assert_eq!(request.operation_id, None);
}

/// A generated method reads its response into the contract's type, and names
/// the fields that a newer installation added.
#[tokio::test]
async fn a_typed_response_decodes_and_keeps_unknown_fields() {
    let api = FakeApi::new();
    let body = json!({
        "account": {
            "id": "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5", "createdAt": 1_765_756_800,
            "version": 4, "displayName": "Ada Example", "operator": false,
            "pronouns": "she/her",
        },
        "memberships": [],
        "preferences": {"theme": "dark"},
    });
    api.reply("getMe", FakeResponse::new(200, body.clone()));
    let call: Call<canaveral_sdk::types::Me> = client(&api).get_me();
    let response = call.await.unwrap();
    let me = response.value().unwrap();
    assert_eq!(me.value.account.display_name.as_str(), "Ada Example");
    assert!(me.value.memberships.is_empty());
    assert_eq!(me.unknown_fields, ["/account/pronouns", "/preferences"]);
    // The raw body keeps them for an edit.
    assert_eq!(response.json(), &body);
    assert_eq!(response.untyped().data, body);

    api.reply("getMe", FakeResponse::new(200, json!({"account": 1})));
    let wrong = client(&api).get_me().await.unwrap();
    assert!(matches!(wrong.value(), Err(Error::InvalidResponse(_))));
}

/// `Body::raw` sends JSON as it is, also fields that the operation's type
/// does not declare, and a generated type is accepted as itself.
#[tokio::test]
async fn a_raw_body_is_sent_as_it_is() {
    let api = FakeApi::new();
    let raw = json!({"displayName": "Ada", "pronouns": "she/her", "nested": {"a": [1, 2.5]}});
    api.reply("editMe", FakeResponse::new(200, json!({})));
    let call = client(&api).edit_me(4, Body::raw(raw.clone()));
    assert_eq!(call.json_body(), Some(&raw));
    call.await.unwrap();
    assert_eq!(api.requests()[0].body, raw);

    let typed = canaveral_sdk::types::AccountPatch {
        display_name: "Ada".into(),
    };
    let call = client(&api).edit_me(4, typed);
    assert_eq!(call.json_body(), Some(&json!({"displayName": "Ada"})));
    assert!(
        !format!("{:?}", Body::<Value>::raw(json!({"password": "hunter2"}))).contains("hunter2")
    );
}

/// An operation that answers without a body has the response type `()`.
#[tokio::test]
async fn an_operation_without_a_response_body_returns_unit() {
    let api = FakeApi::new();
    api.reply("signOut", FakeResponse::new(204, Value::Null));
    let call: Call<()> = client(&api).sign_out();
    let response = call.await.unwrap();
    assert_eq!(response.status, 204);
    let decoded = response.value().unwrap();
    assert!(decoded.is_complete());
}

/// `untyped` keeps what makes the call the same operation.
#[tokio::test]
async fn an_untyped_call_is_the_same_call() {
    let api = FakeApi::new();
    let operation = Uuid::new_v4();
    let call = client(&api)
        .edit_me(4, Body::raw(json!({"displayName": "Ada"})))
        .operation_id(operation)
        .credentials(credentials(CredentialKind::Session));
    let debug = format!("{call:?}");
    let untyped: Call = call.clone().untyped();
    assert_eq!(format!("{untyped:?}"), debug);
    assert_eq!(untyped.json_body(), call.json_body());
    assert_eq!(untyped.route(), call.route());
    assert_eq!(untyped.expected_version(), Some(4));
    api.reply("editMe", FakeResponse::new(200, json!({})));
    untyped.await.unwrap();
    let sent = &api.requests()[0];
    assert_eq!(sent.operation_id, Some(operation));
    assert_eq!(sent.body, json!({"displayName": "Ada"}));
    assert_eq!(sent.expected_version, Some(4));
}
