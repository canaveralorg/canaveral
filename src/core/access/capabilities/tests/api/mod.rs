//! `src/core/api/openapi.yaml` defines the capability contract. These tests fail when
//! the Rust wire types drift from it in either direction.
//!
//! Every boundary case starts from a Rust value and tries the same values in
//! every field, whatever the schema says about that field. The schema and the
//! Rust types must agree on each one, except where a [`Rule`] names the exact
//! operation, field and bound that only one side states.

use canaveral_capability::*;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// A bound that only one side states. The API states all but the last, and
/// Rust does not check those while decoding.
#[derive(Clone, Copy, Debug)]
enum Rule {
    AtLeast(u64),
    AtMost(u64),
    MostItems(usize),
    /// Other text decodes: as `Unknown` for an enum, unchanged for a string.
    Known(&'static [&'static str]),
    /// An absent nullable field decodes as `None`.
    Present,
    /// Rust counts the UTF-8 bytes of a path. JSON Schema counts characters.
    PathBytes,
}
use Rule::*;

impl Rule {
    /// Whether this rule refuses the value. `None` is an absent field.
    fn refuses(self, value: Option<&Value>) -> bool {
        match (self, value) {
            (AtLeast(least), Some(Value::Number(value))) => {
                value.as_u64().map_or(value.is_i64(), |value| value < least)
            }
            (AtMost(most), Some(value)) => value.as_u64().is_some_and(|value| value > most),
            (MostItems(most), Some(Value::Array(items))) => items.len() > most,
            (Known(known), Some(Value::String(text))) => !known.contains(&text.as_str()),
            (Present, None) => true,
            (PathBytes, Some(Value::String(path))) => {
                let within = |count: fn(&str) -> usize| {
                    count(path) <= MAX_PATH_BYTES
                        && path
                            .split('/')
                            .all(|part| count(part) <= MAX_COMPONENT_BYTES)
                };
                within(|text| text.chars().count()) && !within(str::len)
            }
            _ => false,
        }
    }

    /// Values on both sides of the bound.
    fn edges(self) -> Vec<Value> {
        match self {
            AtLeast(bound) | AtMost(bound) => (bound.saturating_sub(1)..=bound + 1)
                .map(Value::from)
                .collect(),
            MostItems(most) => vec![json!(vec!["a"; most]), json!(vec!["a"; most + 1])],
            Known(known) => known.iter().map(|text| json!(text)).collect(),
            Present => Vec::new(),
            PathBytes => {
                let segment = "é".repeat(127);
                // Fifteen full segments and their separators take 3,825 bytes.
                let full = format!("{segment}/").repeat(15);
                vec![
                    json!(segment),
                    json!(format!("{segment}x")),
                    json!(format!("{segment}é")),
                    json!(format!("{full}{segment}/{}", "x".repeat(16))),
                    json!(format!("{full}{segment}/{}", "x".repeat(17))),
                ]
            }
        }
    }
}

type Rules = &'static [(&'static str, &'static [(&'static str, Rule)])];

/// Argument bounds that only one side states, by operation and step. Adapters
/// check those of the API after decoding.
const ARGUMENT_RULES: Rules = &[
    ("files.list", &[("path", PathBytes), ("limit", AtLeast(1))]),
    ("files.stat", &[("path", PathBytes)]),
    ("files.delete", &[("path", PathBytes)]),
    ("files.download open", &[("path", PathBytes)]),
    ("apps.install", &[("path", PathBytes)]),
    ("files.read", &[("path", PathBytes), ("limit", AtLeast(1))]),
    (
        "files.write",
        &[("path", PathBytes), ("mode", AtMost(0o777))],
    ),
    (
        "files.mkdir",
        &[("path", PathBytes), ("mode", AtMost(0o777))],
    ),
    (
        "files.upload begin",
        &[("path", PathBytes), ("mode", AtMost(0o777))],
    ),
    ("files.upload chunk", &[("transfer", AtLeast(1))]),
    ("files.upload status", &[("transfer", AtLeast(1))]),
    ("files.upload finish", &[("transfer", AtLeast(1))]),
    ("files.upload abort", &[("transfer", AtLeast(1))]),
    (
        "files.download read",
        &[("transfer", AtLeast(1)), ("limit", AtLeast(1))],
    ),
    ("files.download close", &[("transfer", AtLeast(1))]),
    (
        "terminal.open",
        &[
            ("rows", AtLeast(1)),
            ("cols", AtLeast(1)),
            ("process.cwd", PathBytes),
            ("process.args", MostItems(128)),
            ("process.timeout_ms", AtLeast(1)),
        ],
    ),
    ("terminal.attach", &[("session", AtLeast(1))]),
    (
        "terminal.resize",
        &[
            ("session", AtLeast(1)),
            ("rows", AtLeast(1)),
            ("cols", AtLeast(1)),
        ],
    ),
    ("terminal.write", &[("session", AtLeast(1))]),
    ("terminal.reconnect", &[("session", AtLeast(1))]),
    ("terminal.close", &[("session", AtLeast(1))]),
    (
        "commands.run",
        &[
            ("cwd", PathBytes),
            ("args", MostItems(128)),
            ("timeout_ms", AtLeast(1)),
        ],
    ),
    ("commands.inspect", &[("command", AtLeast(1))]),
    ("commands.cancel", &[("command", AtLeast(1))]),
    (
        "display.open",
        &[("max_width", AtLeast(1)), ("max_height", AtLeast(1))],
    ),
    (
        "display.frames",
        &[("view", AtLeast(1)), ("control", AtLeast(1))],
    ),
    ("display.close", &[("view", AtLeast(1))]),
    ("accessibility.tree", &[("limit", AtLeast(1))]),
    ("accessibility.query", &[("limit", AtLeast(1))]),
    ("apps.list", &[("limit", AtLeast(1))]),
    (
        "network.tunnel",
        &[("port", AtLeast(1)), ("stream", AtLeast(1))],
    ),
    (
        "network.forward",
        &[("port", AtLeast(1)), ("control", AtLeast(1))],
    ),
];

/// Result bounds that only the API states, by Rust record.
const RESULT_RULES: Rules = &[
    ("FileInfo", &[("kind", Known(FILE_KINDS))]),
    (
        "FilePage",
        &[("cursor", Present), ("entries.0.kind", Known(FILE_KINDS))],
    ),
    ("TransferPosition", &[("transfer", AtLeast(1))]),
    ("DownloadReady", &[("transfer", AtLeast(1))]),
    ("CommandId", &[("command", AtLeast(1))]),
    (
        "CommandStatus",
        &[
            ("state", Known(PROCESS_STATES)),
            ("failure", Known(ERRORS)),
            ("code", Present),
            ("signal", Present),
            ("failure", Present),
        ],
    ),
    ("TerminalId", &[("session", AtLeast(1))]),
    ("ViewId", &[("view", AtLeast(1))]),
    (
        "DisplayFrame",
        &[
            ("sequence", AtLeast(1)),
            ("width", AtLeast(1)),
            ("width", AtMost(1280)),
            ("height", AtLeast(1)),
            ("height", AtMost(1024)),
            ("mime", Known(&["image/png"])),
            ("manifest.bytes", AtLeast(1)),
            ("manifest.bytes", AtMost(4 * 1024 * 1024)),
        ],
    ),
    ("AccessibilityNode", &[("parent", Present)]),
    (
        "AccessibilityPage",
        &[("cursor", Present), ("entries.0.parent", Present)],
    ),
    ("AppPage", &[("cursor", Present)]),
];

const FILE_KINDS: &[&str] = &["file", "directory", "other"];
const PROCESS_STATES: &[&str] = &["running", "exited", "cancelled", "timed_out", "failed"];
const ERRORS: &[&str] = &[
    "capability_unsupported",
    "invalid_request",
    "invalid_path",
    "not_found",
    "permission_denied",
    "conflict",
    "limit_exceeded",
    "integrity_mismatch",
    "cursor_expired",
    "cancelled",
    "deadline_exceeded",
    "io",
];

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

    /// The argument object of each operation, or of each transfer step.
    fn arguments(&self) -> BTreeMap<String, &Value> {
        let mut arguments = BTreeMap::new();
        for envelope in ["CapabilityNumberedRequest", "CapabilityUnnumberedRequest"] {
            for variant in self.named(envelope)["allOf"][1]["oneOf"]
                .as_array()
                .unwrap()
            {
                let operation = variant["properties"]["operation"]["const"]
                    .as_str()
                    .unwrap();
                let schema = self.resolve(&variant["properties"]["arguments"]);
                let options = match schema["oneOf"].as_array() {
                    Some(options) => options.iter().collect(),
                    None => vec![schema],
                };
                for option in options {
                    let step = &option["properties"]["step"];
                    let steps = match step["enum"].as_array() {
                        Some(steps) => steps.iter().collect(),
                        None => vec![&step["const"]],
                    };
                    for step in steps {
                        let call = label(operation, step.as_str());
                        assert!(
                            arguments.insert(call.clone(), option).is_none(),
                            "two schemas for {call}"
                        );
                    }
                }
            }
        }
        arguments
    }

    /// The result schema of each operation, or of each transfer step.
    fn results(&self) -> BTreeMap<String, &Value> {
        let invoke = self.0["paths"]
            .as_object()
            .unwrap()
            .values()
            .map(|path| &path["put"])
            .find(|operation| operation["operationId"] == "invokeCapability")
            .unwrap();
        let results = invoke["x-capability-results"].as_object().unwrap();
        results
            .iter()
            .flat_map(|(operation, result)| match result["steps"].as_object() {
                Some(steps) => steps
                    .iter()
                    .map(|(step, result)| (label(operation, Some(step)), result))
                    .collect(),
                None => vec![(label(operation, None), result)],
            })
            .collect()
    }

    /// The path of every field the schema declares.
    fn fields(&self, schema: &Value, path: &str, found: &mut BTreeSet<String>) {
        let schema = self.resolve(schema);
        for (name, field) in schema["properties"].as_object().into_iter().flatten() {
            let path = join(path, name);
            self.fields(field, &path, found);
            found.insert(path);
        }
        if schema["items"].is_object() {
            self.fields(&schema["items"], &join(path, "0"), found);
        }
    }
}

fn label(operation: &str, step: Option<&str>) -> String {
    step.map_or(operation.into(), |step| format!("{operation} {step}"))
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.into()
    } else {
        format!("{path}.{name}")
    }
}

/// One valid call for each operation and transfer step that Rust declares,
/// with every field present and the mutation number Rust requires.
fn calls() -> Vec<(String, Request)> {
    let fixtures: Vec<Request> =
        serde_json::from_str(include_str!("../fixtures/requests-v1.json")).unwrap();
    let transfers: Value =
        serde_json::from_str(include_str!("../fixtures/transfers-v1.json")).unwrap();
    let mut calls = Vec::new();
    for (fixture, operation) in fixtures.into_iter().zip(Operation::ALL) {
        assert_eq!(fixture.operation, *operation);
        let name = operation.wire_name().unwrap();
        let declared = match operation {
            Operation::FilesUpload => Some(("upload", Upload::STEPS)),
            Operation::FilesDownload => Some(("download", Download::STEPS)),
            _ => None,
        };
        let arguments: Vec<Value> = match declared {
            Some((key, steps)) => {
                let samples = transfers[key].as_array().unwrap();
                let found: Vec<_> = samples.iter().map(|sample| &sample["step"]).collect();
                assert_eq!(found, steps.iter().collect::<Vec<_>>());
                let known = samples.iter().filter(|sample| sample["step"] != "unknown");
                known.cloned().collect()
            }
            None => vec![fixture.arguments],
        };
        for mut arguments in arguments {
            for pointer in ["/env", "/process/env"] {
                if let Some(env) = arguments.pointer_mut(pointer) {
                    *env = json!({"LANG": "C"});
                }
            }
            let name = label(name, arguments["step"].as_str());
            let mut call = Request::new(*operation, None, arguments).unwrap();
            call.mutation = call.requires_mutation().unwrap().then_some(1);
            // The sample names every Rust field: encoding adds none.
            assert_eq!(
                call.roundtrip_arguments().as_ref(),
                Some(&call.arguments),
                "{name}"
            );
            calls.push((name, call));
        }
    }
    calls
}

/// Values tried in every field.
fn battery() -> Vec<Value> {
    let mut values = vec![json!(null), json!(true), json!([]), json!({}), json!([1])];
    for bound in [
        0,
        u64::from(u8::MAX),
        u64::from(u16::MAX),
        i32::MAX as u64,
        u64::from(u32::MAX),
        i64::MAX as u64,
    ] {
        values.extend([json!(bound), json!(bound + 1)]);
    }
    values.extend([
        json!(u64::MAX),
        json!(-1),
        json!(i32::MIN),
        json!(i64::from(i32::MIN) - 1),
    ]);
    // Sixteen segments, the last of the given length.
    let segments = |last: usize| {
        format!(
            "{}{}/{}",
            format!("{}/", "s".repeat(255)).repeat(15),
            "s".repeat(127),
            "s".repeat(last)
        )
    };
    let hex = "0123456789abcdef".repeat(4);
    let text = [
        // Paths, with the longest path and segment and one byte more.
        "",
        ".",
        "..",
        "...",
        "../x",
        "x/..",
        "x/../y",
        "./x",
        "x/./y",
        "/x",
        "x/",
        "x//y",
        "..x",
        "x/y",
        ".canaveral-x",
        "x/.canaveral-x",
        ".canaveral",
        "x\0y",
        "x\ny",
        "x\n",
        "C:\\x",
        "naïve/é",
        // Base64, including non-canonical and missing padding.
        "YQ==",
        "YWI=",
        "YWJj",
        "YQ",
        "YR==",
        "YWJ=",
        "Y===",
        "YQ==YQ==",
        "%%%",
        "YWJj\n",
    ];
    values.extend(text.map(Value::from));
    values.extend([
        json!("s".repeat(255)),
        json!("s".repeat(256)),
        json!(segments(128)),
        json!(segments(129)),
        json!(hex),
        json!(hex[1..]),
        json!(hex.to_uppercase()),
        json!(format!("{hex}0")),
    ]);
    // The longest data and up to four bytes more, with each padding.
    for bytes in CHUNK_BYTES - 2..=CHUNK_BYTES + 4 {
        use base64::{engine::general_purpose::STANDARD, Engine};
        values.push(json!(STANDARD.encode(vec![0; bytes])));
    }
    values
}

/// Every variant of `sample` with one field removed, added or replaced.
/// Each carries the path of the field and its value, or `None` when removed.
fn cases(sample: &Value, values: &[Value], rules: &[(&str, Rule)]) -> Vec<Case> {
    fn walk(
        node: &Value,
        path: &str,
        values: &[Value],
        rules: &[(&str, Rule)],
        rebuild: &dyn Fn(Value) -> Value,
        found: &mut Vec<Case>,
    ) {
        let edges = rules.iter().filter(|(field, _)| *field == path);
        for value in edges
            .flat_map(|(_, rule)| rule.edges())
            .chain(values.iter().cloned())
            // Serde also decodes a record from a positional array. No client may.
            .filter(|value| !(node.is_object() && value.is_array()))
        {
            found.push((path.into(), Some(value.clone()), rebuild(value)));
        }
        let children: Vec<(String, &Value)> = match node {
            Value::Object(fields) => {
                let mut extended = node.clone();
                extended["unexpected"] = json!(1);
                let name = join(path, "unexpected");
                found.push((name, Some(json!(1)), rebuild(extended)));
                for field in fields.keys() {
                    let mut without = node.clone();
                    without.as_object_mut().unwrap().remove(field);
                    found.push((join(path, field), None, rebuild(without)));
                }
                fields
                    .iter()
                    .map(|(name, child)| (name.clone(), child))
                    .collect()
            }
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(index, child)| (index.to_string(), child))
                .collect(),
            _ => return,
        };
        for (name, child) in children {
            let replace = |value: Value| {
                let mut changed = node.clone();
                match &mut changed {
                    Value::Object(fields) => fields[&name] = value,
                    Value::Array(items) => items[name.parse::<usize>().unwrap()] = value,
                    _ => unreachable!("only containers have children"),
                }
                rebuild(changed)
            };
            walk(child, &join(path, &name), values, rules, &replace, found);
        }
    }
    let mut found = Vec::new();
    walk(sample, "", values, rules, &|value| value, &mut found);
    found
}
type Case = (String, Option<Value>, Value);

fn rules_for(rules: Rules, context: &str) -> &'static [(&'static str, Rule)] {
    let found = rules.iter().find(|(name, _)| *name == context);
    found.map_or(&[], |(_, rules)| rules)
}

/// The schema and Rust agree on every case, apart from the listed rules, and
/// every listed rule is one that its side really states.
fn compare(
    context: &str,
    sample: &Value,
    rules: &[(&str, Rule)],
    schema: impl Fn(&Value) -> bool,
    rust: impl Fn(&Value) -> bool,
) {
    assert!(schema(sample) && rust(sample), "{context} sample");
    let mut used = BTreeSet::new();
    for (field, value, changed) in cases(sample, &battery(), rules) {
        let refusing = rules
            .iter()
            .position(|(name, rule)| *name == field && rule.refuses(value.as_ref()));
        let decodes = rust(&changed);
        let counted = refusing.is_some_and(|index| matches!(rules[index].1, PathBytes));
        if counted {
            assert!(!decodes, "{context} {field:?}: Rust accepts too many bytes");
        }
        if decodes || counted {
            used.extend(refusing);
        }
        let mut shown = value.map_or("absent".into(), |value| value.to_string());
        shown.truncate(
            shown
                .char_indices()
                .nth(60)
                .map_or(shown.len(), |(end, _)| end),
        );
        assert_eq!(
            schema(&changed),
            counted || (decodes && refusing.is_none()),
            "{context} {field:?} = {shown}: the API (left) and Rust with its listed rules (right) disagree"
        );
    }
    assert_eq!(used.len(), rules.len(), "{context} lists an unused rule");
}

/// What Rust accepts without an adapter: decoding, the mutation number, path
/// rules and manifest digests.
fn accepts(value: &Value) -> bool {
    fn shared(operation: Operation, value: &Value) -> bool {
        value
            .as_object()
            .into_iter()
            .flatten()
            .all(|(name, field)| {
                let root = name == "cwd" || operation == Operation::FilesList;
                match name.as_str() {
                    "path" | "cwd" => path_parts_for(field.as_str().unwrap(), root, false).is_ok(),
                    "manifest" => digest(field),
                    "process" => shared(operation, field),
                    _ => true,
                }
            })
    }
    let Ok(request) = serde_json::from_value::<Request>(value.clone()) else {
        return false;
    };
    request.validate_arguments().is_ok()
        && request.requires_mutation() == Ok(request.mutation.is_some_and(|id| id > 0))
        && request.mutation != Some(0)
        && shared(request.operation, &request.arguments)
}

fn digest(manifest: &Value) -> bool {
    serde_json::from_value::<Manifest>(manifest.clone())
        .is_ok_and(|manifest| manifest.validate(u64::MAX).is_ok())
}

/// Whether the manifest in a result record, if it has one, is valid.
fn digests(record: &str, value: &Value) -> bool {
    match record {
        "Manifest" => digest(value),
        _ => value.get("manifest").is_none_or(digest),
    }
}

/// The path of every field in a value, apart from the names in `env`.
fn fields(value: &Value, path: &str, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(members) if !path.ends_with("env") => {
            for (name, member) in members {
                let path = join(path, name);
                fields(member, &path, found);
                found.insert(path);
            }
        }
        Value::Array(items) if !items.is_empty() => fields(&items[0], &join(path, "0"), found),
        _ => {}
    }
}

fn names(values: &Value) -> Vec<&str> {
    let values = values.as_array().unwrap().iter();
    values.map(|value| value.as_str().unwrap()).collect()
}

#[test]
fn operations_match_the_api() {
    let api = Api::load();
    let all = Operation::ALL
        .iter()
        .map(|operation| operation.wire_name().unwrap());
    assert_eq!(
        names(&api.named("CapabilityOperation")["enum"]),
        all.collect::<Vec<_>>()
    );
    let calls = calls();
    let declared: BTreeSet<_> = calls.iter().map(|(name, _)| name.clone()).collect();
    let arguments = api.arguments();
    assert_eq!(arguments.keys().cloned().collect::<BTreeSet<_>>(), declared);
    assert_eq!(api.results().into_keys().collect::<BTreeSet<_>>(), declared);

    let schema = api.validator(api.named("CapabilityRequest"));
    let envelopes = ["CapabilityNumberedRequest", "CapabilityUnnumberedRequest"]
        .map(|name| api.validator(api.named(name)));
    for (name, call) in calls {
        let (mut left, mut right) = (BTreeSet::new(), BTreeSet::new());
        api.fields(arguments[&name], "", &mut left);
        fields(&call.arguments, "", &mut right);
        assert_eq!(left, right, "{name} fields");

        let valid = serde_json::to_value(&call).unwrap();
        for (field, value) in [
            ("version", json!(VERSION + 1)),
            ("operation", json!("files.rename")),
            ("unexpected", json!(1)),
            ("mutation", json!(0)),
            ("mutation", json!(-1)),
        ] {
            let mut changed = valid.clone();
            changed[field] = value;
            assert!(
                !schema.is_valid(&changed) && !accepts(&changed),
                "{name} {field}"
            );
        }
        // A call either requires a number or refuses one. Null means absent.
        let numbered = call.requires_mutation().unwrap();
        for (mutation, expected) in [
            (None, !numbered),
            (Some(json!(null)), !numbered),
            (Some(json!(1)), numbered),
            (Some(json!(u64::MAX)), numbered),
        ] {
            let mut changed = valid.clone();
            changed.as_object_mut().unwrap().remove("mutation");
            let shown = format!("{name} mutation {mutation:?}");
            if let Some(mutation) = mutation {
                changed["mutation"] = mutation;
            }
            assert_eq!(schema.is_valid(&changed), expected, "{shown}");
            assert_eq!(accepts(&changed), expected, "{shown}");
            let branches = envelopes.iter().filter(|branch| branch.is_valid(&changed));
            assert_eq!(branches.count(), usize::from(expected), "{shown}");
        }
    }
}

#[test]
fn arguments_match_the_api() {
    let api = Api::load();
    let schema = api.validator(api.named("CapabilityRequest"));
    let calls = calls();
    for (name, _) in ARGUMENT_RULES {
        assert!(calls.iter().any(|(call, _)| call == name), "{name}");
    }
    for (name, call) in calls {
        let request = |arguments: &Value| {
            let mut request = call.clone();
            request.arguments = arguments.clone();
            serde_json::to_value(request).unwrap()
        };
        compare(
            &name,
            &call.arguments,
            rules_for(ARGUMENT_RULES, &name),
            |arguments| schema.is_valid(&request(arguments)),
            |arguments| accepts(&request(arguments)),
        );
    }
}

/// A schema cannot count bytes or know the platform of a target. The server
/// refuses these paths, which both path schemas accept.
/// The schema gives every capability record as a JSON object. Rust used to
/// decode a positional array into the same record; it now refuses one, at
/// the top of the arguments and inside them.
#[test]
fn rust_refuses_positional_records_as_the_schema_does() {
    for (name, call) in calls() {
        let mut positional = call.clone();
        let fields = call.arguments.as_object().unwrap().values().cloned();
        positional.arguments = Value::Array(fields.collect());
        assert_eq!(
            positional.validate_arguments(),
            Err(Error::InvalidRequest),
            "{name}"
        );
    }
    let (_, stat) = calls()
        .into_iter()
        .find(|(_, call)| call.operation == Operation::FilesStat)
        .unwrap();
    let mut positional = stat.clone();
    positional.arguments = json!(["notes.txt"]);
    // The array has the record's exact field order, which serde accepts.
    assert!(serde_json::from_value::<Path>(positional.arguments.clone()).is_ok());
    assert_eq!(positional.args::<Path>().err(), Some(Error::InvalidRequest));
    assert_eq!(stat.args::<Path>().map(drop), Ok(()));

    let (_, upload) = calls()
        .into_iter()
        .find(|(_, call)| {
            call.operation == Operation::FilesUpload && call.arguments["step"] == "begin"
        })
        .unwrap();
    assert_eq!(upload.validate_arguments(), Ok(()));
    let mut nested = upload.clone();
    let manifest = &upload.arguments["manifest"];
    nested.arguments["manifest"] = json!([manifest["bytes"], manifest["sha256"]]);
    assert!(nested.args::<Upload>().is_ok());
    assert_eq!(nested.validate_arguments(), Err(Error::InvalidRequest));
}

#[test]
fn rust_refuses_paths_the_schema_cannot() {
    let api = Api::load();
    let segment = "é".repeat(128);
    assert!(segment.chars().count() <= 255 && segment.len() > MAX_COMPONENT_BYTES);
    for (name, root) in [("CapabilityPath", false), ("CapabilityDirectory", true)] {
        let schema = api.validator(api.named(name));
        assert!(schema.is_valid(&json!(segment)), "{name}");
        for windows in [false, true] {
            let parsed = path_parts_for(&segment, root, windows);
            assert_eq!(parsed, Err(Error::InvalidPath), "{name}");
        }
        // A drive prefix is an ordinary name on Linux and macOS.
        for path in ["C:", "C:/x", "C:\\x", "x:y", "x\\y"] {
            assert!(schema.is_valid(&json!(path)), "{name} {path}");
            assert!(path_parts_for(path, root, false).is_ok(), "{name} {path}");
            let windows = path_parts_for(path, root, true);
            assert_eq!(windows, Err(Error::InvalidPath), "{name} {path}");
        }
    }
}

#[test]
fn results_match_the_api() {
    let api = Api::load();
    let records: Vec<_> = RESULT_RECORDS.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        RESULTS.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        records
    );
    for (name, _) in RESULT_RULES {
        assert!(records.contains(name), "{name}");
    }
    let samples: Map<String, Value> =
        serde_json::from_str(include_str!("../fixtures/results-v1.json")).unwrap();
    for (record, schema) in RESULTS {
        let (sample, schema) = (&samples[*record], api.named(schema));
        // The sample names every Rust field: encoding adds none.
        assert_eq!(
            roundtrip_result_record(record, sample).as_ref(),
            Some(sample)
        );
        let (mut left, mut right) = (BTreeSet::new(), BTreeSet::new());
        api.fields(schema, "", &mut left);
        fields(sample, "", &mut right);
        assert_eq!(left, right, "{record} fields");

        let validator = api.validator(schema);
        compare(
            record,
            sample,
            rules_for(RESULT_RULES, record),
            |value| validator.is_valid(value),
            |value| roundtrip_result_record(record, value).is_some() && digests(record, value),
        );
    }

    // Each operation and transfer step returns the record the API names, with
    // the same bounds.
    let results = api.results();
    for (name, call) in calls() {
        let schema = api.validator(results[&name]);
        let validate = call.success_validator(ContractVersion::V1);
        for (record, sample) in &samples {
            assert_eq!(
                schema.is_valid(sample),
                validate(sample),
                "{name} returning {record}"
            );
            if validate(sample) {
                compare(
                    &format!("{name} returning {record}"),
                    sample,
                    rules_for(RESULT_RULES, record),
                    |value| schema.is_valid(value),
                    |value| validate(value) && digests(record, value),
                );
            }
        }
        let returned = samples.values().filter(|sample| validate(sample));
        assert_eq!(returned.count(), 1, "{name}");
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
    let kinds = known!(FileKind: File, Directory, Other);
    let states = known!(ProcessState: Running, Exited, Cancelled, TimedOut, Failed);
    assert_eq!(names(&errors), ERRORS);
    assert_eq!(names(&kinds), FILE_KINDS);
    assert_eq!(names(&states), PROCESS_STATES);
    assert_eq!(api.named("CapabilityError")["enum"], errors);
    assert_eq!(api.named("FileInfo")["properties"]["kind"]["enum"], kinds);
    assert_eq!(
        api.named("CommandStatus")["properties"]["state"]["enum"],
        states
    );
    let problems = names(&api.named("ErrorCode")["enum"]);
    for error in ERRORS {
        let problem = match *error {
            "not_found" => "capability_not_found",
            other => other,
        };
        assert!(problems.contains(&problem), "{problem}");
    }

    let limits = Limits {
        network: Some(NetworkLimits::default()),
        ..Limits::default()
    };
    let limits = serde_json::to_value(limits).unwrap();
    let schema =
        &api.named("TargetCapabilities")["properties"]["advertisement"]["properties"]["limits"];
    let (mut left, mut right) = (BTreeSet::new(), BTreeSet::new());
    api.fields(schema, "", &mut left);
    fields(&limits, "", &mut right);
    assert_eq!(left, right);
    assert!(api.validator(schema).is_valid(&limits));
    let network = &api.named("NetworkLimits")["properties"];
    for (name, value) in limits["network"].as_object().unwrap() {
        let bound = network[name]
            .get("maximum")
            .or_else(|| network[name].get("const"));
        assert_eq!(bound, Some(value), "{name}");
    }
}
