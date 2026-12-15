//! The capability goldens of `canaveral-capability` decode as the generated
//! contract types, validate, and encode to the same JSON.

use canaveral_api::*;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../canaveral-capability/tests/fixtures")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn roundtrip<T: DeserializeOwned + Serialize + Validate>(value: &Value) {
    let decoded: T = from_value(value.clone()).unwrap_or_else(|error| panic!("{value}: {error}"));
    assert_eq!(&serde_json::to_value(decoded).unwrap(), value);
}

/// The operations the contract numbers: `CapabilityNumberedRequest`'s variants.
fn numbered_operations() -> Vec<String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../api/openapi.json");
    let contract: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    contract["components"]["schemas"]["CapabilityNumberedRequest"]["allOf"][1]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variant| {
            variant["properties"]["operation"]["const"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[test]
fn every_capability_request_round_trips() {
    let requests = fixture("requests-v1.json");
    let requests = requests.as_array().unwrap();
    assert_eq!(requests.len(), CapabilityOperation::ALL.len());
    let numbered = numbered_operations();
    for request in requests {
        let operation = request["operation"].as_str().unwrap();
        let mut request = request.clone();
        // The golden shows each operation's arguments and leaves some ordered
        // operations without their mutation number. The contract numbers
        // them, as the agent does, so the unnumbered form is refused.
        if numbered.iter().any(|name| name == operation) && request.get("mutation").is_none() {
            assert!(
                from_value::<CapabilityRequest>(request.clone()).is_err(),
                "{request}"
            );
            request["mutation"] = Value::from(1);
        }
        roundtrip::<CapabilityRequest>(&request);
        let decoded: CapabilityRequest = from_value(request.clone()).unwrap();
        let is_numbered = matches!(decoded, CapabilityRequest::CapabilityNumberedRequest(_));
        assert_eq!(is_numbered, request.get("mutation").is_some(), "{request}");
    }
}

#[test]
fn every_capability_result_round_trips() {
    let results = fixture("results-v1.json");
    let results = results.as_object().unwrap();
    let mut seen = 0;
    macro_rules! check {
        ($($fixture:literal => $ty:ty),* $(,)?) => {$(
            roundtrip::<$ty>(&results[$fixture]);
            seen += 1;
        )*};
    }
    check!(
        "AccessibilityNode" => AccessibilityNode,
        "AccessibilityPage" => AccessibilityPage,
        "AppId" => AppId,
        "AppPage" => AppPage,
        "ByteRange" => CapabilityByteRange,
        "CommandId" => CommandId,
        "CommandStatus" => CommandStatus,
        "DisplayFrame" => DisplayFrame,
        "DownloadReady" => TransferReady,
        "Empty" => CapabilityEmpty,
        "FileInfo" => FileInfo,
        "FilePage" => FilePage,
        "Manifest" => TransferManifest,
        "SnapshotId" => LifecycleSnapshotId,
        "TerminalId" => TerminalId,
        "TerminalOutput" => TerminalOutput,
        "TransferPosition" => TransferPosition,
        "ViewId" => DisplayViewId,
        "Written" => CapabilityWritten,
    );
    assert_eq!(seen, results.len());
}

#[test]
fn every_transfer_step_round_trips() {
    let steps = fixture("transfers-v1.json");
    // The golden also carries a step the agent decodes as unknown. The server
    // decodes strictly, so the contract refuses it.
    let unknown = |step: &Value| step["step"] == "unknown";
    for step in steps["upload"].as_array().unwrap() {
        // The status step is unnumbered, so the contract keeps it apart.
        if step["step"] == "status" {
            roundtrip::<FileUploadStatus>(step);
            assert!(from_value::<FileUpload>(step.clone()).is_err(), "{step}");
        } else if unknown(step) {
            assert!(from_value::<FileUpload>(step.clone()).is_err(), "{step}");
        } else {
            roundtrip::<FileUpload>(step);
        }
    }
    for step in steps["download"].as_array().unwrap() {
        // The read step is unnumbered, so the contract keeps it apart.
        if step["step"] == "read" {
            roundtrip::<FileDownloadRead>(step);
        } else if unknown(step) {
            assert!(from_value::<FileDownload>(step.clone()).is_err(), "{step}");
        } else {
            roundtrip::<FileDownload>(step);
        }
    }
}
