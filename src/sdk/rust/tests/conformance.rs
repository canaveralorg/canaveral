//! The client-behaviour cases of `src/core/api/fixtures/conformance/*.json`, which a
//! recorded daemon run cannot produce, run through the SDK against
//! `testing::FakeApi`. `src/core/api/fixtures/README.md` describes the format.
//!
//! Each case has a test named after its file and its case, so a failure
//! points at the fixture. `every_case_has_a_test` fails when a file and the
//! list below disagree.

use canaveral_sdk::{
    testing::{FakeApi, FakeRequest, FakeResponse},
    ApiOrigin, Body, Call, CanaveralClient, ClientOptions, CredentialKind, Credentials, Error,
    ExplainPlacementOptions, GetServiceOptions, ListOptions, RemoveNodeOptions, UncertainReason,
    Uuid, WatchEvent, WatchKind, WatchScope,
};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::PathBuf, time::Duration};

fn directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../core/api/fixtures/conformance")
}

/// The case `name` of the file `file`, with its theme's description removed.
fn load(file: &str, name: &str) -> Value {
    let path = directory().join(format!("{file}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("{file}.json is missing"));
    let document: Value = serde_json::from_str(&text).unwrap();
    let cases = document["cases"].as_array().expect("a cases array");
    cases
        .iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("{file}.json has no case {name}"))
        .clone()
}

fn credentials(kind: &str) -> Credentials {
    let kind = match kind {
        "anonymous" => return Credentials::anonymous(),
        "session" => CredentialKind::Session,
        "project_key" => CredentialKind::ProjectKey,
        "lease_key" => CredentialKind::LeaseKey,
        other => panic!("unknown credential {other}"),
    };
    let token = canaveral_sdk::generate_credential(kind).unwrap();
    let token = token.expose().to_owned();
    match kind {
        CredentialKind::ProjectKey => Credentials::project_key(token),
        CredentialKind::LeaseKey => Credentials::lease_key(token),
        _ => Credentials::bearer(token),
    }
    .unwrap()
}

fn client(api: &FakeApi, case: &Value) -> CanaveralClient {
    let origin = ApiOrigin::new("http://localhost".parse().unwrap()).unwrap();
    let kind = case["credential"].as_str().unwrap_or("session");
    let mut options = ClientOptions::new(origin, credentials(kind));
    let retries = |name| case["retries"][name].as_u64().unwrap_or(0) as u32;
    options.read_retries = retries("read");
    options.mutation_retries = retries("mutation");
    api.client_with(options)
}

fn ids(case: &Value) -> Vec<Uuid> {
    let params = case["pathParams"].as_array().cloned().unwrap_or_default();
    params
        .iter()
        .map(|id| id.as_str().unwrap().parse().unwrap())
        .collect()
}

fn typed<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

/// The SDK call of a case. Only the operations that the corpus uses.
fn call(client: &CanaveralClient, case: &Value) -> Call {
    let id = ids(case);
    let query = &case["query"];
    let version = || {
        let tag = case["headers"]["If-Match"].as_str();
        tag.expect("an If-Match header").parse::<u64>().unwrap()
    };
    fn body<T>(case: &Value) -> Body<T> {
        Body::raw(case["body"].clone())
    }
    let flag = |name: &str| query[name].as_bool();
    let call = match case["operationId"].as_str().unwrap() {
        "getMe" => client.get_me().untyped(),
        "editMe" => client.edit_me(version(), body(case)).untyped(),
        "listNodes" => {
            let options = ListOptions {
                cursor: query["cursor"].as_str().map(str::to_owned),
                limit: query["limit"].as_u64().map(|limit| limit as u16),
            };
            client.list_nodes(options).untyped()
        }
        "editNode" => client.edit_node(id[0], version(), body(case)).untyped(),
        "removeNode" => {
            let options = RemoveNodeOptions {
                force: flag("force"),
            };
            client.remove_node(id[0], version(), options).untyped()
        }
        "createOrganisation" => client.create_organisation(id[0], body(case)).untyped(),
        "getService" => {
            let options = GetServiceOptions {
                output: query.get("output").map(typed),
            };
            client.get_service(id[0], id[1], id[2], options).untyped()
        }
        "explainPlacement" => {
            let options = ExplainPlacementOptions {
                architecture: typed(&query["architecture"]),
                role: typed(&query["role"]),
                bucket: typed(&query["bucket"]),
                cpu_millicores: typed(&query["cpuMillicores"]),
                memory_bytes: typed(&query["memoryBytes"]),
                disk_bytes: typed(&query["diskBytes"]),
                gpu_memory_bytes: typed(&query["gpuMemoryBytes"]),
                organisation_id: query.get("organisationId").map(typed),
                workload_kind: query.get("workloadKind").map(typed),
                preemptible: flag("preemptible"),
                failover: flag("failover"),
                required_node: query.get("requiredNode").map(typed),
                excluded_nodes: query.get("excludedNodes").map(typed).unwrap_or_default(),
            };
            client.explain_placement(options).untyped()
        }
        other => panic!("the runner does not know the operation {other}"),
    };
    match case["headers"]["Operation-Id"].as_str() {
        Some(id) => call.operation_id(id.parse().unwrap()),
        None => call,
    }
}

/// Queue what the API answers: a response, or a lost connection.
fn reply(api: &FakeApi, operation: &str, reply: &Value) {
    if reply["disconnect"] == true {
        return api.disconnect(operation);
    }
    let mut response = FakeResponse::new(
        reply["status"].as_u64().unwrap() as u16,
        reply.get("body").cloned().unwrap_or(Value::Null),
    );
    if let Some(headers) = reply["headers"].as_object() {
        for (name, value) in headers {
            response = response.header(name, value.as_str().unwrap());
        }
    }
    api.reply(operation, response);
}

/// What the case says the SDK returns.
fn check_outcome(case: &str, expected: &Value, result: Result<canaveral_sdk::ApiResponse, Error>) {
    let outcome = expected["outcome"].as_str().unwrap();
    match (outcome, result) {
        ("ok", Ok(response)) => {
            assert_eq!(response.status as u64, expected["status"], "{case}: status");
            if let Some(data) = expected.get("data") {
                assert_eq!(&response.data, data, "{case}: data");
            }
        }
        ("api_error", Err(error)) => {
            let code = error.code().map(|code| code.as_str().to_owned());
            assert_eq!(
                code.as_deref(),
                expected["code"].as_str(),
                "{case}: code {error:?}"
            );
            assert_eq!(
                error.status().map(u64::from),
                expected["status"].as_u64(),
                "{case}: status"
            );
            assert!(
                !matches!(error, Error::UncertainMutation(_)),
                "{case}: {error:?}"
            );
            assert_eq!(
                error.current_version(),
                expected["currentVersion"].as_u64(),
                "{case}"
            );
            let wait = error.retry_after().map(|delay| delay.as_secs());
            assert_eq!(
                wait,
                expected["retryAfterSeconds"].as_u64(),
                "{case}: Retry-After"
            );
        }
        ("uncertain", Err(Error::UncertainMutation(error))) => {
            let reason = match error.reason {
                UncertainReason::Timeout => "timeout",
                UncertainReason::Server => "server",
                UncertainReason::Transport => "transport",
                UncertainReason::Refused => "refused",
                UncertainReason::Interrupted => "interrupted",
            };
            assert_eq!(Some(reason), expected["reason"].as_str(), "{case}: reason");
            let code = error
                .api_error
                .as_ref()
                .map(|error| error.problem.code.as_str().to_owned());
            assert_eq!(code.as_deref(), expected["code"].as_str(), "{case}: code");
            assert!(error.operation_id.is_some(), "{case}: the Operation-Id");
            if let Some(seconds) = expected["retryAtAfterSeconds"].as_u64() {
                let at = error.retry_at.expect("a time to retry");
                let from_now = at.duration_since(std::time::SystemTime::now());
                let from_now = from_now.unwrap_or_default().as_secs();
                assert!(
                    from_now + 1 >= seconds,
                    "{case}: retry_at is {from_now}s away"
                );
            }
        }
        ("invalid_response", Err(Error::InvalidResponse(error))) => {
            assert_eq!(error.status as u64, expected["status"], "{case}: status");
        }
        (outcome, result) => panic!("{case}: expected {outcome}, got {result:?}"),
    }
}

fn check_sent(case: &Value, request: &FakeRequest) {
    let sent = &case["sent"];
    let name = &case["name"];
    assert_eq!(
        request.operation,
        case["operationId"].as_str().unwrap(),
        "{name}"
    );
    assert_eq!(request.path, sent["path"].as_str().unwrap(), "{name}: path");
    let query: Vec<Value> = request
        .query
        .iter()
        .map(|(key, value)| json!([key, value]))
        .collect();
    assert_eq!(Value::Array(query), sent["query"], "{name}: query");
    assert_eq!(
        request.expected_version,
        sent["ifMatch"].as_u64(),
        "{name}: If-Match"
    );
    match sent["operationId"].as_str() {
        None => assert!(request.operation_id.is_none(), "{name}: no Operation-Id"),
        Some("generated") => assert!(request.operation_id.is_some(), "{name}: an Operation-Id"),
        Some(id) => assert_eq!(request.operation_id, Some(id.parse().unwrap()), "{name}"),
    }
    assert_eq!(request.body, sent["body"], "{name}: body");
}

/// One request, or several when the client repeats it by itself.
async fn run_request(file: &str, name: &str) {
    let case = load(file, name);
    let api = FakeApi::new();
    let operation = case["operationId"].as_str().unwrap();
    let replies = match case.get("responses") {
        Some(replies) => replies.as_array().unwrap().clone(),
        None => vec![case["response"].clone()],
    };
    for one in &replies {
        reply(&api, operation, one);
    }
    let result = call(&client(&api, &case), &case).send().await;
    check_outcome(name, &case["expect"], result);
    let requests = api.requests();
    assert_eq!(
        requests.len() as u64,
        case["sentCount"].as_u64().unwrap_or(1),
        "{name}: sent"
    );
    check_sent(&case, &requests[0]);
    // A repeat is the same request with the same identity.
    assert!(
        requests.iter().all(|request| *request == requests[0]),
        "{name}: repeats differ"
    );
}

/// A mutation whose outcome is unknown, asked for again step by step.
async fn run_retry(file: &str, name: &str) {
    let case = load(file, name);
    let api = FakeApi::new();
    let operation = case["operationId"].as_str().unwrap();
    let client = client(&api, &case);
    let mut lost: Option<canaveral_sdk::UncertainMutationError> = None;
    for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        reply(&api, operation, &step["response"]);
        let result = match (step["via"].as_str().unwrap(), lost.as_ref()) {
            ("send", None) => call(&client, &case).send().await,
            ("retry", Some(error)) => error.retry().await,
            ("retry_with", Some(error)) => {
                let account: Uuid = step["account"].as_str().unwrap().parse().unwrap();
                reply(
                    &api,
                    "getMe",
                    &json!({"status": 200, "body": {"account": {"id": account}}}),
                );
                let session = credentials("session");
                error.retry_with(session, account).await
            }
            (via, _) => panic!("{name}: step {index} cannot go via {via} here"),
        };
        lost = match &result {
            Err(Error::UncertainMutation(error)) => Some((**error).clone()),
            _ => None,
        };
        check_outcome(&format!("{name} step {index}"), &step["expect"], result);
    }
    let sent: Vec<_> = api
        .requests()
        .into_iter()
        .filter(|request| request.operation == operation)
        .collect();
    assert_eq!(
        sent.len(),
        case["steps"].as_array().unwrap().len(),
        "{name}: requests"
    );
    check_sent(&case, &sent[0]);
    assert!(sent[0].operation_id.is_some());
    assert!(
        sent.iter().all(|request| *request == sent[0]),
        "{name}: the repeats differ"
    );
}

fn event_name(event: &WatchEvent) -> String {
    match event {
        WatchEvent::Relist => "relist".into(),
        WatchEvent::Live => "live".into(),
        WatchEvent::Reconnecting => "reconnecting".into(),
        WatchEvent::SignedOut => "signed_out".into(),
        WatchEvent::AccessLost => "access_lost".into(),
        WatchEvent::Message(message) => {
            let kind = match message.kind {
                WatchKind::Upsert => "upsert",
                WatchKind::Delete => "delete",
                WatchKind::Checkpoint => "checkpoint",
            };
            format!("{kind}:{}", message.cursor)
        }
    }
}

fn cursor_of(request: &FakeRequest) -> Value {
    let cursor = request.query.iter().find(|(name, _)| name == "cursor");
    cursor.map_or(Value::Null, |(_, value)| json!(value))
}

/// A watch over scripted connections: the events it reports and the cursor
/// each connection asks for.
async fn run_watch(file: &str, name: &str) {
    let case = load(file, name);
    let api = FakeApi::new();
    let client = client(&api, &case);
    let scope = match case["scope"].as_str().unwrap_or("installation") {
        "installation" => WatchScope::Installation,
        other => panic!("{name}: unknown scope {other}"),
    };
    let start = case["cursor"].as_str().map(str::to_owned);
    // Frames are queued ahead: the stream delivers them in order and then
    // reports what the script ends with.
    let mut open = Vec::new();
    for connection in case["connections"].as_array().unwrap() {
        if let Some(refusal) = connection.get("refuse") {
            reply(&api, "watchResources", refusal);
            continue;
        }
        let stream = api.accept("watchResources");
        for frame in connection["frames"].as_array().unwrap() {
            if let Some(code) = frame.get("close") {
                stream.close(code.as_u64().unwrap() as u16);
            } else if let Some(problem) = frame.get("problem") {
                stream.send(json!({"type": "problem", "problem": problem}));
            } else {
                stream.send(frame.clone());
            }
        }
        // A connection that does not end in a close stays up.
        if connection["lost"] != true {
            open.push(stream);
        }
    }
    let mut watch = client.watch_resources(scope, start);
    let expected = case["events"].as_array().unwrap();
    let mut seen = Vec::new();
    for want in expected {
        let next = tokio::time::timeout(Duration::from_secs(600), watch.next()).await;
        let event = match next.unwrap_or_else(|_| panic!("{name}: no event after {seen:?}")) {
            Some(Ok(event)) => event_name(&event),
            Some(Err(error)) => format!(
                "error:{}",
                error.code().map_or("none", |code| code.as_str())
            ),
            None => "end".to_owned(),
        };
        seen.push(event);
        assert_eq!(
            seen.last().unwrap(),
            want.as_str().unwrap(),
            "{name}: events {seen:?}"
        );
    }
    let cursors: Vec<Value> = api.requests().iter().map(cursor_of).collect();
    assert_eq!(
        Value::Array(cursors),
        case["connectionCursors"],
        "{name}: cursors"
    );
    drop(open);
}

/// Runs a case by its kind.
async fn run(file: &str, name: &str) {
    let case = load(file, name);
    match case["kind"].as_str().unwrap_or("request") {
        "request" => run_request(file, name).await,
        "retry" => run_retry(file, name).await,
        "watch" => run_watch(file, name).await,
        other => panic!("{file}/{name}: unknown kind {other}"),
    }
}

/// One module per file and one test per case.
macro_rules! conformance {
    ($($file:ident { $($case:ident,)* })*) => {
        $(
            mod $file {
                use super::run;
                $(
                    #[tokio::test(start_paused = true)]
                    async fn $case() {
                        run(stringify!($file), stringify!($case)).await;
                    }
                )*
            }
        )*

        /// Every case of every file, as `file/case`.
        const LISTED: &[&str] = &[$($(concat!(stringify!($file), "/", stringify!($case)),)*)*];
    };
}

conformance! {
    conditional_requests {
        a_stale_version_reports_the_current_one,
        a_stale_removal_reports_the_current_version_too,
        an_etag_that_is_not_a_version_reports_none,
        a_missing_precondition_is_refused_with_no_version,
    }
    credential_scope {
        a_lease_key_is_refused_on_a_control_route,
        a_lease_key_is_refused_for_a_mutation_without_leaving_it_unknown,
        a_project_key_is_refused_on_an_account_route,
        an_anonymous_client_is_asked_to_sign_in,
        a_session_reads_its_own_account,
    }
    errors {
        a_problem_is_an_api_error_with_its_code,
        an_unknown_code_is_kept_as_it_is,
        a_missing_resource_is_not_found,
        an_unavailable_read_is_an_api_error_without_retries,
        a_read_answered_with_a_redirect_is_not_a_success,
        a_refused_mutation_is_definite,
        a_server_error_on_a_mutation_leaves_its_outcome_unknown,
        a_gateway_error_without_a_problem_leaves_a_mutation_unknown,
    }
    operation_ids {
        a_lost_answer_is_repeated_under_the_same_operation_id,
        a_server_error_is_followed_by_the_same_request_until_it_succeeds,
        an_edit_is_repeated_with_its_version_and_body,
        a_session_that_expired_is_replaced_by_one_of_the_same_account,
    }
    paths_and_queries {
        get_service_puts_its_ids_in_path_order,
        get_service_sends_an_enum_value_as_its_wire_name,
        list_nodes_sends_no_query_without_options,
        list_nodes_escapes_a_cursor_and_sends_the_limit,
        list_nodes_sends_the_largest_limit_unchanged,
        explain_placement_joins_an_array_with_commas,
        explain_placement_leaves_unset_options_out,
        remove_node_sends_force_as_a_boolean_with_its_version,
    }
    payloads {
        create_organisation_sends_its_body_and_operation_id_as_given,
        create_organisation_generates_an_operation_id_when_none_is_given,
        edit_me_sends_the_version_it_is_given,
        an_empty_success_has_no_data,
    }
    retry_after {
        a_rate_limited_read_reports_the_wait,
        a_timed_out_read_is_repeated_once_after_the_wait,
        a_rate_limited_read_is_left_to_the_caller_even_with_retries_on,
        an_unknown_mutation_waits_for_the_retry_after,
        a_retry_after_that_is_not_a_number_is_ignored,
    }
    watch_reconnect {
        a_watch_resumes_from_its_last_cursor_after_a_lost_connection,
        a_watch_starts_from_the_cursor_it_is_given,
        a_watch_relists_after_the_cursor_expired,
        a_watch_ends_when_the_session_ends,
        a_watch_ends_when_the_access_ends,
        a_change_without_its_version_ends_the_watch_instead_of_moving_the_cursor,
    }
}

#[test]
fn every_case_has_a_test_and_every_test_a_case() {
    let mut found = BTreeSet::new();
    for entry in std::fs::read_dir(directory()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let file = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let document: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(document["theme"].is_string(), "{file}: a theme");
        for case in document["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            assert!(
                found.insert(format!("{file}/{name}")),
                "{file}/{name} repeats"
            );
        }
    }
    let listed: BTreeSet<String> = LISTED.iter().map(|case| (*case).to_owned()).collect();
    assert_eq!(found, listed);
}
