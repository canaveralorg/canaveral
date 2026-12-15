//! The Rust emitter maps the schema forms the contract uses and refuses what
//! it cannot express.

use canaveral_api_gen::rust::{rust_types, HAND_WRITTEN_PATTERNS};
use serde_json::json;

fn emit(schemas: serde_json::Value) -> String {
    rust_types(&json!({"components": {"schemas": schemas}})).unwrap()
}

#[test]
fn objects_enums_unions_and_newtypes_are_emitted() {
    let source = emit(json!({
        "Thing": {
            "type": "object",
            "additionalProperties": false,
            "required": ["name", "cursor"],
            "properties": {
                "name": {"$ref": "#/components/schemas/Label"},
                "cursor": {"type": ["string", "null"]},
                "note": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                "max_width": {"type": "integer", "minimum": 1}
            }
        },
        "Label": {"type": "string", "minLength": 1, "pattern": "^[a-z]+$"},
        "Colour": {"type": "string", "enum": ["deep-red", "blue"]},
        "Shape": {"oneOf": [
            {"type": "object", "properties": {"kind": {"const": "circle"}}, "required": ["kind"]},
            {"type": "object", "properties": {"kind": {"const": "square"}}, "required": ["kind"]}
        ]},
        "Alias": {"type": "string"}
    }));
    for expected in [
        "#[serde(rename_all = \"camelCase\", deny_unknown_fields)]\npub struct Thing {",
        "#[serde(deserialize_with = \"validate::present\")]\n    pub cursor: Option<String>,",
        "deserialize_with = \"validate::absent_or_null\")]\n    pub note: Option<Option<String>>,",
        "#[serde(rename = \"max_width\", default, skip_serializing_if = \"Option::is_none\")]",
        "validate::field(&self.max_width, \"max_width\", &[Check::Minimum(Num::Int(1))])?;",
        "#[serde(try_from = \"String\", into = \"String\")]\npub struct Label(String);",
        "Check::MinLength(1), Check::Pattern(\"^[a-z]+$\")",
        "    #[serde(rename = \"deep-red\")]\n    DeepRed,",
        "pub enum Shape {\n    Circle(ShapeCircle),\n    Square(ShapeSquare),\n}",
        "pub type Alias = String;",
    ] {
        assert!(source.contains(expected), "missing {expected}\n{source}");
    }
    assert_eq!(
        source,
        emit(json!({
            "Alias": {"type": "string"},
            "Colour": {"type": "string", "enum": ["deep-red", "blue"]},
            "Label": {"type": "string", "minLength": 1, "pattern": "^[a-z]+$"},
            "Shape": {"oneOf": [
                {"type": "object", "properties": {"kind": {"const": "circle"}}, "required": ["kind"]},
                {"type": "object", "properties": {"kind": {"const": "square"}}, "required": ["kind"]}
            ]},
            "Thing": {
                "type": "object",
                "additionalProperties": false,
                "required": ["name", "cursor"],
                "properties": {
                    "max_width": {"type": "integer", "minimum": 1},
                    "note": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                    "cursor": {"type": ["string", "null"]},
                    "name": {"$ref": "#/components/schemas/Label"}
                }
            }
        }))
    );
}

#[test]
fn all_of_merges_its_parts_and_shares_them_with_each_variant() {
    let source = emit(json!({
        "Base": {"type": "object", "additionalProperties": false,
                 "properties": {"version": {"const": 1}}, "required": ["version"]},
        "Refined": {"allOf": [{"$ref": "#/components/schemas/Base"},
                              {"properties": {"extra": {"type": "boolean"}}}]},
        "Request": {"allOf": [
            {"type": "object", "additionalProperties": false,
             "properties": {"operation": {"type": "string"}}, "required": ["operation"]},
            {"oneOf": [{"properties": {"operation": {"const": "a.b"}}}]}
        ]}
    }));
    assert!(source.contains("pub struct Refined {\n    pub version: u64,\n    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n    pub extra: Option<bool>,"), "{source}");
    assert!(
        source.contains("pub enum Request {\n    AB(RequestAB),\n}"),
        "{source}"
    );
    assert!(
        source.contains(
            "validate::field(&self.operation, \"operation\", &[Check::Const(\"\\\"a.b\\\"\")])?;"
        ),
        "{source}"
    );
}

#[test]
fn an_uncompilable_pattern_is_refused() {
    let error = rust_types(&json!({"components": {"schemas": {
        "Odd": {"type": "string", "pattern": "^(?!x)y$"}
    }}}))
    .unwrap_err();
    assert!(
        error.0.contains("does not compile with the regex crate"),
        "{}",
        error.0
    );
}

#[test]
fn the_validator_knows_every_hand_written_pattern() {
    let validator = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../src/core/api/src/validate.rs"),
    )
    .unwrap();
    for pattern in HAND_WRITTEN_PATTERNS {
        assert!(validator.contains(&format!("r\"{pattern}\"")), "{pattern}");
    }
}
