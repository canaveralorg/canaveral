//! The wire types generated from `src/core/api/openapi.yaml`: every example in the
//! contract and every body of the first-release exchange corpus decodes into
//! its type, fits the contract and encodes back to the same JSON.

use canaveral_sdk::types::{self, round_trip, Problem, ProjectRole, ServiceMemberOutput};
use canaveral_sdk::ErrorCode;
use serde_json::{json, Value};

fn contract() -> Value {
    serde_yaml_ng::from_str(include_str!("../../../core/api/openapi.yaml")).unwrap()
}

fn corpus() -> Value {
    serde_json::from_str(include_str!(
        "../../../core/api/fixtures/exchanges/first-release.json"
    ))
    .unwrap()
}

/// `issueLeaseKey` as a type name: `IssueLeaseKey`.
fn pascal(operation_id: &str) -> String {
    let mut letters = operation_id.chars();
    letters
        .next()
        .map(|first| first.to_ascii_uppercase().to_string() + letters.as_str())
        .unwrap_or_default()
}

fn component_name(schema: &Value) -> Option<String> {
    schema["$ref"]
        .as_str()?
        .strip_prefix("#/components/schemas/")
        .map(str::to_owned)
}

fn json_media(holder: &Value) -> Option<&Value> {
    holder["content"]
        .as_object()?
        .iter()
        .find(|(media, _)| *media == "application/json" || media.ends_with("+json"))
        .map(|(_, media)| media)
}

fn operation<'a>(api: &'a Value, operation_id: &str) -> &'a Value {
    api["paths"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|item| item.as_object().unwrap().values())
        .find(|operation| operation["operationId"] == operation_id)
        .unwrap_or_else(|| panic!("the contract has no operation {operation_id}"))
}

/// The generated type of an operation's request body.
fn request_type(api: &Value, operation_id: &str) -> Option<String> {
    let media = json_media(&operation(api, operation_id)["requestBody"])?;
    Some(component_name(&media["schema"]).unwrap_or_else(|| pascal(operation_id) + "Request"))
}

/// The generated type of an operation's response body for `status`. A shared
/// problem response is decoded as the component it narrows.
fn response_type(api: &Value, operation_id: &str, status: &str) -> Option<String> {
    let responses = operation(api, operation_id)["responses"]
        .as_object()
        .unwrap();
    let inline: Vec<_> = responses
        .iter()
        .filter(|(_, response)| response.get("$ref").is_none())
        .filter(|(_, response)| {
            json_media(response).is_some_and(|media| component_name(&media["schema"]).is_none())
        })
        .map(|(status, _)| status.as_str())
        .collect();
    let response = responses.get(status).or_else(|| responses.get("default"))?;
    if let Some(reference) = response["$ref"].as_str() {
        let pointer = reference.strip_prefix('#').unwrap();
        let shared = api.pointer(pointer).unwrap();
        let schema = &json_media(shared)?["schema"];
        return component_name(schema).or_else(|| component_name(&schema["allOf"][0]));
    }
    let schema = &json_media(response)?["schema"];
    Some(component_name(schema).unwrap_or_else(|| {
        let base = pascal(operation_id) + "Response";
        if inline.len() > 1 {
            base + status
        } else {
            base
        }
    }))
}

/// The contract operation of an exchange. The corpus names watch exchanges
/// `watch`, so an unknown name is looked up by method and path.
fn operation_id_of(api: &Value, exchange: &Value) -> String {
    let named = exchange["operationId"].as_str().unwrap();
    let paths = api["paths"].as_object().unwrap();
    let all = || {
        paths.iter().flat_map(|(path, item)| {
            item.as_object()
                .unwrap()
                .iter()
                .map(move |(method, operation)| (path, method, operation))
        })
    };
    if all().any(|(_, _, operation)| operation["operationId"] == named) {
        return named.to_owned();
    }
    let method = exchange["request"]["method"]
        .as_str()
        .unwrap()
        .to_lowercase();
    let path = exchange["request"]["path"].as_str().unwrap();
    let matches = |template: &str| {
        let (template, path): (Vec<_>, Vec<_>) =
            (template.split('/').collect(), path.split('/').collect());
        template.len() == path.len()
            && template
                .iter()
                .zip(&path)
                .all(|(t, p)| t.starts_with('{') || t == p)
    };
    all()
        .find(|(template, verb, _)| **verb == method && matches(template))
        .and_then(|(_, _, operation)| operation["operationId"].as_str())
        .unwrap_or_else(|| panic!("no operation serves {method} {path}"))
        .to_owned()
}

#[track_caller]
fn assert_round_trips(name: &str, value: &Value, origin: &str) {
    let Some(result) = round_trip(name, value) else {
        panic!("{origin}: no generated type is named {name}");
    };
    let (encoded, fits) =
        result.unwrap_or_else(|e| panic!("{origin}: {name} refused {value}: {e}"));
    assert_eq!(&encoded, value, "{origin}: {name} changed the value");
    assert!(fits, "{origin}: {value} does not fit {name}");
}

#[test]
fn every_exchange_body_round_trips() {
    let api = contract();
    let corpus = corpus();
    let exchanges = corpus.as_array().unwrap();
    let mut bodies = 0;
    for exchange in exchanges {
        let name = exchange["name"].as_str().unwrap();
        let operation_id = &operation_id_of(&api, exchange);
        // A refused request may be malformed on purpose; an accepted one meets
        // the contract.
        let accepted = exchange["response"]["status"]
            .as_u64()
            .is_some_and(|status| (200..300).contains(&status));
        let request = &exchange["request"]["body"];
        if accepted && !request.is_null() {
            let ty = request_type(&api, operation_id)
                .unwrap_or_else(|| panic!("{name}: {operation_id} takes no JSON body"));
            assert_round_trips(&ty, request, &format!("{name} request"));
            bodies += 1;
        }
        let response = &exchange["response"]["body"];
        if !response.is_null() {
            let status = exchange["response"]["status"].to_string();
            let ty = response_type(&api, operation_id, &status).unwrap_or_else(|| {
                panic!("{name}: {operation_id} answers {status} without a JSON body")
            });
            assert_round_trips(&ty, response, &format!("{name} response"));
            bodies += 1;
        }
    }
    assert!(
        bodies >= exchanges.len(),
        "only {bodies} bodies were checked"
    );
}

/// Every `example` and `examples` entry of a component schema or of a request
/// or response body. The contract has none today; this keeps any that it
/// gains honest.
#[test]
fn every_contract_example_round_trips() {
    let api = contract();
    let examples = |holder: &Value| -> Vec<Value> {
        let mut found: Vec<Value> = holder.get("example").into_iter().cloned().collect();
        match holder.get("examples") {
            Some(Value::Array(list)) => found.extend(list.iter().cloned()),
            Some(Value::Object(named)) => {
                found.extend(named.values().filter_map(|one| one.get("value")).cloned())
            }
            _ => {}
        }
        found
    };
    for (name, schema) in api["components"]["schemas"].as_object().unwrap() {
        for example in examples(schema) {
            assert_round_trips(name, &example, &format!("example of {name}"));
        }
    }
    for item in api["paths"].as_object().unwrap().values() {
        for operation in item.as_object().unwrap().values() {
            let Some(operation_id) = operation["operationId"].as_str() else {
                continue;
            };
            if let Some(media) = json_media(&operation["requestBody"]) {
                for example in examples(media) {
                    let ty = request_type(&api, operation_id).unwrap();
                    assert_round_trips(&ty, &example, &format!("{operation_id} request"));
                }
            }
            for (status, response) in operation["responses"].as_object().unwrap() {
                let Some(media) = json_media(response) else {
                    continue;
                };
                for example in examples(media) {
                    let ty = response_type(&api, operation_id, status).unwrap();
                    assert_round_trips(&ty, &example, &format!("{operation_id} {status}"));
                }
            }
        }
    }
}

#[test]
fn every_component_schema_and_inline_body_has_a_type() {
    let api = contract();
    for name in api["components"]["schemas"].as_object().unwrap().keys() {
        // Decoding the empty object either works or fails; either way the
        // type exists.
        assert!(round_trip(name, &json!({})).is_some(), "{name}");
    }
    for item in api["paths"].as_object().unwrap().values() {
        for operation in item.as_object().unwrap().values() {
            let Some(operation_id) = operation["operationId"].as_str() else {
                continue;
            };
            if let Some(ty) = request_type(&api, operation_id) {
                assert!(round_trip(&ty, &json!({})).is_some(), "{ty}");
            }
            for status in operation["responses"].as_object().unwrap().keys() {
                if let Some(ty) = response_type(&api, operation_id, status) {
                    assert!(round_trip(&ty, &json!({})).is_some(), "{ty}");
                }
            }
        }
    }
}

#[test]
fn unknown_fields_and_enum_values_are_tolerated() {
    let problem: Problem = serde_json::from_value(json!({
        "type": "about:blank",
        "title": "Conflict",
        "status": 409,
        "code": "a_later_code",
        "addedLater": true,
    }))
    .unwrap();
    assert_eq!(problem.code, ErrorCode::Unknown("a_later_code".into()));
    assert_eq!(
        serde_json::to_value(&problem).unwrap(),
        json!({"type": "about:blank", "title": "Conflict", "status": 409, "code": "a_later_code"})
    );

    let role: ProjectRole = serde_json::from_value(json!("auditor")).unwrap();
    assert_eq!(role, ProjectRole::Unknown("auditor".into()));
    assert_eq!(serde_json::to_value(&role).unwrap(), json!("auditor"));
    for known in ProjectRole::KNOWN {
        let encoded = serde_json::to_value(known).unwrap();
        assert_eq!(
            &serde_json::from_value::<ProjectRole>(encoded).unwrap(),
            known
        );
    }
}

#[test]
fn the_error_code_type_is_the_sdk_error_code() {
    let code: types::ErrorCode = serde_json::from_value(json!("conflict")).unwrap();
    assert_eq!(code, ErrorCode::Conflict);
    assert_eq!(serde_json::to_value(&code).unwrap(), json!("conflict"));
}

#[test]
fn service_volume_paths_round_trip_alongside_id_only_references() {
    let member = json!({
        "name":"api",
        "image":{"id":"00000000-0000-0000-0000-000000000001"},
        "ports":[],
        "resources":{"cpuMillicores":100,"memoryBytes":0,"diskBytes":0,"gpuMemoryBytes":0},
        "restartPolicy":"always",
        "secrets":[],
        "volumes":[
            {"id":"00000000-0000-0000-0000-000000000002"},
            {"id":"00000000-0000-0000-0000-000000000003","destination":"/data"}
        ],
    });
    assert_round_trips("PermanentContainer", &member, "service volume references");
    let decoded: types::PermanentContainer = serde_json::from_value(member).unwrap();
    assert_eq!(decoded.volumes[0].destination, None);
    assert_eq!(decoded.volumes[1].destination.as_deref(), Some("/data"));
}

#[test]
fn the_service_member_output_shape_is_generated() {
    let wire = json!({
        "member": "web-1",
        "stdout": {"text": "ready\n", "truncated": false},
        "stderr": {"text": "", "truncated": true},
    });
    let decoded: ServiceMemberOutput = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(decoded.member, "web-1");
    assert_eq!(decoded.stdout.text, "ready\n");
    assert!(decoded.stderr.truncated);
    assert_eq!(serde_json::to_value(&decoded).unwrap(), wire);
}
