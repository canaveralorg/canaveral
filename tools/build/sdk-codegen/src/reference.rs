//! `docs/api-reference.md`: every operation of the contract with its SDK
//! entry point, parameters, bodies, responses, error codes and WebSocket
//! subprotocols, and an index from each schema to its SDK type.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde_json::Value;

use crate::methods::{hand_written, request_type, response_type};
use crate::types::{json_schema, ref_name, snake};
use crate::{resolve, GenError, Operation, CONTRACT};

/// Where the reference is written, relative to the repository.
pub const REFERENCE_PATH: &str = "docs/api-reference.md";

/// The entry points of the operations that the SDK builds by hand, because
/// their path is not a plain identifier or they are WebSockets.
fn hand_built(operation_id: &str) -> Option<&'static str> {
    Some(match operation_id {
        "invokeCapability" => {
            "`CanaveralClient::invoke_capability` and `CapabilitySession::invoke`"
        }
        "streamCapabilities" => {
            "`CanaveralClient::capability_session`, then `CapabilitySession::connect`, \
             `display_frames`, `terminal_output`, `command_output`, `network_tunnel` and \
             `network_forward`"
        }
        "watchResources" => "`CanaveralClient::watch_resources` and `watch_once`",
        _ => return None,
    })
}

/// A short description of a schema's shape, as a reader of the wire format
/// needs it.
fn label(schema: &Value, depth: usize) -> String {
    if let Some(name) = ref_name(schema) {
        return format!("`{name}`");
    }
    if depth > 3 {
        return "object".to_owned();
    }
    if let Some(constant) = schema.get("const") {
        return format!("`{constant}`");
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        let values: Vec<String> = values
            .iter()
            .map(|value| match value.as_str() {
                Some(text) => format!("`{text}`"),
                None => format!("`{value}`"),
            })
            .collect();
        return format!("one of {}", values.join(", "));
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(members) = schema.get(key).and_then(Value::as_array) {
            let members: Vec<String> = members
                .iter()
                .map(|member| label(member, depth + 1))
                .collect();
            return members.join(" or ");
        }
    }
    if let Some(members) = schema.get("allOf").and_then(Value::as_array) {
        let named: Vec<String> = members
            .iter()
            .filter(|member| ref_name(member).is_some())
            .map(|member| label(member, depth + 1))
            .collect();
        return if named.is_empty() {
            "object".to_owned()
        } else {
            named.join(" with ")
        };
    }
    let kind = match schema.get("type") {
        Some(Value::String(kind)) => kind.clone(),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" or "),
        _ => return "any JSON".to_owned(),
    };
    let mut text = match kind.as_str() {
        "array" => {
            let items = schema
                .get("items")
                .map_or_else(|| "any JSON".to_owned(), |item| label(item, depth + 1));
            format!("array of {items}")
        }
        _ => kind,
    };
    if let Some(format) = schema.get("format").and_then(Value::as_str) {
        let _ = write!(text, " ({format})");
    }
    let bound = |key| schema.get(key).map(Value::to_string);
    match (bound("minimum"), bound("maximum")) {
        (Some(low), Some(high)) => {
            let _ = write!(text, " {low} to {high}");
        }
        (Some(low), None) => {
            let _ = write!(text, " from {low}");
        }
        (None, Some(high)) => {
            let _ = write!(text, " up to {high}");
        }
        (None, None) => {}
    }
    text
}

/// A table cell is one line and holds no pipe.
fn cell(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', "\\|")
}

fn parameters(out: &mut String, operation: &Operation, place: &str, title: &str) {
    let held: Vec<&Value> = operation
        .parameters
        .iter()
        .filter(|one| one.get("in").and_then(Value::as_str) == Some(place))
        .collect();
    if held.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "\n{title}:\n\n| Name | Type | Required | Notes |\n| --- | --- | --- | --- |"
    );
    for parameter in held {
        let name = parameter.get("name").and_then(Value::as_str).unwrap_or("?");
        let schema = parameter.get("schema").unwrap_or(&Value::Null);
        let mut kind = label(schema, 0);
        let mut notes = Vec::new();
        if schema.get("type").and_then(Value::as_str) == Some("array")
            && parameter.get("explode").and_then(Value::as_bool) == Some(false)
        {
            notes.push("comma separated".to_owned());
        }
        if let Some(default) = schema.get("default") {
            notes.push(format!("default `{default}`"));
        }
        if let Some(description) = parameter.get("description").and_then(Value::as_str) {
            notes.push(cell(description));
        }
        if kind.is_empty() {
            kind = "any JSON".to_owned();
        }
        let required = parameter
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let _ = writeln!(
            out,
            "| `{name}` | {} | {} | {} |",
            cell(&kind),
            if required { "yes" } else { "no" },
            cell(&notes.join("; "))
        );
    }
}

/// The error codes that the schema of a response names.
fn codes(schema: &Value, found: &mut BTreeSet<String>) {
    match schema {
        Value::Object(fields) => {
            if let Some(values) = fields
                .get("properties")
                .and_then(|properties| properties.get("code"))
                .and_then(|code| code.get("enum"))
                .and_then(Value::as_array)
            {
                found.extend(values.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            if let Some(code) = fields
                .get("properties")
                .and_then(|properties| properties.get("code"))
                .and_then(|code| code.get("const"))
                .and_then(Value::as_str)
            {
                found.insert(code.to_owned());
            }
            fields.values().for_each(|value| codes(value, found));
        }
        Value::Array(items) => items.iter().for_each(|value| codes(value, found)),
        _ => {}
    }
}

fn codes_list(codes: impl IntoIterator<Item = String>) -> String {
    let list: Vec<String> = codes.into_iter().map(|code| format!("`{code}`")).collect();
    if list.is_empty() {
        "none named".to_owned()
    } else {
        list.join(", ")
    }
}

fn websocket(out: &mut String, operation: &Operation) {
    let described = &operation.described;
    let schema_name = |schema: Option<&Value>| {
        schema.map_or_else(|| "none".to_owned(), |schema| label(schema, 0))
    };
    if let Some(protocols) = described
        .get("x-websocket-subprotocols")
        .and_then(Value::as_object)
    {
        let _ = writeln!(
            out,
            "\nSubprotocols:\n\n| Subprotocol | First message | Messages to the API | Messages from the API | Problem | Binary |\n| --- | --- | --- | --- | --- | --- |"
        );
        let mut protocols: Vec<_> = protocols.iter().collect();
        protocols.sort_by_key(|(name, _)| name.as_str());
        for (name, shape) in protocols {
            let first = shape.get("firstRequest").or_else(|| shape.get("request"));
            let control = shape.get("control");
            let event = shape.get("event").or_else(|| shape.get("response"));
            let binary = shape
                .get("binary")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let _ = writeln!(
                out,
                "| `{name}` | {} | {} | {} | {} | {} |",
                schema_name(first),
                schema_name(control),
                schema_name(event),
                schema_name(shape.get("problem")),
                if binary { "yes" } else { "no" },
            );
        }
    } else {
        let message = |key| described.get(key);
        let _ = writeln!(
            out,
            "\nMessages: to the API {}, from the API {}.",
            schema_name(message("x-websocket-request")),
            schema_name(message("x-websocket-response").or_else(|| message("x-websocket-message"))),
        );
    }
    if let Some(refusals) = described
        .get("x-websocket-refusals")
        .and_then(Value::as_object)
    {
        let _ = writeln!(
            out,
            "\nClose codes and the error codes that come with them:\n\n| Close code | Error codes |\n| --- | --- |"
        );
        let mut refusals: Vec<_> = refusals.iter().collect();
        refusals.sort_by_key(|(code, _)| code.parse::<u32>().unwrap_or(u32::MAX));
        for (close, named) in refusals {
            let named: Vec<String> = match named {
                Value::String(code) => vec![code.clone()],
                Value::Array(codes) => codes
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                _ => Vec::new(),
            };
            let _ = writeln!(out, "| `{close}` | {} |", codes_list(named));
        }
    }
}

fn operation_section(
    out: &mut String,
    contract: &Value,
    operation: &Operation,
) -> Result<(), GenError> {
    let _ = writeln!(out, "\n### `{}`\n", operation.id);
    if let Some(summary) = operation.described.get("summary").and_then(Value::as_str) {
        let _ = writeln!(out, "{}\n", cell(summary));
    }
    let _ = writeln!(out, "`{} {}`\n", operation.method, operation.path);
    match hand_built(&operation.id) {
        Some(entry) => {
            let _ = writeln!(out, "SDK: {entry}.");
        }
        None if hand_written(contract, operation) => {
            let _ = writeln!(out, "SDK: built by hand.");
        }
        None => {
            let _ = writeln!(out, "SDK: `CanaveralClient::{}`.", snake(&operation.id));
        }
    }
    parameters(out, operation, "path", "Path parameters");
    parameters(out, operation, "query", "Query parameters");
    parameters(out, operation, "header", "Headers");
    if let Some(body) = operation.described.get("requestBody") {
        let required = body
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let shape =
            json_schema(body).map_or_else(|| "no JSON body".to_owned(), |schema| label(schema, 0));
        let ty = if hand_written(contract, operation) {
            String::new()
        } else {
            let ty = request_type(operation).replace("crate::types::", "canaveral_sdk::types::");
            format!(" SDK type: `{ty}`.")
        };
        let _ = writeln!(
            out,
            "\nRequest body ({}): {shape}.{ty}",
            if required { "required" } else { "optional" },
        );
    }
    let mut successes = Vec::new();
    let mut errors: Vec<(String, BTreeSet<String>)> = Vec::new();
    if let Some(responses) = operation
        .described
        .get("responses")
        .and_then(Value::as_object)
    {
        for (status, response) in responses {
            let response = resolve(contract, response)?;
            if status.starts_with('2') {
                let shape = json_schema(response).map_or_else(
                    || {
                        if response.get("content").is_some() {
                            "non-JSON body".to_owned()
                        } else {
                            "no body".to_owned()
                        }
                    },
                    |schema| label(schema, 0),
                );
                successes.push(format!("`{status}`: {shape}"));
            } else {
                let mut found = BTreeSet::new();
                codes(response, &mut found);
                errors.push((status.clone(), found));
            }
        }
    }
    if !successes.is_empty() {
        let _ = writeln!(out, "\nSuccess: {}.", successes.join("; "));
        if !hand_written(contract, operation) {
            let ty = response_type(contract, operation)?
                .replace("crate::types::", "canaveral_sdk::types::");
            let _ = writeln!(out, "\nSDK response type: `{ty}`.");
        }
    }
    if !errors.is_empty() {
        let _ = writeln!(out, "\nErrors:\n\n| Status | Error codes |\n| --- | --- |");
        for (status, found) in errors {
            let _ = writeln!(out, "| `{status}` | {} |", codes_list(found));
        }
    }
    websocket(out, operation);
    Ok(())
}

/// The reference for `contract`.
pub(crate) fn reference(contract: &Value, operations: &[Operation]) -> Result<String, GenError> {
    let mut sorted: Vec<&Operation> = operations.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    let mut out = format!(
        "<!-- Generated by tools/build/sdk-codegen from {CONTRACT}. Do not edit this file.\n     \
         Edit the contract (see api-contract.md), then run:\n       \
         cargo run --locked -p canaveral-sdk-codegen -->\n\n\
         # API reference\n\n\
         Every operation of the API, from [the contract](../{CONTRACT}), with the \
         SDK entry point that calls it (see [the SDK guide](../src/sdk/rust/guide.md)). Operations are sorted \
         by operation ID. Types are in `canaveral_sdk::types`; the schema index at the end \
         names the type of each schema. A request that changes something carries an \
         `Operation-Id` header when the contract lists it, and a versioned one an `If-Match` \
         header with the resource's version.\n\n\
         There are {} operations.\n\n## Operations\n",
        sorted.len()
    );
    for operation in sorted {
        operation_section(&mut out, contract, operation)?;
    }
    out.push_str("\n## Schema index\n\n| Schema | SDK type |\n| --- | --- |\n");
    let schemas = contract
        .pointer("/components/schemas")
        .and_then(Value::as_object);
    let mut names: Vec<&String> = schemas.into_iter().flat_map(|map| map.keys()).collect();
    names.sort();
    for name in names {
        let _ = writeln!(out, "| `{name}` | `canaveral_sdk::types::{name}` |");
    }
    Ok(out)
}
