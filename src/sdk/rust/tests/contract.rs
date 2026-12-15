//! Compares the SDK with `src/core/api/openapi.yaml`.

use canaveral_sdk::{
    routes, sample_id,
    testing::{FakeApi, FakeResponse},
    ApiOrigin, CapabilityCall, ClientOptions, Credentials, ErrorCode, Uuid, WatchScope,
};
use serde_yaml_ng::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Eq, PartialEq)]
struct Operation {
    method: String,
    path: String,
    query: Vec<String>,
    versioned: bool,
    body: bool,
}

fn description() -> Value {
    serde_yaml_ng::from_str(include_str!("../../../core/api/openapi.yaml")).unwrap()
}

fn resolve<'a>(api: &'a Value, value: &'a Value) -> &'a Value {
    match value.get("$ref") {
        None => value,
        Some(reference) => reference
            .as_str()
            .unwrap()
            .trim_start_matches("#/")
            .split('/')
            .fold(api, |value, key| &value[key]),
    }
}

/// The operations of any contract document, by operationId.
fn described_in(api: &Value) -> BTreeMap<String, Operation> {
    let mut operations = BTreeMap::new();
    for (path, item) in api["paths"].as_mapping().unwrap() {
        for method in ["get", "put", "post", "patch", "delete"] {
            let Some(operation) = item.get(method) else {
                continue;
            };
            let parameters: Vec<_> = [item, operation]
                .iter()
                .filter_map(|holder| holder.get("parameters")?.as_sequence())
                .flatten()
                .map(|parameter| resolve(api, parameter))
                .collect();
            let named = |place: &str| {
                let held = parameters.iter().filter(|one| one["in"] == place);
                held.map(|one| one["name"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            };
            let described = Operation {
                method: method.to_uppercase(),
                path: path.as_str().unwrap().to_owned(),
                query: named("query"),
                versioned: named("header").contains(&"If-Match".to_owned()),
                body: operation.get("requestBody").is_some(),
            };
            let id = operation["operationId"].as_str().unwrap().to_owned();
            assert!(operations.insert(id, described).is_none());
        }
    }
    operations
}

/// How the SDK's routes compare with a contract document.
#[derive(Debug, Default)]
struct Coverage {
    /// Operations of the document without an SDK route.
    uncovered: Vec<String>,
    /// SDK routes whose operation the document does not have.
    unknown: Vec<String>,
    /// SDK routes that differ from the document's operation.
    mismatched: Vec<String>,
}

/// Compares `canaveral_sdk::routes()` with the contract document `api`.
fn coverage(api: &Value) -> Coverage {
    let covered: BTreeMap<_, _> = routes()
        .map(|route| {
            let operation = Operation {
                method: route.method.to_owned(),
                path: route.path.to_owned(),
                query: route.query.iter().map(|&name| name.to_owned()).collect(),
                versioned: route.versioned,
                body: route.body,
            };
            (route.operation_id.to_owned(), operation)
        })
        .collect();
    assert_eq!(covered.len(), routes().count(), "an operationId repeats");
    let described = described_in(api);
    let mut coverage = Coverage::default();
    for (id, operation) in &covered {
        match described.get(id) {
            None => coverage.unknown.push(id.clone()),
            Some(expected) if expected != operation => coverage
                .mismatched
                .push(format!("{id}: {operation:?} != {expected:?}")),
            Some(_) => {}
        }
    }
    coverage.uncovered = described
        .keys()
        .filter(|id| !covered.contains_key(*id))
        .cloned()
        .collect();
    coverage
}

#[test]
fn every_operation_matches_the_api_description() {
    let coverage = coverage(&description());
    assert!(
        coverage.unknown.is_empty(),
        "the API description has no operation {:?}",
        coverage.unknown
    );
    assert!(coverage.mismatched.is_empty(), "{:?}", coverage.mismatched);
    assert!(
        coverage.uncovered.is_empty(),
        "the SDK does not cover {:?}",
        coverage.uncovered
    );
}

/// The contract probe's operation has no SDK method, so comparing the SDK
/// with the probe's fragment reports it: an operation the SDK misses fails.
#[test]
fn an_operation_without_an_sdk_method_is_reported() {
    let probe: Value = serde_yaml_ng::from_str(include_str!(
        "../../../core/api/tests/contract-probe/api.yaml"
    ))
    .unwrap();
    let coverage = coverage(&probe);
    assert_eq!(coverage.uncovered, ["getContractProbe"]);
    assert!(coverage.mismatched.is_empty(), "{:?}", coverage.mismatched);
    assert_eq!(coverage.unknown.len(), routes().count());
}

#[test]
fn error_codes_match_the_api_description() {
    let api = description();
    let mut described: Vec<_> = api["components"]["schemas"]["ErrorCode"]["enum"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|code| code.as_str().unwrap())
        .collect();
    let mut known: Vec<_> = ErrorCode::KNOWN.iter().map(ErrorCode::as_str).collect();
    described.sort_unstable();
    known.sort_unstable();
    assert_eq!(known, described);
    for code in known {
        assert!(!matches!(ErrorCode::from(code), ErrorCode::Unknown(_)));
    }
    let new = ErrorCode::from("a_later_code");
    assert_eq!(new, ErrorCode::Unknown("a_later_code".into()));
    assert_eq!(new.as_str(), "a_later_code");
}

/// The reference that `canaveral-sdk-codegen` writes names the operations of
/// the SDK's route table, and no others.
#[test]
fn the_reference_lists_the_operations_of_the_routes() {
    let reference = include_str!("../../../../docs/api-reference.md");
    let listed: BTreeSet<_> = reference
        .lines()
        .filter_map(|line| line.strip_prefix("### `")?.strip_suffix('`'))
        .collect();
    let routed: BTreeSet<_> = routes().map(|route| route.operation_id).collect();
    assert_eq!(listed, routed);
}

/// A query parameter as the API description declares it.
struct Parameter {
    name: String,
    array: bool,
    /// OpenAPI's default for the form style is to repeat the name per value.
    explode: bool,
    values: Option<Vec<String>>,
}

/// The path template and query parameters of an operation.
fn request_shape(api: &Value, operation_id: &str) -> (String, Vec<Parameter>) {
    for (path, item) in api["paths"].as_mapping().unwrap() {
        for operation in item.as_mapping().unwrap().values() {
            if operation.get("operationId").and_then(Value::as_str) != Some(operation_id) {
                continue;
            }
            let parameters = [item, operation]
                .iter()
                .filter_map(|holder| holder.get("parameters")?.as_sequence())
                .flatten()
                .map(|parameter| resolve(api, parameter))
                .filter(|parameter| parameter["in"] == "query")
                .map(|parameter| {
                    let schema = resolve(api, &parameter["schema"]);
                    Parameter {
                        name: parameter["name"].as_str().unwrap().to_owned(),
                        array: schema["type"] == "array",
                        explode: parameter["explode"].as_bool().unwrap_or(true),
                        values: schema["enum"].as_sequence().map(|values| {
                            values
                                .iter()
                                .map(|value| value.as_str().unwrap().to_owned())
                                .collect()
                        }),
                    }
                })
                .collect();
            return (path.as_str().unwrap().to_owned(), parameters);
        }
    }
    panic!("the API description has no operation {operation_id}");
}

/// The template with each parameter replaced by its value.
fn fill(template: &str, value: impl Fn(&str) -> String) -> String {
    let mut path = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let end = start + rest[start..].find('}').unwrap();
        path.push_str(&rest[..start]);
        path.push_str(&value(&rest[start + 1..end]));
        rest = &rest[end + 1..];
    }
    path + rest
}

/// Sends a real request of every operation through the in-memory transport
/// and compares what went out with the API description: the path with each
/// parameter in its place, the query and its encoding, the version and the
/// body. Path parameters are positional in the SDK, so a parameter in the
/// wrong place shows as another parameter's value.
#[tokio::test]
async fn every_request_matches_the_api_description() {
    let api = description();
    let fake = FakeApi::new();
    let origin = ApiOrigin::new("http://localhost".parse().unwrap()).unwrap();
    let mut options = ClientOptions::new(origin, Credentials::anonymous());
    options.read_retries = 0;
    options.mutation_retries = 0;
    let client = fake.client_with(options);
    let id = sample_id;

    for call in client.sample_calls() {
        fake.reply(
            call.route().operation_id,
            FakeResponse::new(200, serde_json::json!({})),
        );
        call.send().await.unwrap();
    }
    // The operations whose requests are built by hand.
    let mkdir = CapabilityCall {
        channel: Uuid::nil(),
        operation: "files.mkdir".into(),
        mutation: Some(1),
        arguments: serde_json::json!({}),
    };
    let [organisation, project, request, lease] =
        ["organisationId", "projectId", "requestId", "leaseId"].map(id);
    fake.reply(
        "invokeCapability",
        FakeResponse::new(200, serde_json::json!({})),
    );
    client
        .invoke_capability(organisation, project, request, lease, mkdir)
        .send()
        .await
        .unwrap();
    let _stream = fake.accept("streamCapabilities");
    let session = client.capability_session(
        organisation,
        project,
        request,
        lease,
        Credentials::anonymous(),
    );
    let _connection = session.connect().await.unwrap();
    for scope in [
        WatchScope::Installation,
        WatchScope::Organisation {
            organisation_id: organisation,
        },
        WatchScope::Project {
            organisation_id: organisation,
            project_id: project,
        },
    ] {
        let _stream = fake.accept("watchResources");
        drop(
            client
                .watch_once(scope, Some("cursor-value".into()))
                .await
                .unwrap(),
        );
    }

    let requests = fake.requests();
    let sent: BTreeSet<_> = requests
        .iter()
        .map(|request| request.operation.as_str())
        .collect();
    let all: BTreeSet<_> = routes().map(|route| route.operation_id).collect();
    assert_eq!(sent, all, "every operation sent a request");
    for request in requests {
        let operation = request.operation.as_str();
        let (template, parameters) = request_shape(&api, operation);
        let expected = fill(&template, |name| match name {
            "capabilityOperation" => "files.write".into(),
            name => id(name).to_string(),
        });
        assert_eq!(request.path, expected, "{operation}");
        for (name, value) in &request.query {
            let Some(parameter) = parameters.iter().find(|parameter| &parameter.name == name)
            else {
                panic!("{operation} sends the undescribed query parameter {name}");
            };
            let count = request.query.iter().filter(|pair| &pair.0 == name).count();
            assert!(
                count == 1 || parameter.explode,
                "{operation} repeats {name}"
            );
            if parameter.array && !parameter.explode {
                assert_eq!(
                    value,
                    &format!("{},{}", id(name), id(&format!("{name}+"))),
                    "{operation} joins {name} with commas"
                );
            } else if let Ok(uuid) = value.parse::<Uuid>() {
                assert_eq!(uuid, id(name), "{operation} puts another value in {name}");
            }
            // A value that the SDK chooses, rather than a sample string.
            if let (Some(values), false) = (&parameter.values, value.ends_with("-value")) {
                assert!(values.contains(value), "{operation}: {name}={value}");
            }
        }
        let route = routes()
            .find(|route| route.operation_id == operation)
            .unwrap();
        if operation != "watchResources" {
            let names: BTreeSet<_> = request.query.iter().map(|pair| pair.0.as_str()).collect();
            let described: BTreeSet<_> = parameters.iter().map(|one| one.name.as_str()).collect();
            assert_eq!(names, described, "{operation} sends every query parameter");
        }
        let versioned = operation != "invokeCapability" && route.versioned;
        assert_eq!(
            request.expected_version,
            versioned.then_some(3),
            "{operation}"
        );
        assert_eq!(!request.body.is_null(), route.body, "{operation}");
    }
}
