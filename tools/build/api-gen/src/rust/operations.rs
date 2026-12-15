//! The operation emitter: one typed description of every operation of the
//! assembled contract, the typed calls of each operation and, for the
//! `server` feature of `canaveral-api`, one handler trait per operation with
//! its registration.
//!
//! - `operations.rs` holds `OperationId` and the `OPERATIONS` table: method,
//!   path, parameters, body, statuses, authorization, domain binding,
//!   WebSocket keys, capability results and the owner, which is the name of
//!   the fragment that defines the path (`api/<owner>.yaml`, or `root`).
//! - `calls.rs` holds `<Op>Params` (path and query values, decoded with the
//!   strict rules of the wire types), `<Op>Request` (the body component, when
//!   there is a body) and `<Op>Response` (one variant per success status).
//! - `handlers.rs` holds the trait `<Op>`, `register_<op>` and, per owner,
//!   the supertrait `<Owner>Api` and `register_<owner>`. WebSocket
//!   operations get a trait but no registration: the daemon keeps their
//!   upgrade handlers.
//!
//! Every `x-*` key of an operation is either carried into the table or named
//! in [`IGNORED_EXTENSIONS`]; any other extension stops generation with its
//! file and JSON pointer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{json, Map, Value};

use super::{
    component_schemas, pascal, ref_name, rust_string, snake, Emitter, Item, RustError, Ty,
    RUST_HEADER,
};
use crate::{Source, HTTP_METHODS};

/// The extensions the table carries.
pub const CARRIED_EXTENSIONS: [&str; 8] = [
    "x-authorization",
    "x-capability-results",
    "x-domain-binding",
    "x-websocket-message",
    "x-websocket-refusals",
    "x-websocket-request",
    "x-websocket-response",
    "x-websocket-subprotocols",
];

/// Operation extensions the table deliberately leaves out. Name one here,
/// with the reason, before the contract may use it.
pub const IGNORED_EXTENSIONS: [&str; 0] = [];

/// The owner of operations whose path the root document defines.
pub const ROOT_OWNER: &str = "root";

/// The generated files, beside the wire types.
pub const OPERATIONS_FILE: &str = "operations.rs";
pub const CALLS_FILE: &str = "calls.rs";
pub const HANDLERS_FILE: &str = "handlers.rs";

/// The three generated sources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outputs {
    pub operations: String,
    pub calls: String,
    pub handlers: String,
}

/// The owner and source file of every path, from the file that defines it:
/// a fragment `.../<owner>.yaml`, or `.../<owner>/api.yaml`, owns its paths
/// and the root owns the rest. Unreadable sources own nothing; the assembler
/// reports them.
pub fn path_owners(root: &Source, fragments: &[Source]) -> BTreeMap<String, (String, String)> {
    let mut owners = BTreeMap::new();
    for fragment in fragments {
        let Ok(document) = serde_yaml_ng::from_str::<Value>(&fragment.text) else {
            continue;
        };
        let owner = owner_name(&fragment.name);
        for path in document
            .get("paths")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(Map::keys)
        {
            owners.insert(path.clone(), (owner.clone(), fragment.name.clone()));
        }
    }
    if let Ok(document) = serde_yaml_ng::from_str::<Value>(&root.text) {
        for path in document
            .get("paths")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(Map::keys)
        {
            owners
                .entry(path.clone())
                .or_insert_with(|| (ROOT_OWNER.to_owned(), root.name.clone()));
        }
    }
    owners
}

fn owner_name(file: &str) -> String {
    let path = Path::new(file);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(file);
    if stem == "api" {
        if let Some(parent) = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
        {
            return parent.to_owned();
        }
    }
    stem.to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    String,
    Integer,
    Number,
    Boolean,
}

impl Kind {
    fn render(self) -> &'static str {
        match self {
            Kind::String => "ParamKind::String",
            Kind::Integer => "ParamKind::Integer",
            Kind::Number => "ParamKind::Number",
            Kind::Boolean => "ParamKind::Boolean",
        }
    }
}

struct Query {
    name: String,
    schema: String,
    kind: Kind,
    array: bool,
    required: bool,
}

struct Action {
    name: String,
    actors: Vec<String>,
    scope: String,
}

struct WebSocket {
    subprotocols: Vec<String>,
    message: Option<String>,
    request: Option<String>,
    response: Option<String>,
    refusals: Vec<(u16, Vec<String>)>,
}

struct Success {
    status: u16,
    schema: Option<Value>,
}

struct Op {
    id: String,
    method: String,
    path: String,
    owner: String,
    path_params: Vec<String>,
    query: Vec<Query>,
    /// Every path and query parameter, as (name, schema, required).
    params: Vec<(String, Value, bool)>,
    request_body: Option<String>,
    body_required: bool,
    success: Vec<Success>,
    problems: Vec<u16>,
    versioned: bool,
    takes_operation_id: bool,
    actions: Vec<Action>,
    binding: Option<String>,
    websocket: Option<WebSocket>,
    /// (capability, step, schema)
    capability_results: Vec<(String, Option<String>, String)>,
}

impl Op {
    fn ty(&self) -> String {
        pascal(&self.id)
    }

    fn method_ident(&self) -> String {
        snake(&self.id)
    }
}

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Follows local `$ref`s to the value they name.
fn resolve<'a>(document: &'a Value, mut value: &'a Value) -> &'a Value {
    for _ in 0..32 {
        let Some(target) = value.get("$ref").and_then(Value::as_str) else {
            break;
        };
        match target
            .strip_prefix('#')
            .and_then(|pointer| document.pointer(pointer))
        {
            Some(next) => value = next,
            None => break,
        }
    }
    value
}

struct Reader<'a> {
    document: &'a Value,
    owners: &'a BTreeMap<String, (String, String)>,
    errors: Vec<String>,
}

impl Reader<'_> {
    fn fail(&mut self, path: &str, pointer: &str, detail: impl std::fmt::Display) {
        let source = self
            .owners
            .get(path)
            .map_or("the assembled contract", |(_, source)| source.as_str());
        self.errors.push(format!("{source}#{pointer}: {detail}"));
    }

    fn operations(&mut self) -> Vec<Op> {
        let mut ops = Vec::new();
        let Some(paths) = self.document.get("paths").and_then(Value::as_object) else {
            return ops;
        };
        for (path, item) in paths {
            let shared = item.get("parameters").and_then(Value::as_array);
            for method in HTTP_METHODS {
                let Some(operation) = item.get(method).and_then(Value::as_object) else {
                    continue;
                };
                let pointer = format!("/paths/{}/{method}", escape(path));
                if let Some(op) = self.operation(path, method, operation, shared, &pointer) {
                    ops.push(op);
                }
            }
        }
        ops.sort_by(|a, b| (&a.path, &a.method).cmp(&(&b.path, &b.method)));
        ops
    }

    fn operation(
        &mut self,
        path: &str,
        method: &str,
        operation: &Map<String, Value>,
        shared: Option<&Vec<Value>>,
        pointer: &str,
    ) -> Option<Op> {
        for key in operation.keys().filter(|key| key.starts_with("x-")) {
            if !CARRIED_EXTENSIONS.contains(&key.as_str())
                && !IGNORED_EXTENSIONS.contains(&key.as_str())
            {
                self.fail(
                    path,
                    &format!("{pointer}/{}", escape(key)),
                    format!(
                        "the operation extension {key} is neither carried into the operation \
                         table nor ignored; add it to canaveral-api-gen's operation emitter"
                    ),
                );
            }
        }
        let Some(id) = operation.get("operationId").and_then(Value::as_str) else {
            self.fail(path, pointer, "the operation has no operationId");
            return None;
        };
        let owner = self
            .owners
            .get(path)
            .map_or_else(|| ROOT_OWNER.to_owned(), |(owner, _)| owner.clone());
        let mut op = Op {
            id: id.to_owned(),
            method: method.to_owned(),
            path: path.to_owned(),
            owner,
            path_params: Vec::new(),
            query: Vec::new(),
            params: Vec::new(),
            request_body: None,
            body_required: false,
            success: Vec::new(),
            problems: Vec::new(),
            versioned: false,
            takes_operation_id: false,
            actions: Vec::new(),
            binding: None,
            websocket: None,
            capability_results: Vec::new(),
        };
        self.parameters(&mut op, operation, shared, pointer);
        self.body(&mut op, operation, pointer);
        self.responses(&mut op, operation, pointer);
        self.extensions(&mut op, operation, pointer);
        Some(op)
    }

    fn parameters(
        &mut self,
        op: &mut Op,
        operation: &Map<String, Value>,
        shared: Option<&Vec<Value>>,
        pointer: &str,
    ) {
        // Operation parameters override path-item parameters of the same
        // name and location.
        let mut merged: Vec<(String, String, Value)> = Vec::new();
        let own = operation.get("parameters").and_then(Value::as_array);
        for list in [shared, own].into_iter().flatten() {
            for parameter in list {
                let parameter = resolve(self.document, parameter);
                let location = parameter.get("in").and_then(Value::as_str).unwrap_or("");
                let name = parameter.get("name").and_then(Value::as_str).unwrap_or("");
                merged.retain(|(l, n, _)| !(l == location && n == name));
                merged.push((location.to_owned(), name.to_owned(), parameter.clone()));
            }
        }
        let mut seen = BTreeSet::new();
        for (location, name, parameter) in merged {
            let schema = parameter.get("schema").cloned().unwrap_or(json!({}));
            let required = parameter.get("required").and_then(Value::as_bool) == Some(true);
            match location.as_str() {
                "path" | "query" => {
                    if !seen.insert(name.clone()) {
                        self.fail(
                            &op.path,
                            &format!("{pointer}/parameters"),
                            format!("two parameters are named {name}"),
                        );
                        continue;
                    }
                    if location == "path" {
                        op.path_params.push(name.clone());
                        op.params.push((name, schema, true));
                    } else {
                        let (kind, array) = self.kind(&schema);
                        op.query.push(Query {
                            name: name.clone(),
                            schema: schema_label(&schema),
                            kind,
                            array,
                            required,
                        });
                        op.params.push((name, schema, required));
                    }
                }
                "header" => match name.as_str() {
                    "If-Match" => op.versioned = true,
                    "Operation-Id" => op.takes_operation_id = true,
                    _ => {}
                },
                _ => {}
            }
        }
    }

    /// How a query value is written: its scalar kind, and whether it is a
    /// comma-separated array of that kind.
    fn kind(&self, schema: &Value) -> (Kind, bool) {
        let schema = resolve(self.document, schema);
        if schema.get("type").and_then(Value::as_str) == Some("array") {
            let items = schema.get("items").cloned().unwrap_or(json!({}));
            return (self.kind(&items).0, true);
        }
        let kind = match schema.get("type").and_then(Value::as_str) {
            Some("integer") => Kind::Integer,
            Some("number") => Kind::Number,
            Some("boolean") => Kind::Boolean,
            _ => Kind::String,
        };
        (kind, false)
    }

    fn body(&mut self, op: &mut Op, operation: &Map<String, Value>, pointer: &str) {
        let Some(body) = operation.get("requestBody") else {
            return;
        };
        let body = resolve(self.document, body);
        op.body_required = body.get("required").and_then(Value::as_bool) == Some(true);
        let schema = body.pointer("/content/application~1json/schema");
        match schema.and_then(ref_name) {
            Some(name) => op.request_body = Some(name.to_owned()),
            None => self.fail(
                &op.path,
                &format!("{pointer}/requestBody"),
                "a request body must be an application/json $ref to a component schema",
            ),
        }
    }

    fn responses(&mut self, op: &mut Op, operation: &Map<String, Value>, pointer: &str) {
        let Some(responses) = operation.get("responses").and_then(Value::as_object) else {
            return;
        };
        for (status, response) in responses {
            let Ok(code) = status.parse::<u16>() else {
                self.fail(
                    &op.path,
                    &format!("{pointer}/responses/{}", escape(status)),
                    "a response status must be a number",
                );
                continue;
            };
            if code >= 400 {
                op.problems.push(code);
                continue;
            }
            let response = resolve(self.document, response);
            let schema = response
                .get("content")
                .and_then(Value::as_object)
                .and_then(|content| content.get("application/json").or(content.values().next()))
                .map(|media| media.get("schema").cloned().unwrap_or(json!({})));
            op.success.push(Success {
                status: code,
                schema,
            });
        }
        op.success.sort_by_key(|success| success.status);
        op.problems.sort_unstable();
    }

    fn extensions(&mut self, op: &mut Op, operation: &Map<String, Value>, pointer: &str) {
        let at = |key: &str| format!("{pointer}/{key}");
        if let Some(value) = operation.get("x-authorization") {
            match value.as_array() {
                Some(actions) => {
                    for action in actions {
                        let name = action.get("action").and_then(Value::as_str);
                        let scope = action.get("scope").and_then(Value::as_str);
                        let actors = action.get("actors").and_then(Value::as_array);
                        match (name, scope, actors) {
                            (Some(name), Some(scope), Some(actors)) => op.actions.push(Action {
                                name: name.to_owned(),
                                actors: actors
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_owned)
                                    .collect(),
                                scope: scope.to_owned(),
                            }),
                            _ => self.fail(
                                &op.path,
                                &at("x-authorization"),
                                "every action needs action, actors and scope",
                            ),
                        }
                    }
                }
                None => self.fail(&op.path, &at("x-authorization"), "expected a list"),
            }
        }
        if let Some(value) = operation.get("x-domain-binding") {
            match value.as_str() {
                Some(binding) => op.binding = Some(binding.to_owned()),
                None => self.fail(&op.path, &at("x-domain-binding"), "expected a string"),
            }
        }
        if let Some(value) = operation.get("x-capability-results") {
            match value.as_object() {
                Some(results) => {
                    for (capability, schema) in results {
                        let here = format!("{}/{}", at("x-capability-results"), escape(capability));
                        if let Some(name) = ref_name(schema) {
                            op.capability_results
                                .push((capability.clone(), None, name.to_owned()));
                            continue;
                        }
                        // A capability of several steps names one result per step.
                        let Some(steps) = schema.get("steps").and_then(Value::as_object) else {
                            self.fail(
                                &op.path,
                                &here,
                                "expected a $ref to a component schema, or steps of them",
                            );
                            continue;
                        };
                        for (step, schema) in steps {
                            match ref_name(schema) {
                                Some(name) => op.capability_results.push((
                                    capability.clone(),
                                    Some(step.clone()),
                                    name.to_owned(),
                                )),
                                None => self.fail(
                                    &op.path,
                                    &format!("{here}/steps/{}", escape(step)),
                                    "expected a $ref to a component schema",
                                ),
                            }
                        }
                    }
                }
                None => self.fail(&op.path, &at("x-capability-results"), "expected a mapping"),
            }
        }
        let websocket = [
            "x-websocket-message",
            "x-websocket-refusals",
            "x-websocket-request",
            "x-websocket-response",
            "x-websocket-subprotocols",
        ]
        .iter()
        .any(|key| operation.contains_key(*key));
        if !websocket {
            return;
        }
        let schema = |key: &str| operation.get(key).and_then(ref_name).map(str::to_owned);
        let mut socket = WebSocket {
            subprotocols: operation
                .get("x-websocket-subprotocols")
                .and_then(Value::as_object)
                .map(|map| map.keys().cloned().collect())
                .unwrap_or_default(),
            message: schema("x-websocket-message"),
            request: schema("x-websocket-request"),
            response: schema("x-websocket-response"),
            refusals: Vec::new(),
        };
        for key in [
            "x-websocket-message",
            "x-websocket-request",
            "x-websocket-response",
        ] {
            if operation.contains_key(key) && schema(key).is_none() {
                self.fail(&op.path, &at(key), "expected a $ref to a component schema");
            }
        }
        if let Some(refusals) = operation.get("x-websocket-refusals") {
            let Some(refusals) = refusals.as_object() else {
                self.fail(&op.path, &at("x-websocket-refusals"), "expected a mapping");
                return;
            };
            for (close, codes) in refusals {
                let codes: Option<Vec<String>> = match codes {
                    Value::String(code) => Some(vec![code.clone()]),
                    Value::Array(codes) => codes
                        .iter()
                        .map(|code| code.as_str().map(str::to_owned))
                        .collect(),
                    _ => None,
                };
                match (close.parse::<u16>(), codes) {
                    (Ok(close), Some(codes)) => socket.refusals.push((close, codes)),
                    _ => self.fail(
                        &op.path,
                        &format!("{}/{}", at("x-websocket-refusals"), escape(close)),
                        "expected a close code with an error code or a list of them",
                    ),
                }
            }
            socket.refusals.sort();
        }
        op.websocket = Some(socket);
    }
}

/// The schema name of a parameter: its component, or its JSON type.
fn schema_label(schema: &Value) -> String {
    if let Some(name) = ref_name(schema) {
        return name.to_owned();
    }
    match schema.get("type").and_then(Value::as_str) {
        Some(kind) => kind.to_owned(),
        None if schema.get("enum").is_some() => "string".to_owned(),
        None => "any".to_owned(),
    }
}

fn status_variant(status: u16) -> String {
    match status {
        101 => "SwitchingProtocols".into(),
        200 => "Ok".into(),
        201 => "Created".into(),
        202 => "Accepted".into(),
        204 => "NoContent".into(),
        other => format!("Status{other}"),
    }
}

fn method_variant(method: &str) -> String {
    pascal(method)
}

fn strings(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|value| rust_string(value)).collect();
    format!("&[{}]", items.join(", "))
}

fn option(value: Option<&String>) -> String {
    value.map_or_else(
        || "None".to_owned(),
        |value| format!("Some({})", rust_string(value)),
    )
}

/// The prelude of a generated source.
fn prelude(extra: &str) -> String {
    format!("{RUST_HEADER}\n#![cfg_attr(rustfmt, rustfmt::skip)]\n#![allow(clippy::all)]\n{extra}")
}

/// The operation table, typed calls and handlers for `document`. `owners`
/// maps each path to its owner and source file (see [`path_owners`]).
pub fn emit(
    document: &Value,
    owners: &BTreeMap<String, (String, String)>,
) -> Result<Outputs, RustError> {
    let mut reader = Reader {
        document,
        owners,
        errors: Vec::new(),
    };
    let ops = reader.operations();
    let mut errors = reader.errors;
    let mut ids = BTreeSet::new();
    for op in &ops {
        if !ids.insert(op.ty()) {
            errors.push(format!(
                "two operations are named {} in Rust; rename one operationId",
                op.ty()
            ));
        }
    }
    let empty = Map::new();
    let mut emitter = Emitter::with_components(component_schemas(document, &empty));
    let components: BTreeSet<String> = emitter.items.keys().cloned().collect();
    let calls = calls(&mut emitter, &ops, &components);
    emitter.errors.append(&mut errors);
    emitter.finish()?;
    Ok(Outputs {
        operations: operations(&ops),
        calls,
        handlers: handlers(&ops),
    })
}

fn operations(ops: &[Op]) -> String {
    let mut out = prelude(
        "\n//! The operations of the contract: one `OperationId` per operationId and\n//! one `Operation` per method and path. See `crate::operation`.\n\nuse crate::operation::{Action, CapabilityResult, Method, Operation, ParamKind, QueryParam, Refusal, UnknownOperation, WebSocket};\n",
    );
    let mut sorted: Vec<&Op> = ops.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    out.push_str("\n/// One variant per operationId, in operationId order.\n#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]\npub enum OperationId {\n");
    for op in &sorted {
        let _ = writeln!(out, "    {},", op.ty());
    }
    out.push_str("}\n\nimpl OperationId {\n    /// Every operation, sorted by operationId.\n    pub const ALL: &'static [Self] = &[\n");
    for op in &sorted {
        let _ = writeln!(out, "        Self::{},", op.ty());
    }
    out.push_str("    ];\n\n    /// The operationId.\n    pub fn as_str(self) -> &'static str {\n        match self {\n");
    for op in &sorted {
        let _ = writeln!(
            out,
            "            Self::{} => {},",
            op.ty(),
            rust_string(&op.id)
        );
    }
    out.push_str("        }\n    }\n}\n\nimpl std::str::FromStr for OperationId {\n    type Err = UnknownOperation;\n\n    fn from_str(text: &str) -> Result<Self, Self::Err> {\n        match text {\n");
    for op in &sorted {
        let _ = writeln!(
            out,
            "            {} => Ok(Self::{}),",
            rust_string(&op.id),
            op.ty()
        );
    }
    out.push_str("            other => Err(UnknownOperation(other.to_owned())),\n        }\n    }\n}\n\n/// Every operation, sorted by path and then method.\npub static OPERATIONS: &[Operation] = &[\n");
    for op in ops {
        let _ = writeln!(out, "    Operation {{");
        let _ = writeln!(out, "        id: OperationId::{},", op.ty());
        let _ = writeln!(
            out,
            "        method: Method::{},",
            method_variant(&op.method)
        );
        let _ = writeln!(out, "        path: {},", rust_string(&op.path));
        let _ = writeln!(out, "        owner: {},", rust_string(&op.owner));
        let _ = writeln!(out, "        path_params: {},", strings(&op.path_params));
        let query: Vec<String> = op
            .query
            .iter()
            .map(|query| {
                let kind = if query.array {
                    format!("ParamKind::Array(&{})", query.kind.render())
                } else {
                    query.kind.render().to_owned()
                };
                format!(
                    "QueryParam {{ name: {}, schema: {}, kind: {kind}, required: {} }}",
                    rust_string(&query.name),
                    rust_string(&query.schema),
                    query.required
                )
            })
            .collect();
        let _ = writeln!(out, "        query: &[{}],", query.join(", "));
        let _ = writeln!(
            out,
            "        request_body: {},",
            option(op.request_body.as_ref())
        );
        let success: Vec<String> = op.success.iter().map(|s| s.status.to_string()).collect();
        let _ = writeln!(out, "        success: &[{}],", success.join(", "));
        let problems: Vec<String> = op.problems.iter().map(u16::to_string).collect();
        let _ = writeln!(out, "        problems: &[{}],", problems.join(", "));
        let _ = writeln!(out, "        versioned: {},", op.versioned);
        let _ = writeln!(
            out,
            "        takes_operation_id: {},",
            op.takes_operation_id
        );
        let actions: Vec<String> = op
            .actions
            .iter()
            .map(|action| {
                format!(
                    "Action {{ name: {}, actors: {}, scope: {} }}",
                    rust_string(&action.name),
                    strings(&action.actors),
                    rust_string(&action.scope)
                )
            })
            .collect();
        let _ = writeln!(out, "        actions: &[{}],", actions.join(", "));
        let _ = writeln!(out, "        binding: {},", option(op.binding.as_ref()));
        match &op.websocket {
            None => out.push_str("        websocket: None,\n"),
            Some(socket) => {
                let refusals: Vec<String> = socket
                    .refusals
                    .iter()
                    .map(|(close, codes)| {
                        format!(
                            "Refusal {{ close_code: {close}, codes: {} }}",
                            strings(codes)
                        )
                    })
                    .collect();
                let _ = writeln!(
                    out,
                    "        websocket: Some(WebSocket {{ subprotocols: {}, message: {}, request: {}, response: {}, refusals: &[{}] }}),",
                    strings(&socket.subprotocols),
                    option(socket.message.as_ref()),
                    option(socket.request.as_ref()),
                    option(socket.response.as_ref()),
                    refusals.join(", ")
                );
            }
        }
        let results: Vec<String> = op
            .capability_results
            .iter()
            .map(|(capability, step, schema)| {
                format!(
                    "CapabilityResult {{ capability: {}, step: {}, schema: {} }}",
                    rust_string(capability),
                    option(step.as_ref()),
                    rust_string(schema)
                )
            })
            .collect();
        let _ = writeln!(
            out,
            "        capability_results: &[{}],",
            results.join(", ")
        );
        let _ = writeln!(out, "    }},");
    }
    out.push_str("];\n\n/// The operation `id` names.\npub fn operation(id: OperationId) -> &'static Operation {\n    match id {\n");
    for (index, op) in ops.iter().enumerate() {
        let _ = writeln!(
            out,
            "        OperationId::{} => &OPERATIONS[{index}],",
            op.ty()
        );
    }
    out.push_str("    }\n}\n");
    out
}

/// The typed calls. Declares `<Op>Params` and the inline response bodies on
/// `emitter`, then renders what the components did not already declare.
fn calls(emitter: &mut Emitter, ops: &[Op], components: &BTreeSet<String>) -> String {
    let mut responses = String::new();
    for op in ops {
        let ty = op.ty();
        let mut properties = Map::new();
        let mut required = Vec::new();
        for (name, schema, needed) in &op.params {
            properties.insert(name.clone(), schema.clone());
            if *needed {
                required.push(Value::String(name.clone()));
            }
        }
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": properties,
            "required": required,
        });
        emitter.named(&format!("{ty}Params"), &schema, false);
        if let Some(body) = &op.request_body {
            let name = format!("{ty}Request");
            if emitter.claim(&name) {
                emitter
                    .items
                    .insert(name.clone(), Item::Alias(name, Ty::Named(body.clone())));
            }
        }
        let name = format!("{ty}Response");
        if !emitter.claim(&name) {
            continue;
        }
        let mut variants = Vec::new();
        for success in &op.success {
            let variant = status_variant(success.status);
            let payload = success.schema.as_ref().map(|schema| {
                emitter
                    .named(&format!("{ty}{variant}Body"), schema, false)
                    .render()
            });
            variants.push((variant, success.status, payload));
        }
        render_response(&mut responses, op, &name, &variants);
        // A placeholder keeps the name claimed; it is not rendered.
        emitter
            .items
            .insert(name.clone(), Item::Alias(name, Ty::Unit));
    }
    let mut out = prelude(
        "\n//! The typed calls of each operation: `<Op>Params`, `<Op>Request` and\n//! `<Op>Response`. See `crate::operation`.\n\n#![allow(unused_imports)]\n\nuse std::collections::BTreeMap;\n\nuse serde::{Deserialize, Serialize};\n\nuse crate::validate::{self, Check, Invalid, Num, Validate};\nuse super::types::*;\n",
    );
    let placeholders: BTreeSet<String> = ops
        .iter()
        .map(|op| format!("{}Response", op.ty()))
        .collect();
    emitter.render_items(&mut out, |name| {
        !components.contains(name) && !placeholders.contains(name)
    });
    out.push_str(&responses);
    out
}

fn render_response(
    out: &mut String,
    op: &Op,
    name: &str,
    variants: &[(String, u16, Option<String>)],
) {
    let _ = writeln!(
        out,
        "\n/// The successes of `{}`, one variant per status.\n#[derive(Clone, Debug, PartialEq)]\npub enum {name} {{",
        op.id
    );
    for (variant, status, payload) in variants {
        match payload {
            Some(payload) => {
                let _ = writeln!(out, "    /// {status}\n    {variant}({payload}),");
            }
            None => {
                let _ = writeln!(out, "    /// {status}\n    {variant},");
            }
        }
    }
    let _ = writeln!(
        out,
        "}}\n\nimpl {name} {{\n    /// The HTTP status.\n    pub fn status(&self) -> u16 {{\n        match self {{"
    );
    if variants.is_empty() {
        out.push_str("            _ => unreachable!(),\n");
    }
    for (variant, status, payload) in variants {
        let pattern = if payload.is_some() { "(_)" } else { "" };
        let _ = writeln!(out, "            Self::{variant}{pattern} => {status},");
    }
    let _ = writeln!(
        out,
        "        }}\n    }}\n\n    /// The JSON body, or `None` for a status without one.\n    pub fn to_json(&self) -> Result<Option<Vec<u8>>, serde_json::Error> {{\n        match self {{"
    );
    if variants.is_empty() {
        out.push_str("            _ => unreachable!(),\n");
    }
    for (variant, _, payload) in variants {
        if payload.is_some() {
            let _ = writeln!(
                out,
                "            Self::{variant}(body) => serde_json::to_vec(body).map(Some),"
            );
        } else {
            let _ = writeln!(out, "            Self::{variant} => Ok(None),");
        }
    }
    let _ = writeln!(out, "        }}\n    }}\n}}");
}

fn handlers(ops: &[Op]) -> String {
    let mut out = prelude(
        "\n//! One handler trait per operation, its registration and one handler\n//! group per owner. See `crate::server`.\n\n#![allow(unused_imports, unused_variables)]\n\nuse std::future::Future;\nuse std::sync::Arc;\n\nuse super::calls::*;\nuse super::operations::{operation, OperationId};\nuse crate::server::{self, BoxedCall, BoxedFuture, Context, RawRequest, Registrar};\nuse crate::Problem;\n",
    );
    let mut sorted: Vec<&Op> = ops.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    for op in &sorted {
        let ty = op.ty();
        let method = op.method_ident();
        let body = op.request_body.as_ref().map(|_| {
            if op.body_required {
                format!("{ty}Request")
            } else {
                format!("Option<{ty}Request>")
            }
        });
        let body_argument = body
            .as_ref()
            .map_or_else(String::new, |body| format!(", body: {body}"));
        let _ = writeln!(
            out,
            "\n/// `{}`: {} {}.\npub trait {ty}: Send + Sync {{\n    fn {method}(&self, cx: &Context, params: {ty}Params{body_argument}) -> impl Future<Output = Result<{ty}Response, Problem>> + Send;\n}}",
            op.id,
            op.method.to_uppercase(),
            op.path
        );
        if op.websocket.is_some() {
            let _ = writeln!(
                out,
                "\n// `{}` upgrades to a WebSocket: the daemon keeps its upgrade handler,\n// so it has no register helper.",
                op.id
            );
            continue;
        }
        let decode_body = match &body {
            None => "",
            Some(_) if op.body_required => {
                "\n            let body = match server::body(&request) {\n                Ok(body) => body,\n                Err(problem) => return server::problem(problem),\n            };"
            }
            Some(_) => {
                "\n            let body = match server::optional_body(&request) {\n                Ok(body) => body,\n                Err(problem) => return server::problem(problem),\n            };"
            }
        };
        let pass_body = if body.is_some() { ", body" } else { "" };
        let _ = writeln!(
            out,
            "\n/// Registers `handler` for `{id}`: decodes and validates its parameters{and_body}, calls it and encodes the result.\npub fn register_{method}<R: Registrar + ?Sized>(registrar: &mut R, handler: Arc<impl {ty} + 'static>) {{\n    let call: BoxedCall = Arc::new(move |cx: Context, request: RawRequest| -> BoxedFuture {{\n        let handler = Arc::clone(&handler);\n        Box::pin(async move {{\n            let params = match server::params(cx.operation, &request) {{\n                Ok(params) => params,\n                Err(problem) => return server::problem(problem),\n            }};{decode_body}\n            match handler.{method}(&cx, params{pass_body}).await {{\n                Ok(response) => server::success(response.status(), response.to_json()),\n                Err(problem) => server::problem(problem),\n            }}\n        }})\n    }});\n    registrar.add(operation(OperationId::{ty}), call);\n}}",
            id = op.id,
            and_body = if body.is_some() { " and body" } else { "" },
        );
    }
    let mut groups: BTreeMap<&str, Vec<&Op>> = BTreeMap::new();
    for op in &sorted {
        groups.entry(op.owner.as_str()).or_default().push(op);
    }
    for (owner, members) in groups {
        let group = format!("{}Api", pascal(owner));
        let registered: Vec<&&Op> = members.iter().filter(|op| op.websocket.is_none()).collect();
        let bounds: Vec<String> = registered.iter().map(|op| op.ty()).collect();
        let bounds = if bounds.is_empty() {
            String::new()
        } else {
            format!(": {}", bounds.join(" + "))
        };
        let blanket = if registered.is_empty() {
            "impl<T: ?Sized> ".to_owned()
        } else {
            format!(
                "impl<T: ?Sized + {}> ",
                registered
                    .iter()
                    .map(|op| op.ty())
                    .collect::<Vec<_>>()
                    .join(" + ")
            )
        };
        let sockets: Vec<String> = members
            .iter()
            .filter(|op| op.websocket.is_some())
            .map(|op| format!("`{}`", op.ty()))
            .collect();
        let sockets = if sockets.is_empty() {
            String::new()
        } else {
            format!(
                "\n///\n/// Its WebSocket operations ({}) are implemented and registered by\n/// the daemon on their own.",
                sockets.join(", ")
            )
        };
        let _ = writeln!(
            out,
            "\n/// Every `{owner}` operation the API registers: implement each trait and\n/// pass the handler to [`register_{owner_fn}`].{sockets}\npub trait {group}{bounds} {{}}\n\n{blanket}{group} for T {{}}\n\n/// Registers every `{owner}` operation of `handler`.\npub fn register_{owner_fn}<R: Registrar + ?Sized, H: {group} + 'static>(registrar: &mut R, handler: Arc<H>) {{",
            owner_fn = snake(owner),
        );
        for op in registered {
            let _ = writeln!(
                out,
                "    register_{}(registrar, Arc::clone(&handler));",
                op.method_ident()
            );
        }
        out.push_str("}\n");
    }
    out
}
