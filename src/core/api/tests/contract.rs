//! The generated types refuse what the contract refuses.

use canaveral_api::*;
use serde_json::{json, Value};

fn refused<T: serde::de::DeserializeOwned + Validate + std::fmt::Debug>(value: Value) -> String {
    match from_value::<T>(value.clone()) {
        Ok(decoded) => panic!("{value} decoded as {decoded:?}"),
        Err(error) => error.to_string(),
    }
}

fn request(operation: &str, arguments: Value) -> Value {
    json!({"version": 1, "operation": operation, "arguments": arguments})
}

#[test]
fn constrained_primitives_are_validated_newtypes() {
    assert!(Name::new("web".into()).is_ok());
    assert!(Name::new(String::new()).is_err());
    assert!(Name::new(" ".into()).is_err());
    assert!(Name::new("x".repeat(129)).is_err());
    assert!(Id::new("6f1c2a54-31a4-4d39-9d1b-1f1f0a8a7d10".into()).is_ok());
    assert!(Id::new("not-a-uuid".into()).is_err());
    assert!(VolumeBytes::new(8192).is_ok());
    for bytes in [0, 4097, 1_099_511_627_776 + 4096] {
        assert!(VolumeBytes::new(bytes).is_err(), "{bytes}");
    }
    assert!(FileMode::new(0o777).is_ok());
    assert!(FileMode::new(0o1000).is_err());
    assert!(CapabilityHandle::new(u64::MAX).is_ok());
    assert!(CapabilityHandle::new(0).is_err());
    // Decoding refuses an out-of-bounds newtype as well.
    assert!(serde_json::from_value::<Version>(json!(0)).is_err());
    assert!(serde_json::from_value::<Cursor>(json!("")).is_err());
}

#[test]
fn hand_written_path_pattern_refuses_escapes() {
    assert!(CapabilityPath::new("notes/today.txt".into()).is_ok());
    for path in ["", "../etc", "a/./b", "/abs", ".canaveral-state", "a//b"] {
        assert!(CapabilityPath::new(path.into()).is_err(), "{path}");
    }
    assert!(CapabilityDirectory::new(String::new()).is_ok());
}

#[test]
fn requests_refuse_unknown_fields_bounds_and_constants() {
    let read = json!({"path": "notes.txt", "offset": 0, "limit": 10});
    assert!(from_value::<CapabilityRequest>(request("files.read", read.clone())).is_ok());

    let mut unknown = read.clone();
    unknown["extra"] = json!(true);
    refused::<CapabilityRequest>(request("files.read", unknown));

    let mut escaping = read.clone();
    escaping["path"] = json!("../secret");
    refused::<CapabilityRequest>(request("files.read", escaping));

    let mut version = request("files.read", read.clone());
    version["version"] = json!(2);
    refused::<CapabilityRequest>(version);

    refused::<CapabilityRequest>(request("files.unknown", read.clone()));
    // A numbered operation needs its mutation number, and it is at least one.
    let write = json!({"path": "a", "offset": 0, "data": ""});
    refused::<CapabilityRequest>(request("files.write", write.clone()));
    let mut numbered = request("files.write", write);
    numbered["mutation"] = json!(0);
    refused::<CapabilityRequest>(numbered);
}

#[test]
fn objects_refuse_missing_and_out_of_range_fields() {
    let problem = json!({
        "type": "urn:canaveral:problem:not_found",
        "title": "Not found",
        "status": 404,
        "code": "not_found",
    });
    let decoded: Problem = from_value(problem.clone()).unwrap();
    assert_eq!(serde_json::to_value(&decoded).unwrap(), problem);

    let mut status = problem.clone();
    status["status"] = json!(200);
    assert!(refused::<Problem>(status).starts_with("/status"));

    let mut kind = problem.clone();
    kind["type"] = json!("about:blank");
    refused::<Problem>(kind);

    let mut missing = problem.clone();
    missing.as_object_mut().unwrap().remove("title");
    refused::<Problem>(missing);

    let mut code = problem;
    code["code"] = json!("no_such_code");
    refused::<Problem>(code);
}

#[test]
fn optional_nullable_fields_round_trip_absent_and_null() {
    for list in [
        json!({"limit": 5}),
        json!({"limit": 5, "cursor": null}),
        json!({"limit": 5, "cursor": "next"}),
    ] {
        let decoded: AppList = from_value(list.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), list);
    }
    let page = json!({"entries": [], "cursor": null, "skipped": 0});
    let decoded: FilePage = from_value(page.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), page);
    let mut missing = page;
    missing.as_object_mut().unwrap().remove("cursor");
    refused::<FilePage>(missing);
}

#[test]
fn database_requests_validate_engine_names_and_nullable_service_ids() {
    for (name, engine) in [
        ("a".into(), "postgresql"),
        (format!("db-{}", "x".repeat(60)), "sqlite"),
    ] {
        let body = json!({"name": name, "engine": engine});
        let spec: CreateDatabaseRequest = from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(spec).unwrap(), body);
    }

    for name in [
        String::new(),
        "a".repeat(64),
        "Uppercase".into(),
        "has.dot".into(),
        "has_underscore".into(),
        "-leading".into(),
        "trailing-".into(),
        "newline\n".into(),
    ] {
        refused::<CreateDatabaseRequest>(json!({"name": name, "engine": "sqlite"}));
    }
    refused::<CreateDatabaseRequest>(json!({"name": "db", "engine": "mysql"}));

    for service_id in [Value::Null, json!("00000000-0000-4000-8000-000000000001")] {
        let body = json!({"serviceId": service_id});
        let binding: BindDatabaseRequest = from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(binding).unwrap(), body);
    }
    refused::<BindDatabaseRequest>(json!({}));
    refused::<BindDatabaseRequest>(json!({"serviceId": "invalid"}));
}

#[test]
fn a_desired_database_resource_round_trips_in_a_watch_upsert() {
    let database = "00000000-0000-4000-8000-000000000001";
    let organisation = "00000000-0000-4000-8000-000000000002";
    let project = "00000000-0000-4000-8000-000000000003";
    let body = json!({
        "version": 1,
        "type": "upsert",
        "cursor": "cursor",
        "subject": {
            "kind": "database",
            "id": database,
            "organisationId": organisation,
            "projectId": project
        },
        "resource": {
            "id": database,
            "project": {"organisationId": organisation, "projectId": project},
            "version": 2,
            "spec": {"name": "app-data", "engine": "postgresql"},
            "serviceId": null
        },
        "resourceVersion": 2
    });
    let message: WatchMessage = from_value(body.clone()).unwrap();
    assert!(matches!(
        &message,
        WatchMessage::WatchUpsert(upsert)
            if upsert.subject.kind == WatchSubjectKind::Database
                && matches!(&upsert.resource, WatchUpsertResource::DatabaseResource(_))
    ));
    assert_eq!(serde_json::to_value(message).unwrap(), body);
}
