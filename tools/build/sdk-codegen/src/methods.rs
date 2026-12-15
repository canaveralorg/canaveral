//! The SDK's methods and their query options:
//!
//! - Each area's `operations.rs` holds an `operations!` invocation: one
//!   `CanaveralClient` method per operation, named after its `operationId` in
//!   snake case. Its arguments are the path parameters in template order (as
//!   `Uuid`), then `version` when the operation takes `If-Match`, then the
//!   query options, then the JSON body.
//! - `generated/options.rs` holds the `options!` invocation: one struct per
//!   operation with query parameters, named `<OperationId>Options`. An
//!   operation whose only query parameters are the shared `ListCursor` and
//!   `Limit` takes the shared `ListOptions` instead.
//!
//! Operations that answer over WebSocket, or whose path takes a value other
//! than an ID, are built by hand in the SDK and get no generated method.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::Value;

use crate::types::{json_schema, pascal, ref_name, snake};
use crate::{constant, error, resolve, GenError, Operation, HEADER};

/// The shared pagination parameters, by their references to
/// `components/parameters`.
const PAGE_PARAMETERS: [&str; 2] = [
    "#/components/parameters/ListCursor",
    "#/components/parameters/Limit",
];

/// The options type of every list that takes only a page.
const LIST_OPTIONS: &str = "ListOptions";

/// Whether the SDK builds the operation's requests by hand.
pub fn hand_written(contract: &Value, operation: &Operation) -> bool {
    let websocket = operation
        .described
        .as_object()
        .is_some_and(|fields| fields.keys().any(|key| key.starts_with("x-websocket")));
    websocket
        || operation
            .parameters
            .iter()
            .filter(|one| one.get("in").and_then(Value::as_str) == Some("path"))
            .any(|one| !is_id(contract, one.get("schema").unwrap_or(&Value::Null)))
}

fn is_id(contract: &Value, schema: &Value) -> bool {
    let Ok(schema) = resolve(contract, schema) else {
        return false;
    };
    schema.get("type").and_then(Value::as_str) == Some("string")
        && schema.get("format").and_then(Value::as_str) == Some("uuid")
}

/// The path parameters of a template, in order.
fn path_parameters(path: &str) -> Vec<&str> {
    path.split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
        .collect()
}

/// A query parameter's Rust type.
struct QueryType {
    ty: String,
    /// The type has a `Default`.
    default: bool,
}

/// The query options of an operation.
struct Options {
    name: String,
    doc: Vec<String>,
    fields: Vec<(String, String, Vec<String>, String)>,
    default: bool,
}

#[derive(Default)]
struct Enums {
    /// Inline enums, by type name, with their values.
    inline: Vec<(String, Vec<String>)>,
    /// Every enum type a query parameter uses, generated here or in `types`.
    all: BTreeSet<String>,
}

fn string_values(schema: &Value) -> Option<Vec<String>> {
    schema
        .get("enum")?
        .as_array()?
        .iter()
        .map(|value| value.as_str().map(str::to_owned))
        .collect()
}

fn query_type(
    contract: &Value,
    operation: &Operation,
    name: &str,
    schema: &Value,
    enums: &mut Enums,
) -> Result<QueryType, GenError> {
    let refused = || {
        error(format!(
            "the query parameter {name} of {} has a type the SDK cannot send",
            operation.id
        ))
    };
    if is_id(contract, schema) {
        return Ok(QueryType {
            ty: "Uuid".into(),
            default: true,
        });
    }
    let reference = schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/components/schemas/"));
    let resolved = resolve(contract, schema)?;
    if let Some(values) = string_values(resolved) {
        let ty = match reference {
            Some(component) => format!("crate::types::{component}"),
            None => {
                let ty = format!("{}{}", pascal(&operation.id), pascal(name));
                enums.inline.push((ty.clone(), values));
                ty
            }
        };
        enums.all.insert(ty.clone());
        return Ok(QueryType { ty, default: false });
    }
    let ty = match resolved.get("type").and_then(Value::as_str) {
        Some("string") => "String".to_owned(),
        Some("boolean") => "bool".to_owned(),
        Some("integer") => {
            let small = resolved
                .get("maximum")
                .and_then(Value::as_u64)
                .is_some_and(|maximum| maximum <= u64::from(u16::MAX));
            if small { "u16" } else { "u64" }.to_owned()
        }
        Some("array") => {
            let items = resolved.get("items").ok_or_else(refused)?;
            if !is_id(contract, items) {
                return Err(refused());
            }
            "Vec<Uuid>".to_owned()
        }
        _ => return Err(refused()),
    };
    Ok(QueryType { ty, default: true })
}

/// The query options of `operation`, or `None` when it takes none.
fn options(
    contract: &Value,
    operation: &Operation,
    enums: &mut Enums,
) -> Result<Option<Options>, GenError> {
    let query: Vec<(&Value, &Value)> = operation
        .raw_parameters
        .iter()
        .zip(&operation.parameters)
        .filter(|(_, one)| one.get("in").and_then(Value::as_str) == Some("query"))
        .collect();
    if query.is_empty() {
        return Ok(None);
    }
    let references: Vec<&str> = query
        .iter()
        .filter_map(|(raw, _)| raw.get("$ref").and_then(Value::as_str))
        .collect();
    let paged = query.len() == PAGE_PARAMETERS.len() && references == PAGE_PARAMETERS;
    let method = snake(&operation.id);
    let (name, doc) = if paged {
        (
            LIST_OPTIONS.to_owned(),
            vec!["A page of a list. See [`crate::collect_pages`] to read all of them.".to_owned()],
        )
    } else {
        (
            format!("{}Options", pascal(&operation.id)),
            vec![format!(
                "The query parameters of [`CanaveralClient::{method}`](crate::CanaveralClient::{method})."
            )],
        )
    };
    let mut fields = Vec::new();
    let mut default = true;
    for (_, parameter) in query {
        let wire = parameter
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| error(format!("a query parameter of {} has no name", operation.id)))?;
        let schema = parameter.get("schema").unwrap_or(&Value::Null);
        let ty = query_type(contract, operation, wire, schema, enums)?;
        let required = parameter.get("required").and_then(Value::as_bool) == Some(true);
        let field_type = if required || ty.ty.starts_with("Vec<") {
            default &= ty.default;
            ty.ty
        } else {
            format!("Option<{}>", ty.ty)
        };
        let mut field_doc = Vec::new();
        if let Some(description) = parameter.get("description").and_then(Value::as_str) {
            field_doc.extend(description.lines().map(str::to_owned));
        }
        let resolved = resolve(contract, schema)?;
        if let Some(fallback) = resolved.get("default").or_else(|| schema.get("default")) {
            field_doc.push(format!("The API defaults to `{fallback}`."));
        }
        fields.push((snake(wire), field_type, field_doc, wire.to_owned()));
    }
    Ok(Some(Options {
        name,
        doc,
        fields,
        default,
    }))
}

/// Where an operation's JSON is read or written when no generated type fits.
const UNTYPED: &str = "serde_json::Value";

/// The generated type of an operation's JSON request body, named as
/// `types.rs` names it.
pub(crate) fn request_type(operation: &Operation) -> String {
    match operation.described.get("requestBody").and_then(json_schema) {
        Some(schema) => match ref_name(schema) {
            Some(component) => format!("crate::types::{component}"),
            None => format!("crate::types::{}Request", pascal(&operation.id)),
        },
        None => UNTYPED.to_owned(),
    }
}

/// The type of an operation's successful response body: `()` when no
/// success has a body, the generated type when every success has the same
/// one, and JSON otherwise.
pub(crate) fn response_type(contract: &Value, operation: &Operation) -> Result<String, GenError> {
    let Some(responses) = operation
        .described
        .get("responses")
        .and_then(Value::as_object)
    else {
        return Ok(UNTYPED.to_owned());
    };
    let base = pascal(&operation.id);
    // The same count as the types emitter, which numbers inline bodies when
    // an operation has several.
    let several = responses
        .values()
        .filter(|response| response.get("$ref").is_none())
        .filter_map(json_schema)
        .filter(|schema| ref_name(schema).is_none())
        .count()
        > 1;
    let mut types = BTreeSet::new();
    for (status, response) in responses {
        if !status.starts_with('2') {
            continue;
        }
        let reference = response.get("$ref").is_some();
        let response = resolve(contract, response)?;
        let ty = match json_schema(response) {
            Some(schema) => match ref_name(schema) {
                Some(component) => format!("crate::types::{component}"),
                // Only an operation's own inline bodies have a type.
                None if reference => UNTYPED.to_owned(),
                None if several => format!("crate::types::{base}Response{status}"),
                None => format!("crate::types::{base}Response"),
            },
            None if response.get("content").is_some() => UNTYPED.to_owned(),
            None => "()".to_owned(),
        };
        types.insert(ty);
    }
    Ok(match types.len() {
        1 => types.pop_first().expect("one type"),
        _ => UNTYPED.to_owned(),
    })
}

fn doc_lines(out: &mut String, indent: &str, lines: &[String]) {
    for line in lines {
        if line.is_empty() {
            let _ = writeln!(out, "{indent}///");
        } else {
            let _ = writeln!(out, "{indent}/// {line}");
        }
    }
}

/// Each area's operations and the shared query options.
pub(crate) fn methods(
    contract: &Value,
    operations: &[Operation],
    areas: &BTreeMap<String, String>,
) -> Result<(BTreeMap<String, String>, String), GenError> {
    let mut enums = Enums::default();
    let mut all_options: Vec<Options> = Vec::new();
    let mut groups = BTreeMap::<String, (String, BTreeSet<String>)>::new();
    for operation in operations {
        if hand_written(contract, operation) {
            continue;
        }
        let area = if areas.is_empty() {
            "generated"
        } else {
            areas
                .get(&operation.id)
                .map(String::as_str)
                .ok_or_else(|| error(format!("{} has no source fragment", operation.id)))?
        };
        let (calls, used_options) = groups.entry(area.to_owned()).or_default();
        let summary = operation
            .described
            .get("summary")
            .and_then(Value::as_str)
            .ok_or_else(|| error(format!("{} has no summary", operation.id)))?
            .trim();
        let mut lines: Vec<String> = summary.lines().map(str::to_owned).collect();
        if let Some(last) = lines.last_mut() {
            if !last.ends_with('.') {
                last.push('.');
            }
        }
        lines.push(String::new());
        lines.push(format!(
            "`{}`: `{} {}`",
            operation.id, operation.method, operation.path
        ));
        doc_lines(calls, "    ", &lines);
        let parameters: Vec<String> = path_parameters(&operation.path)
            .into_iter()
            .map(snake)
            .collect();
        let _ = write!(
            calls,
            "    {}: {}\n        ({})",
            snake(&operation.id),
            constant(&operation.id),
            parameters.join(", ")
        );
        if operation.versioned {
            calls.push_str(" if_match [version]");
        }
        if let Some(options) = options(contract, operation, &mut enums)? {
            let argument = if options.name == LIST_OPTIONS {
                "page"
            } else {
                "options"
            };
            let _ = write!(calls, " query [{argument}: {}]", options.name);
            used_options.insert(options.name.clone());
            if !all_options.iter().any(|known| known.name == options.name) {
                all_options.push(options);
            }
        }
        if operation.described.get("requestBody").is_some() {
            let _ = write!(calls, " json [body: {}]", request_type(operation));
        }
        let _ = write!(
            calls,
            "\n        -> {};\n",
            response_type(contract, operation)?
        );
    }

    let operations_rs = groups
        .into_iter()
        .map(|(area, (calls, used_options))| {
            let mut operations_rs = String::from(HEADER);
            operations_rs.push_str(
                "
//! One method per operation of the contract that the SDK does not build by
//! hand. See src/sdk/rust/guide.md.

#![cfg_attr(rustfmt, rustfmt::skip)]
",
            );
            if !used_options.is_empty() {
                let names: Vec<&str> = used_options.iter().map(String::as_str).collect();
                let _ = writeln!(
                    operations_rs,
                    "\nuse crate::generated::options::{{{}}};",
                    names.join(", ")
                );
            }
            let _ = write!(
                operations_rs,
                "\ncrate::operations::operations! {{\n{calls}}}\n"
            );
            (area, operations_rs)
        })
        .collect();

    let mut options_rs = String::from(HEADER);
    options_rs.push_str(
        "
//! The query parameters of the operations that take them. See src/sdk/rust/guide.md.

#![cfg_attr(rustfmt, rustfmt::skip)]
",
    );
    if !enums.inline.is_empty() {
        options_rs.push_str(
            "
use serde::{Deserialize, Serialize};

use crate::generated_support::{string_enum, Fits};
",
        );
    }
    if all_options
        .iter()
        .any(|options| options.fields.iter().any(|field| field.1.contains("Uuid")))
    {
        options_rs.push_str("use uuid::Uuid;\n");
    }
    options_rs.push_str("\ncrate::operations::options! {\n");
    for options in &all_options {
        doc_lines(&mut options_rs, "    ", &options.doc);
        if options.default {
            options_rs.push_str("    #[derive(Default)]\n");
        }
        let _ = writeln!(options_rs, "    {} {{", options.name);
        for (field, ty, doc, wire) in &options.fields {
            doc_lines(&mut options_rs, "        ", doc);
            let _ = writeln!(options_rs, "        {field}: {ty} => {wire:?},");
        }
        options_rs.push_str("    }\n");
    }
    options_rs.push_str("}\n");
    for (name, values) in &enums.inline {
        options_rs.push('\n');
        crate::types::render_enum(&mut options_rs, name, values);
    }
    if !enums.all.is_empty() {
        let names: Vec<&str> = enums.all.iter().map(String::as_str).collect();
        let _ = write!(
            options_rs,
            "\ncrate::operations::query_enums!({});\n",
            names.join(", ")
        );
    }
    Ok((operations_rs, options_rs))
}
