//! The types emitter: one client wire type per component schema of the
//! contract, and one per inline request or response body, written to
//! `src/sdk/rust/src/generated/types.rs`.
//!
//! - A component keeps its name. An inline request or response body is named
//!   `<Pascal(operationId)>Request` or `<Pascal(operationId)>Response` (with
//!   the status code appended when an operation has several inline
//!   responses), and a nested inline object `<Parent><PascalProperty>`.
//! - An object becomes a struct with a serde rename on every field. The client
//!   tolerates unknown fields whatever `additionalProperties` says; with
//!   `additionalProperties: true` it keeps them in `extra`.
//! - An optional field is an `Option`. An optional, nullable field is an
//!   `Option<Option<_>>`, so absent and `null` both round-trip.
//! - A string enum becomes an enum with an `Unknown(String)` fallback. The
//!   component `ErrorCode` is the SDK's own `ErrorCode`.
//! - A `oneOf` or `anyOf` becomes an enum of its variants. Decoding picks the
//!   first variant that decodes, fits (its constants match and it holds no
//!   unknown enum value) and encodes back to the same JSON; failing that the
//!   first that decodes and fits; failing that the first that decodes.
//!   `allOf` merges its parts into one object. A `discriminator` is refused,
//!   since the contract uses none yet.
//! - `format: uuid` becomes `Uuid`, an integer with a minimum of zero or more
//!   `u64` and any other integer `i64`, a number `f64`, and a schema without
//!   a type `serde_json::Value`. Other constraints are the server's to check.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::{error, GenError, Operation, HEADER};

#[derive(Clone, Debug, PartialEq)]
enum Ty {
    Named(String),
    String,
    Uuid,
    U64,
    I64,
    F64,
    Bool,
    /// Only null.
    Unit,
    Value,
    Option(Box<Ty>),
    Vec(Box<Ty>),
    Map(Box<Ty>),
}

impl Ty {
    fn render(&self) -> String {
        match self {
            Ty::Named(name) => name.clone(),
            Ty::String => "String".into(),
            Ty::Uuid => "uuid::Uuid".into(),
            Ty::U64 => "u64".into(),
            Ty::I64 => "i64".into(),
            Ty::F64 => "f64".into(),
            Ty::Bool => "bool".into(),
            Ty::Unit => "()".into(),
            Ty::Value => "serde_json::Value".into(),
            Ty::Option(inner) => format!("Option<{}>", inner.render()),
            Ty::Vec(inner) => format!("Vec<{}>", inner.render()),
            Ty::Map(inner) => format!("std::collections::BTreeMap<String, {}>", inner.render()),
        }
    }
}

struct Field {
    wire: String,
    ident: String,
    ty: Ty,
    optional: bool,
    /// Optional and nullable: absent and null are different values.
    absent_or_null: bool,
    /// The value the contract fixes, as JSON.
    constant: Option<Value>,
}

enum Item {
    Alias(Ty),
    /// A type the SDK already has, under the same name.
    Reexport(&'static str),
    Enum(Vec<String>),
    Struct {
        fields: Vec<Field>,
        extra: bool,
    },
    Union(Vec<(String, Ty)>),
}

struct Emitter<'a> {
    schemas: &'a Map<String, Value>,
    items: BTreeMap<String, Item>,
    nullable: BTreeSet<String>,
    errors: Vec<String>,
}

/// The Rust source of every wire type of `contract`.
pub(crate) fn types(contract: &Value, operations: &[Operation]) -> Result<String, GenError> {
    let empty = Map::new();
    let schemas = contract
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut emitter = Emitter {
        schemas,
        items: BTreeMap::new(),
        nullable: BTreeSet::new(),
        errors: Vec::new(),
    };
    find_discriminators(contract, "", &mut emitter.errors);
    for (name, schema) in schemas {
        if nullable_inner(schema).is_some() {
            emitter.nullable.insert(name.clone());
        }
    }
    for (name, schema) in schemas {
        emitter.component(name, schema);
    }
    for operation in operations {
        emitter.operation(operation);
    }
    if !emitter.errors.is_empty() {
        emitter.errors.sort();
        emitter.errors.dedup();
        return Err(error(emitter.errors.join("\n")));
    }
    Ok(emitter.render())
}

fn find_discriminators(value: &Value, at: &str, errors: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if map.contains_key("discriminator") {
                errors.push(format!(
                    "{at}: the types emitter does not support a discriminator yet"
                ));
            }
            for (key, inner) in map {
                find_discriminators(inner, &format!("{at}/{key}"), errors);
            }
        }
        Value::Array(values) => {
            for (index, inner) in values.iter().enumerate() {
                find_discriminators(inner, &format!("{at}/{index}"), errors);
            }
        }
        _ => {}
    }
}

/// The JSON body schema of a request body or response, unless it lives in
/// `components`.
pub(crate) fn json_schema(holder: &Value) -> Option<&Value> {
    holder
        .get("content")?
        .as_object()?
        .iter()
        .find(|(media, _)| *media == "application/json" || media.ends_with("+json"))
        .and_then(|(_, media)| media.get("schema"))
}

/// The non-null part of a nullable schema, or `None` when null is not allowed.
fn nullable_inner(schema: &Value) -> Option<Value> {
    let map = schema.as_object()?;
    if let Some(Value::Array(types)) = map.get("type") {
        if types.iter().any(|t| t == "null") {
            let rest: Vec<_> = types.iter().filter(|t| *t != "null").cloned().collect();
            let mut inner = map.clone();
            inner.insert(
                "type".into(),
                if rest.len() == 1 {
                    rest[0].clone()
                } else {
                    Value::Array(rest)
                },
            );
            return Some(Value::Object(inner));
        }
    }
    if let Some(Value::Array(values)) = map.get("enum") {
        if values.iter().any(Value::is_null) {
            let mut inner = map.clone();
            let rest = values.iter().filter(|v| !v.is_null()).cloned().collect();
            inner.insert("enum".into(), Value::Array(rest));
            return Some(Value::Object(inner));
        }
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(alternatives)) = map.get(key) {
            let is_null = |alt: &Value| alt.get("type") == Some(&Value::from("null"));
            if alternatives.iter().any(is_null) {
                let rest: Vec<_> = alternatives
                    .iter()
                    .filter(|alt| !is_null(alt))
                    .cloned()
                    .collect();
                let mut inner = map.clone();
                if rest.len() == 1 {
                    inner.remove(key);
                    if let Some(only) = rest[0].as_object() {
                        for (k, v) in only {
                            inner.insert(k.clone(), v.clone());
                        }
                    }
                } else {
                    inner.insert(key.into(), Value::Array(rest));
                }
                return Some(Value::Object(inner));
            }
        }
    }
    None
}

/// `issueLeaseKey` or `grant-candidates` as a type name.
pub(crate) fn pascal(text: &str) -> String {
    let mut out = String::new();
    let mut upper = true;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if upper {
                out.push(ch.to_ascii_uppercase());
            } else {
                out.push(ch);
            }
            upper = false;
        } else {
            upper = true;
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, 'V');
    }
    out
}

const KEYWORDS: [&str; 39] = [
    "as", "async", "await", "box", "break", "const", "continue", "crate", "dyn", "else", "enum",
    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
    "mut", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "yield",
];

pub(crate) fn snake(text: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (index, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            let after_lower = index > 0 && !chars[index - 1].is_ascii_uppercase();
            if index > 0 && after_lower && !out.ends_with('_') {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert_str(0, "n_");
    }
    if KEYWORDS.contains(&out.as_str()) {
        out.insert_str(0, "r#");
    }
    out
}

fn is_typed(schema: &Value) -> bool {
    [
        "$ref",
        "type",
        "properties",
        "enum",
        "items",
        "oneOf",
        "anyOf",
        "allOf",
    ]
    .iter()
    .any(|key| schema.get(*key).is_some())
}

pub(crate) fn ref_name(schema: &Value) -> Option<&str> {
    schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
}

/// An object shape after merging `allOf`.
#[derive(Default)]
struct Shape {
    properties: Vec<(String, Vec<Value>)>,
    required: BTreeSet<String>,
    open: bool,
    variants: Option<Vec<Value>>,
}

impl Shape {
    fn add(&mut self, emitter: &Emitter, schema: &Value, depth: usize) {
        if depth > 16 {
            return;
        }
        if let Some(name) = ref_name(schema) {
            if let Some(target) = emitter.schemas.get(name) {
                self.add(emitter, target, depth + 1);
            }
        }
        if let Some(Value::Array(parts)) = schema.get("allOf") {
            for part in parts {
                self.add(emitter, part, depth + 1);
            }
        }
        if let Some(Value::Object(properties)) = schema.get("properties") {
            for (name, property) in properties {
                match self.properties.iter_mut().find(|(n, _)| n == name) {
                    Some((_, schemas)) => schemas.push(property.clone()),
                    None => self.properties.push((name.clone(), vec![property.clone()])),
                }
            }
        }
        if let Some(Value::Array(required)) = schema.get("required") {
            self.required
                .extend(required.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        if schema.get("additionalProperties") == Some(&Value::Bool(true)) {
            self.open = true;
        }
        if let Some(Value::Array(variants)) = schema.get("oneOf").or_else(|| schema.get("anyOf")) {
            self.variants = Some(variants.clone());
        }
    }
}

impl Emitter<'_> {
    fn claim(&mut self, name: &str) -> bool {
        if self.items.contains_key(name) {
            self.errors.push(format!(
                "two generated types are named {name}; rename a component or an operation"
            ));
            return false;
        }
        true
    }

    fn insert(&mut self, name: &str, item: Item) {
        if self.claim(name) {
            self.items.insert(name.to_owned(), item);
        }
    }

    fn component(&mut self, name: &str, schema: &Value) {
        if name == "ErrorCode" {
            self.insert(name, Item::Reexport("crate::ErrorCode"));
            return;
        }
        if let Some(inner) = nullable_inner(schema) {
            let ty = self.named(&format!("{name}Value"), &inner, true);
            self.insert(name, Item::Alias(Ty::Option(Box::new(ty))));
            return;
        }
        if let Some(target) = ref_name(schema) {
            self.insert(name, Item::Alias(Ty::Named(target.into())));
            return;
        }
        self.named(name, schema, true);
    }

    /// The inline request and response bodies of an operation.
    fn operation(&mut self, operation: &Operation) {
        let base = pascal(&operation.id);
        if let Some(schema) = operation.described.get("requestBody").and_then(json_schema) {
            if ref_name(schema).is_none() {
                self.inline(&format!("{base}Request"), schema);
            }
        }
        let mut inline = Vec::new();
        if let Some(responses) = operation
            .described
            .get("responses")
            .and_then(Value::as_object)
        {
            for (status, response) in responses {
                if response.get("$ref").is_some() {
                    continue;
                }
                if let Some(schema) = json_schema(response) {
                    if ref_name(schema).is_none() {
                        inline.push((status.clone(), schema.clone()));
                    }
                }
            }
        }
        let several = inline.len() > 1;
        for (status, schema) in inline {
            let name = if several {
                format!("{base}Response{status}")
            } else {
                format!("{base}Response")
            };
            self.inline(&name, &schema);
        }
    }

    fn inline(&mut self, name: &str, schema: &Value) {
        if let Some(inner) = nullable_inner(schema) {
            let ty = self.named(&format!("{name}Value"), &inner, true);
            self.insert(name, Item::Alias(Ty::Option(Box::new(ty))));
        } else {
            self.named(name, schema, true);
        }
    }

    /// The type for `schema` under `name`, generating it when it needs a
    /// declaration. `component` gives every schema a declaration of its own.
    fn named(&mut self, name: &str, schema: &Value, component: bool) -> Ty {
        if let Some(target) = ref_name(schema) {
            return Ty::Named(target.to_owned());
        }
        let kind = schema.get("type").and_then(Value::as_str);
        if let Some(Value::Array(values)) = schema.get("enum") {
            if values.iter().all(Value::is_string) {
                let values = values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                self.insert(name, Item::Enum(values));
                return Ty::Named(name.to_owned());
            }
        }
        let union = schema.get("oneOf").or_else(|| schema.get("anyOf"));
        let object = kind == Some("object")
            || schema.get("properties").is_some()
            || schema.get("allOf").is_some()
            || (union.is_some() && kind != Some("string"));
        if object {
            if let Some(ty) = self.map_type(name, schema) {
                if component {
                    self.insert(name, Item::Alias(ty));
                    return Ty::Named(name.to_owned());
                }
                return ty;
            }
            let mut shape = Shape::default();
            shape.add(self, schema, 0);
            match shape.variants.take() {
                Some(variants) => self.union(name, &shape, &variants),
                None => self.structure(name, &shape),
            }
            return Ty::Named(name.to_owned());
        }
        let ty = self.primitive(name, schema);
        if component {
            self.insert(name, Item::Alias(ty));
            return Ty::Named(name.to_owned());
        }
        ty
    }

    /// An object without properties: a map of its additional properties, or
    /// any JSON value.
    fn map_type(&mut self, name: &str, schema: &Value) -> Option<Ty> {
        if schema.get("properties").is_some()
            || schema.get("allOf").is_some()
            || schema.get("oneOf").is_some()
            || schema.get("anyOf").is_some()
        {
            return None;
        }
        match schema.get("additionalProperties") {
            Some(Value::Bool(false)) => None,
            Some(additional @ Value::Object(_)) => {
                let ty = self.field_type(&format!("{name}Value"), std::slice::from_ref(additional));
                Some(Ty::Map(Box::new(ty)))
            }
            _ => Some(Ty::Map(Box::new(Ty::Value))),
        }
    }

    /// The Rust type of a primitive or an array.
    fn primitive(&mut self, name: &str, schema: &Value) -> Ty {
        let kind = schema.get("type").and_then(Value::as_str);
        match kind {
            Some("string") if schema.get("format").and_then(Value::as_str) == Some("uuid") => {
                Ty::Uuid
            }
            Some("string") => Ty::String,
            Some("boolean") => Ty::Bool,
            Some("null") => Ty::Unit,
            Some("number") => Ty::F64,
            Some("integer") => integer(schema),
            Some("array") => {
                let items = schema.get("items").cloned().unwrap_or(Value::Bool(true));
                let item = self.field_type(&format!("{name}Item"), &[items]);
                Ty::Vec(Box::new(item))
            }
            None => match schema.get("const").or_else(|| {
                schema
                    .get("enum")
                    .and_then(Value::as_array)
                    .and_then(|values| values.first())
            }) {
                Some(Value::String(_)) => Ty::String,
                Some(Value::Bool(_)) => Ty::Bool,
                Some(value) if value.is_u64() => Ty::U64,
                Some(value) if value.is_i64() => Ty::I64,
                Some(value) if value.is_f64() => Ty::F64,
                _ => Ty::Value,
            },
            Some(other) => {
                self.errors
                    .push(format!("{name}: the type {other} has no Rust mapping"));
                Ty::Value
            }
        }
    }

    /// The type of a field described by `schemas` (one, or several merged by
    /// `allOf`).
    fn field_type(&mut self, name: &str, schemas: &[Value]) -> Ty {
        let typed = schemas.iter().rev().find(|s| is_typed(s)).cloned();
        match &typed {
            Some(schema) => match nullable_inner(schema) {
                Some(inner) => Ty::Option(Box::new(self.field_type(name, &[inner]))),
                None => self.named(name, schema, false),
            },
            None => self.primitive(name, &schemas.last().cloned().unwrap_or(Value::Null)),
        }
    }

    fn fields(&mut self, name: &str, shape: &Shape) -> Vec<Field> {
        let mut fields = Vec::new();
        let mut idents = BTreeSet::new();
        if shape.open {
            idents.insert("extra".to_owned());
        }
        for (wire, schemas) in &shape.properties {
            let ident = snake(wire);
            if !idents.insert(ident.clone()) {
                self.errors
                    .push(format!("{name}: two fields would be named {ident}"));
            }
            let ty = self.field_type(&format!("{name}{}", pascal(wire)), schemas);
            let nullable = matches!(ty, Ty::Option(_))
                || matches!(&ty, Ty::Named(n) if self.nullable.contains(n));
            let optional = !shape.required.contains(wire);
            let constant = schemas.iter().rev().find_map(|s| s.get("const")).cloned();
            fields.push(Field {
                wire: wire.clone(),
                ident,
                absent_or_null: optional && nullable,
                optional,
                ty,
                constant,
            });
        }
        fields
    }

    fn structure(&mut self, name: &str, shape: &Shape) {
        let fields = self.fields(name, shape);
        self.insert(
            name,
            Item::Struct {
                fields,
                extra: shape.open,
            },
        );
    }

    fn union(&mut self, name: &str, shape: &Shape, variants: &[Value]) {
        let mut members = Vec::new();
        let mut used = BTreeSet::new();
        for (index, variant) in variants.iter().enumerate() {
            let mut label = ref_name(variant).map(str::to_owned).unwrap_or_else(|| {
                variant
                    .get("properties")
                    .and_then(Value::as_object)
                    .and_then(|properties| {
                        properties
                            .values()
                            .find_map(|p| p.get("const").and_then(Value::as_str))
                    })
                    .or_else(|| variant.get("const").and_then(Value::as_str))
                    .map(pascal)
                    .unwrap_or_else(|| format!("Variant{}", index + 1))
            });
            while !used.insert(label.clone()) {
                label.push('_');
            }
            let ty = if shape.properties.is_empty() && !shape.open && shape.required.is_empty() {
                // A plain union: each variant is its own type.
                match ref_name(variant) {
                    Some(target) => Ty::Named(target.to_owned()),
                    None => self.named(&format!("{name}{label}"), variant, true),
                }
            } else {
                // A union under shared properties: each variant merges them.
                let mut merged = Shape {
                    properties: shape.properties.clone(),
                    required: shape.required.clone(),
                    open: shape.open,
                    variants: None,
                };
                merged.add(self, variant, 0);
                let variant_name = format!("{name}{label}");
                self.structure(&variant_name, &merged);
                Ty::Named(variant_name)
            };
            members.push((label, ty));
        }
        self.insert(name, Item::Union(members));
    }

    fn render(&self) -> String {
        let mut out = String::from(HEADER);
        out.push_str(
            "
//! The wire types of the API, one per component schema of the contract and
//! one per inline request or response body. tools/build/sdk-codegen
//! holds the rules that map a schema to a type.

#![cfg_attr(rustfmt, rustfmt::skip)]
#![allow(clippy::all)]

use serde::{Deserialize, Serialize};

use crate::generated_support::{string_enum, union, Fits};
",
        );
        for (name, item) in &self.items {
            out.push('\n');
            match item {
                Item::Alias(ty) => {
                    let _ = writeln!(out, "pub type {name} = {};", ty.render());
                }
                Item::Reexport(path) => {
                    let _ = writeln!(out, "pub use {path};");
                }
                Item::Enum(values) => render_enum(&mut out, name, values),
                Item::Struct { fields, extra } => render_struct(&mut out, name, fields, *extra),
                Item::Union(members) => render_union(&mut out, name, members),
            }
        }
        render_round_trip(&mut out, &self.items);
        out
    }
}

fn integer(schema: &Value) -> Ty {
    let non_negative = schema
        .get("minimum")
        .and_then(Value::as_f64)
        .is_some_and(|minimum| minimum >= 0.0);
    if non_negative {
        Ty::U64
    } else {
        Ty::I64
    }
}

pub(crate) fn render_enum(out: &mut String, name: &str, values: &[String]) {
    let mut used = BTreeSet::from(["Unknown".to_owned()]);
    let _ = writeln!(out, "string_enum! {{\n    {name} {{");
    for value in values {
        let mut ident = pascal(value);
        while !used.insert(ident.clone()) {
            ident.push('_');
        }
        let _ = writeln!(out, "        {ident} => {value:?},");
    }
    let _ = writeln!(out, "    }}\n}}");
}

fn render_struct(out: &mut String, name: &str, fields: &[Field], extra: bool) {
    let _ = writeln!(
        out,
        "#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]\npub struct {name} {{"
    );
    for field in fields {
        let mut attributes = vec![format!("rename = {:?}", field.wire)];
        let ty = if field.optional {
            attributes.push("default".into());
            attributes.push("skip_serializing_if = \"Option::is_none\"".into());
            if field.absent_or_null {
                attributes.push("deserialize_with = \"crate::generated_support::present\"".into());
            }
            format!("Option<{}>", field.ty.render())
        } else {
            field.ty.render()
        };
        let _ = writeln!(out, "    #[serde({})]", attributes.join(", "));
        let _ = writeln!(out, "    pub {}: {ty},", field.ident);
    }
    if extra {
        let _ = writeln!(
            out,
            "    /// Fields the contract allows but does not name.\n    #[serde(flatten)]\n    pub extra: std::collections::BTreeMap<String, serde_json::Value>,"
        );
    }
    let _ = writeln!(
        out,
        "}}\n\nimpl Fits for {name} {{\n    fn fits(&self) -> bool {{\n        true"
    );
    for field in fields {
        match (&field.constant, field.optional) {
            (Some(constant), false) => {
                let _ = writeln!(
                    out,
                    "            && crate::generated_support::is_const(&self.{}, {:?})",
                    field.ident,
                    constant.to_string()
                );
            }
            (Some(constant), true) => {
                let _ = writeln!(
                    out,
                    "            && self.{}.as_ref().map_or(true, |value| crate::generated_support::is_const(value, {:?}))",
                    field.ident,
                    constant.to_string()
                );
            }
            (None, _) => {
                let _ = writeln!(out, "            && self.{}.fits()", field.ident);
            }
        }
    }
    let _ = writeln!(out, "    }}\n}}");
}

fn render_union(out: &mut String, name: &str, members: &[(String, Ty)]) {
    let _ = writeln!(out, "union! {{\n    {name} {{");
    for (label, ty) in members {
        let _ = writeln!(out, "        {label}({}),", ty.render());
    }
    let _ = writeln!(out, "    }}\n}}");
}

fn render_round_trip(out: &mut String, items: &BTreeMap<String, Item>) {
    out.push_str(
        "
/// Decodes `value` as the type named `name`, says whether the decoded value
/// fits the contract and encodes it again, for the tests. `None` when no type
/// has the name.
#[cfg(feature = \"testing\")]
#[doc(hidden)]
pub fn round_trip(
    name: &str,
    value: &serde_json::Value,
) -> Option<Result<(serde_json::Value, bool), String>> {
    fn again<T: serde::de::DeserializeOwned + Serialize + Fits>(
        value: &serde_json::Value,
    ) -> Result<(serde_json::Value, bool), String> {
        let decoded = T::deserialize(value).map_err(|e| e.to_string())?;
        let fits = decoded.fits();
        serde_json::to_value(&decoded).map(|encoded| (encoded, fits)).map_err(|e| e.to_string())
    }
    Some(match name {
",
    );
    for name in items.keys() {
        let _ = writeln!(out, "        {name:?} => again::<{name}>(value),");
    }
    out.push_str("        _ => return None,\n    })\n}\n");
}
