//! `api/openapi.yaml` defines the capability contract. These tests fail when
//! the Rust wire types drift from it in either direction.

use canaveral_capability::*;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

/// Rust result record and the schema that defines it.
const RESULTS: &[(&str, &str)] = &[
    ("Empty", "CapabilityEmpty"),
    ("FileInfo", "FileInfo"),
    ("FilePage", "FilePage"),
    ("ByteRange", "CapabilityByteRange"),
    ("Written", "CapabilityWritten"),
    ("TransferPosition", "TransferPosition"),
    ("DownloadReady", "TransferReady"),
    ("Manifest", "TransferManifest"),
    ("CommandId", "CommandId"),
    ("CommandStatus", "CommandStatus"),
    ("TerminalId", "TerminalId"),
    ("TerminalOutput", "TerminalOutput"),
    ("ViewId", "DisplayViewId"),
    ("DisplayFrame", "DisplayFrame"),
    ("AccessibilityNode", "AccessibilityNode"),
    ("AccessibilityPage", "AccessibilityPage"),
    ("AppId", "AppId"),
    ("AppPage", "AppPage"),
    ("SnapshotId", "LifecycleSnapshotId"),
];

/// Argument values the API refuses and the Rust types decode, because the
/// adapter checks them after decoding. The test fails when this list misses
/// a difference or names one that is gone.
const STRICTER_ARGUMENTS: &[&str] = &[
    "args: too many",
    "cols: below minimum",
    "command: below minimum",
    "control: below minimum",
    "cwd: too long",
    "limit: below minimum",
    "max_height: below minimum",
    "max_width: below minimum",
    "mode: above maximum",
    "path: too long",
    "port: below minimum",
    "rows: below minimum",
    "session: below minimum",
    "sha256: wrong pattern",
    "step: unrecognized",
    "stream: below minimum",
    "timeout_ms: below minimum",
    "transfer: below minimum",
    "view: below minimum",
];

/// Result values the API never returns and the Rust types decode. Unrecognized
/// enum values become `Unknown` and an absent nullable field becomes `None`.
/// The consumer checks handles, digests and the size of a display frame.
const STRICTER_RESULTS: &[&str] = &[
    "bytes: above maximum",
    "bytes: below minimum",
    "code: missing",
    "command: below minimum",
    "cursor: missing",
    "failure: missing",
    "failure: unrecognized",
    "height: above maximum",
    "height: below minimum",
    "kind: unrecognized",
    "mime: unrecognized",
    "parent: missing",
    "sequence: below minimum",
    "session: below minimum",
    "sha256: wrong pattern",
    "signal: missing",
    "state: unrecognized",
    "transfer: below minimum",
    "view: below minimum",
    "width: above maximum",
    "width: below minimum",
];

struct Api(Value);

impl Api {
    fn load() -> Self {
        Self(serde_yaml_ng::from_str(include_str!("../../../../api/openapi.yaml")).unwrap())
    }

    fn named(&self, name: &str) -> &Value {
        let schema = &self.0["components"]["schemas"][name];
        assert!(schema.is_object(), "missing API schema {name}");
        schema
    }

    fn resolve<'a>(&'a self, schema: &'a Value) -> &'a Value {
        match schema["$ref"].as_str() {
            Some(target) => {
                self.resolve(self.0.pointer(target.strip_prefix('#').unwrap()).unwrap())
            }
            None => schema,
        }
    }

    fn validator(&self, schema: &Value) -> jsonschema::Validator {
        jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .build(&json!({"components": self.0["components"], "allOf": [schema]}))
            .unwrap()
    }

    /// Operation name and its argument schema.
    fn arguments(&self) -> Vec<(&str, &Value)> {
        self.named("CapabilityRequest")["allOf"][1]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variant| {
                let properties = &variant["properties"];
                (
                    properties["operation"]["const"].as_str().unwrap(),
                    &properties["arguments"],
                )
            })
            .collect()
    }

    fn invoke(&self) -> &Value {
        self.0["paths"]
            .as_object()
            .unwrap()
            .values()
            .map(|path| &path["put"])
            .find(|operation| operation["operationId"] == "invokeCapability")
            .unwrap()
    }

    /// A value with every property present.
    fn sample(&self, schema: &Value) -> Value {
        let schema = self.resolve(schema);
        for key in ["oneOf", "anyOf"] {
            if let Some(options) = schema[key].as_array() {
                return self.sample(&options[0]);
            }
        }
        if let Some(value) = schema.get("const") {
            return value.clone();
        }
        if let Some(values) = schema["enum"].as_array() {
            return values[0].clone();
        }
        match kind(schema) {
            "object" => Value::Object(match schema["properties"].as_object() {
                Some(properties) => properties
                    .iter()
                    .map(|(name, property)| (name.clone(), self.sample(property)))
                    .collect(),
                None if schema["additionalProperties"].is_object() => {
                    Map::from_iter([("key".into(), self.sample(&schema["additionalProperties"]))])
                }
                None => Map::new(),
            }),
            "array" => json!([self.sample(&schema["items"])]),
            "integer" => schema["minimum"].clone(),
            "boolean" => json!(true),
            "string" => {
                let validator = self.validator(schema);
                [json!("example"), json!("YQ=="), json!("a".repeat(64))]
                    .into_iter()
                    .find(|value| validator.is_valid(value))
                    .expect("no sample matches the string schema")
            }
            other => panic!("no sample for schema type {other:?}"),
        }
    }

    /// Valid and invalid values around every rule of a schema, labelled with
    /// the innermost property they change.
    fn probes(&self, name: &str, schema: &Value) -> Vec<(String, Value)> {
        let schema = self.resolve(schema);
        let mut probes = Vec::new();
        let mut add = |probe: &str, value: Value| probes.push((format!("{name}: {probe}"), value));
        for key in ["oneOf", "anyOf"] {
            if let Some(options) = schema[key].as_array() {
                return options
                    .iter()
                    .flat_map(|option| self.probes(name, option))
                    .collect();
            }
        }
        if schema.get("const").is_some() || schema.get("enum").is_some() {
            for value in schema["enum"].as_array().into_iter().flatten() {
                add("declared", value.clone());
            }
            add("declared", self.sample(schema));
            add("unrecognized", json!("unrecognized"));
            return probes;
        }
        if schema["type"].is_array() {
            add("null", Value::Null);
        }
        match kind(schema) {
            "object" => {
                let sample = self.sample(schema);
                add("complete", sample.clone());
                let mut extended = sample.clone();
                extended["unexpected"] = json!(1);
                add("extended", extended);
                add("wrong type", json!("text"));
                let fields: Vec<(String, &Value)> = match schema["properties"].as_object() {
                    Some(properties) => properties
                        .iter()
                        .map(|(field, property)| (field.clone(), property))
                        .collect(),
                    None => vec![("key".into(), &schema["additionalProperties"])],
                };
                for (field, property) in fields {
                    if !property.is_object() {
                        continue;
                    }
                    let mut without = sample.clone();
                    without.as_object_mut().unwrap().remove(&field);
                    probes.push((format!("{field}: missing"), without));
                    for (label, value) in self.probes(&field, property) {
                        let mut changed = sample.clone();
                        changed[&field] = value;
                        probes.push((label, changed));
                    }
                }
            }
            "array" => {
                add("empty", json!([]));
                add("wrong type", json!("text"));
                if let Some(most) = schema["maxItems"].as_u64() {
                    let item = self.sample(&schema["items"]);
                    add("too many", json!(vec![item; most as usize + 1]));
                }
                for (label, value) in self.probes(name, &schema["items"]) {
                    probes.push((label, json!([value])));
                }
            }
            "integer" => {
                let (least, most) = (&schema["minimum"], &schema["maximum"]);
                add("minimum", least.clone());
                add("maximum", most.clone());
                add("below minimum", json!(least.as_i64().unwrap() - 1));
                // The next integer after a 64-bit bound has no JSON number type.
                if let Some(next) = most.as_u64().unwrap().checked_add(1) {
                    add("above maximum", json!(next));
                }
                add("wrong type", json!("1"));
            }
            "boolean" => add("wrong type", json!("true")),
            "null" => add("null", Value::Null),
            "string" => {
                add("complete", self.sample(schema));
                add("wrong type", json!(1));
                if schema.get("pattern").is_some() {
                    add("wrong pattern", json!("%%%"));
                }
                if let Some(most) = schema["maxLength"].as_u64() {
                    add("too long", json!("A".repeat(most as usize + 4)));
                }
            }
            other => panic!("no probes for schema type {other:?}"),
        }
        probes
    }
}

fn kind(schema: &Value) -> &str {
    schema["type"]
        .as_str()
        .or_else(|| schema["type"][0].as_str())
        .unwrap_or_default()
}

fn operation(name: &str) -> Operation {
    serde_json::from_value(json!(name)).unwrap()
}

fn request(operation: Operation, arguments: Value) -> Request {
    Request::new(operation, None, arguments).unwrap()
}

fn names(values: &Value) -> Vec<&str> {
    let values = values.as_array().unwrap().iter();
    values.map(|value| value.as_str().unwrap()).collect()
}

/// An absent nullable field and an explicit null mean the same.
fn without_nulls(value: &Value) -> Value {
    let mut value = value.clone();
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, field| !field.is_null());
    }
    value
}

/// Compare one schema with its Rust type. Every value the API allows must
/// decode and encode unchanged. Returns the labels only the API refuses.
fn compare(
    api: &Api,
    context: &str,
    schema: &Value,
    roundtrip: impl Fn(&Value) -> Option<Value>,
) -> BTreeSet<String> {
    let validator = api.validator(schema);
    let mut stricter = BTreeSet::new();
    for (label, value) in api.probes("value", schema) {
        let decoded = roundtrip(&value);
        if validator.is_valid(&value) {
            let decoded = decoded.unwrap_or_else(|| panic!("{context} refuses {label}"));
            assert_eq!(
                without_nulls(&decoded),
                without_nulls(&value),
                "{context} changes {label}"
            );
        } else if decoded.is_some() {
            stricter.insert(label);
        }
    }
    let sample = api.sample(schema);
    assert_eq!(
        roundtrip(&sample).as_ref(),
        Some(&sample),
        "{context} has other fields"
    );
    stricter
}

#[test]
fn operations_match_the_api() {
    let api = Api::load();
    let all: Vec<_> = Operation::ALL
        .iter()
        .map(|operation| operation.wire_name().unwrap())
        .collect();
    assert_eq!(names(&api.named("CapabilityOperation")["enum"]), all);
    let bound: Vec<_> = api.arguments().into_iter().map(|(name, _)| name).collect();
    assert_eq!(bound, all);
    let results = api.invoke()["x-capability-results"].as_object().unwrap();
    assert_eq!(
        results.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        all.iter().copied().collect()
    );

    let version = &api.named("CapabilityRequest")["allOf"][0]["properties"]["version"]["const"];
    assert_eq!(version, VERSION);
    let schema = api.validator(api.named("CapabilityRequest"));
    let accepts = |value: &Value| {
        serde_json::from_value::<Request>(value.clone())
            .is_ok_and(|request| request.validate_arguments().is_ok())
    };
    for (name, arguments) in api.arguments() {
        let call = json!({"version": 1, "operation": name, "mutation": 1, "arguments": api.sample(arguments)});
        assert!(schema.is_valid(&call) && accepts(&call), "{name}");
        for (field, value) in [
            ("version", json!(2)),
            ("operation", json!("files.rename")),
            ("mutation", json!(-1)),
            ("arguments", json!({"unexpected": true})),
            ("unexpected", json!(1)),
        ] {
            let mut changed = call.clone();
            changed[field] = value;
            assert!(
                !schema.is_valid(&changed) && !accepts(&changed),
                "{name} {field}"
            );
        }
    }
}

#[test]
fn arguments_match_the_api() {
    let api = Api::load();
    let mut stricter = BTreeSet::new();
    for (name, schema) in api.arguments() {
        stricter.extend(compare(&api, name, schema, |value| {
            request(operation(name), value.clone()).roundtrip_arguments()
        }));
    }
    assert_eq!(
        stricter.iter().map(String::as_str).collect::<Vec<_>>(),
        STRICTER_ARGUMENTS
    );
}

#[test]
fn results_match_the_api() {
    let api = Api::load();
    let records: Vec<_> = RESULT_RECORDS.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        RESULTS.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        records
    );
    let mut stricter = BTreeSet::new();
    for (record, schema) in RESULTS {
        stricter.extend(compare(&api, record, api.named(schema), |value| {
            roundtrip_result_record(record, value)
        }));
    }
    assert_eq!(
        stricter.iter().map(String::as_str).collect::<Vec<_>>(),
        STRICTER_RESULTS
    );

    // Each operation returns exactly the records the API binds to it. A
    // transfer operation returns the union over its steps.
    for (name, arguments) in api.arguments() {
        let schema = api.validator(&api.invoke()["x-capability-results"][name]);
        let valid = api.validator(arguments);
        let validators: Vec<_> = api
            .probes("value", arguments)
            .into_iter()
            .filter(|(_, value)| valid.is_valid(value))
            .map(|(_, value)| {
                request(operation(name), value).success_validator(ContractVersion::V1)
            })
            .collect();
        for (record, result) in RESULTS {
            let value = api.sample(api.named(result));
            assert_eq!(
                validators.iter().any(|accepts| accepts(&value)),
                schema.is_valid(&value),
                "{name} returning {record}"
            );
        }
    }
}

/// List every known variant and fail to compile when one is missing.
macro_rules! known {
    ($name:ident: $($variant:ident),+ $(,)?) => {{
        fn _exhaustive(value: $name) {
            match value { $($name::$variant => {})+ $name::Unknown => {} }
        }
        serde_json::to_value([$($name::$variant),+]).unwrap()
    }};
}

#[test]
fn enums_and_bounds_match_the_api() {
    let api = Api::load();
    let errors = known!(Error: CapabilityUnsupported, InvalidRequest, InvalidPath, NotFound,
        PermissionDenied, Conflict, LimitExceeded, IntegrityMismatch, CursorExpired, Cancelled,
        DeadlineExceeded, Io);
    assert_eq!(api.named("CapabilityError")["enum"], errors);
    let problems = names(&api.named("ErrorCode")["enum"]);
    for error in names(&errors) {
        let problem = match error {
            "not_found" => "capability_not_found",
            other => other,
        };
        assert!(problems.contains(&problem), "{problem}");
    }
    assert_eq!(
        api.named("FileInfo")["properties"]["kind"]["enum"],
        known!(FileKind: File, Directory, Other)
    );
    assert_eq!(
        api.named("CommandStatus")["properties"]["state"]["enum"],
        known!(ProcessState: Running, Exited, Cancelled, TimedOut, Failed)
    );

    assert_eq!(api.named("CapabilityPath")["maxLength"], MAX_PATH_BYTES);
    assert_eq!(
        api.named("CapabilityBytes")["maxLength"],
        CHUNK_BYTES.div_ceil(3) * 4
    );
    let largest = serde_json::to_value(Bytes::new(vec![0; CHUNK_BYTES]).unwrap()).unwrap();
    assert!(api
        .validator(api.named("CapabilityBytes"))
        .is_valid(&largest));

    let limits = Limits {
        network: Some(NetworkLimits::default()),
        ..Limits::default()
    };
    let limits = serde_json::to_value(limits).unwrap();
    let schema =
        &api.named("TargetCapabilities")["properties"]["advertisement"]["properties"]["limits"];
    let fields = |value: &Value| -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(fields(&schema["properties"]), fields(&limits));
    assert!(api.validator(schema).is_valid(&limits));
    let network = &api.named("NetworkLimits")["properties"];
    assert_eq!(fields(network), fields(&limits["network"]));
    for (name, value) in limits["network"].as_object().unwrap() {
        let bound = network[name]
            .get("maximum")
            .or_else(|| network[name].get("const"));
        assert_eq!(bound, Some(value), "{name}");
    }
}
