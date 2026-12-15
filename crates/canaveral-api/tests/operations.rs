//! The generated operation table equals the assembled contract. The contract
//! is read at run time, so a stale table fails here as well as in the
//! generator's own check.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use canaveral_api::{operation, OperationId, OPERATIONS};
use serde_json::Value;

const METHODS: [&str; 8] = [
    "delete", "get", "head", "options", "patch", "post", "put", "trace",
];

fn contract() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../api/openapi.json");
    let text = std::fs::read_to_string(path).expect("the assembled contract is readable");
    serde_json::from_str(&text).expect("the assembled contract is JSON")
}

/// (method, path) to the operation object, for every operation.
fn described(contract: &Value) -> BTreeMap<(String, String), Value> {
    let mut operations = BTreeMap::new();
    for (path, item) in contract["paths"].as_object().unwrap() {
        for method in METHODS {
            if let Some(operation) = item.get(method) {
                operations.insert((method.to_owned(), path.clone()), operation.clone());
            }
        }
    }
    operations
}

#[test]
fn the_table_equals_the_contract() {
    let contract = contract();
    let described = described(&contract);
    assert_eq!(OPERATIONS.len(), described.len());
    for entry in OPERATIONS {
        let key = (entry.method.as_str().to_lowercase(), entry.path.to_owned());
        let operation = described
            .get(&key)
            .unwrap_or_else(|| panic!("{key:?} is not in the contract"));
        let id = entry.id.as_str();
        assert_eq!(operation["operationId"], id);
        let actions: Vec<&str> = operation["x-authorization"]
            .as_array()
            .map(|actions| {
                actions
                    .iter()
                    .map(|a| a["action"].as_str().unwrap())
                    .collect()
            })
            .unwrap_or_default();
        let table: Vec<&str> = entry.actions.iter().map(|action| action.name).collect();
        assert_eq!(table, actions, "{id}");
        for (action, described) in entry.actions.iter().zip(
            operation["x-authorization"]
                .as_array()
                .into_iter()
                .flatten(),
        ) {
            assert_eq!(action.scope, described["scope"], "{id}");
            let actors: Vec<&str> = described["actors"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap())
                .collect();
            assert_eq!(action.actors, actors, "{id}");
        }
        assert_eq!(
            entry.binding,
            operation["x-domain-binding"].as_str(),
            "{id}"
        );
        let websocket = operation
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.starts_with("x-websocket-"));
        assert_eq!(entry.websocket.is_some(), websocket, "{id}");
        let body = operation
            .pointer("/requestBody/content/application~1json/schema/$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/components/schemas/"));
        assert_eq!(entry.request_body, body, "{id}");
        let statuses: BTreeSet<u16> = operation["responses"]
            .as_object()
            .unwrap()
            .keys()
            .map(|status| status.parse().unwrap())
            .collect();
        let table: BTreeSet<u16> = entry
            .success
            .iter()
            .chain(entry.problems)
            .copied()
            .collect();
        assert_eq!(table, statuses, "{id}");
        assert!(entry.problems.iter().all(|status| *status >= 400), "{id}");
        assert!(entry.success.iter().all(|status| *status < 400), "{id}");
        for name in entry.path_params {
            assert!(entry.path.contains(&format!("{{{name}}}")), "{id}: {name}");
        }
    }
}

#[test]
fn the_table_is_sorted_by_path_and_then_method() {
    let keys: Vec<(&str, &str)> = OPERATIONS
        .iter()
        .map(|entry| (entry.path, entry.method.as_str()))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort_by(|a, b| (a.0, a.1.to_lowercase()).cmp(&(b.0, b.1.to_lowercase())));
    assert_eq!(keys, sorted);
}

#[test]
fn operation_ids_are_unique_and_round_trip() {
    let names: Vec<&str> = OperationId::ALL.iter().map(|id| id.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(names, sorted, "OperationId::ALL is sorted and unique");
    assert_eq!(OperationId::ALL.len(), OPERATIONS.len());
    for id in OperationId::ALL {
        assert_eq!(OperationId::from_str(id.as_str()), Ok(*id));
        assert_eq!(operation(*id).id, *id);
    }
    assert!(OperationId::from_str("notAnOperation").is_err());
}
