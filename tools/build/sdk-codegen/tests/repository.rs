//! The SDK's generated code matches the repository's contract, so `cargo test`
//! catches a manual edit of a generated file and stale output after a
//! contract change.

use std::path::{Path, PathBuf};
use std::process::Command;

use canaveral_sdk_codegen::{
    check, generate, methods, operations, CONTRACT, OUTPUT_DIR, REFERENCE_PATH,
};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn contract() -> String {
    std::fs::read_to_string(repo().join(CONTRACT)).unwrap()
}

#[test]
fn generated_code_is_current() {
    let stale = check(&repo()).unwrap();
    assert!(
        stale.is_empty(),
        "stale generated files {stale:?}: run cargo run --locked -p canaveral-sdk-codegen"
    );
}

#[test]
fn the_check_command_passes_on_the_repository() {
    let output = Command::new(env!("CARGO_BIN_EXE_canaveral-sdk-codegen"))
        .arg("--check")
        .arg("--repo")
        .arg(repo())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "canaveral-sdk-codegen --check failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_check_command_reports_drift() {
    let scratch = std::env::temp_dir().join(format!(
        "canaveral-sdk-codegen-drift-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join(CONTRACT).parent().unwrap()).unwrap();
    std::fs::write(scratch.join(CONTRACT), contract()).unwrap();
    let files = generate(&contract()).unwrap();
    for (path, contents) in &files {
        let target = scratch.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, contents).unwrap();
    }
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_canaveral-sdk-codegen"))
            .arg("--check")
            .arg("--repo")
            .arg(&scratch)
            .output()
            .unwrap()
    };
    assert!(run().status.success());

    let routes = scratch.join(OUTPUT_DIR).join("routes.rs");
    let edited = std::fs::read_to_string(&routes).unwrap() + "\n// a manual edit\n";
    std::fs::write(&routes, edited).unwrap();
    let types = scratch.join(OUTPUT_DIR).join("types.rs");
    std::fs::remove_file(&types).unwrap();
    let output = run();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(errors.contains("routes.rs: stale"), "{errors}");
    assert!(errors.contains("types.rs: missing"), "{errors}");

    let written = Command::new(env!("CARGO_BIN_EXE_canaveral-sdk-codegen"))
        .arg("--repo")
        .arg(&scratch)
        .output()
        .unwrap();
    assert!(written.status.success());
    assert!(run().status.success());
    std::fs::remove_dir_all(&scratch).unwrap();
}

#[test]
fn every_operation_has_one_route() {
    let contract: serde_json::Value = serde_yaml_ng::from_str(&contract()).unwrap();
    let operations = operations(&contract).unwrap();
    let files = generate(&self::contract()).unwrap();
    let routes = &files
        .iter()
        .find(|(path, _)| path.ends_with("routes.rs"))
        .unwrap()
        .1;
    for operation in &operations {
        let line = format!("operation_id: {:?},", operation.id);
        assert_eq!(routes.matches(&line).count(), 1, "{}", operation.id);
    }
    assert_eq!(routes.matches("operation_id:").count(), operations.len());
}

#[test]
fn every_component_schema_has_a_type() {
    let contract: serde_json::Value = serde_yaml_ng::from_str(&contract()).unwrap();
    let files = generate(&self::contract()).unwrap();
    let types = &files
        .iter()
        .find(|(path, _)| path.ends_with("types.rs"))
        .unwrap()
        .1;
    let schemas = contract["components"]["schemas"].as_object().unwrap();
    for name in schemas.keys() {
        assert!(
            types.contains(&format!("{name:?} => again::<{name}>(value),")),
            "{name} has no generated type"
        );
    }
}

#[test]
fn a_discriminator_is_refused() {
    let contract = "
paths: {}
components:
  schemas:
    ErrorCode:
      type: string
      enum: [conflict]
    Shape:
      oneOf:
        - type: object
        - type: object
      discriminator:
        propertyName: kind
";
    let error = generate(contract).unwrap_err().to_string();
    assert!(error.contains("discriminator"), "{error}");
}

fn generated(files: &[(PathBuf, String)], name: &str) -> String {
    files
        .iter()
        .find(|(path, _)| path.ends_with(name))
        .unwrap()
        .1
        .clone()
}

#[test]
fn every_operation_has_one_method_unless_the_sdk_builds_it_by_hand() {
    let contract: serde_json::Value = serde_yaml_ng::from_str(&contract()).unwrap();
    let files = generate(&self::contract()).unwrap();
    let methods = generated(&files, "operations.rs");
    let mut by_hand = Vec::new();
    for operation in operations(&contract).unwrap() {
        let line = format!(
            "`{}`: `{} {}`",
            operation.id, operation.method, operation.path
        );
        let count = methods.matches(&line).count();
        if methods::hand_written(&contract, &operation) {
            assert_eq!(count, 0, "{}", operation.id);
            by_hand.push(operation.id);
        } else {
            assert_eq!(count, 1, "{}", operation.id);
        }
    }
    // The WebSocket streams and the call whose path names a capability.
    by_hand.sort();
    assert_eq!(
        by_hand,
        ["invokeCapability", "streamCapabilities", "watchResources"]
    );
}

const SMALL: &str = r##"
paths:
  /things/{thingId}:
    parameters:
      - {in: path, name: thingId, required: true, schema: {$ref: "#/components/schemas/Id"}}
    get:
      operationId: listThingParts
      summary: List the parts of a thing
      parameters:
        - $ref: "#/components/parameters/ListCursor"
        - $ref: "#/components/parameters/Limit"
    put:
      operationId: editThing
      summary: Edit a thing.
      parameters:
        - {in: header, name: If-Match, required: true, schema: {type: string}}
        - {in: query, name: mode, required: true, schema: {enum: [fast, slow]}}
        - {in: query, name: kind, schema: {$ref: "#/components/schemas/Kind"}}
        - {in: query, name: dryRun, description: Change nothing., schema: {type: boolean, default: false}}
        - {in: query, name: also, schema: {type: array, items: {$ref: "#/components/schemas/Id"}}}
        - {in: query, name: size, required: true, schema: {type: integer, minimum: 0, maximum: 9007199254740991}}
      requestBody:
        content:
          application/json:
            schema: {type: object}
components:
  parameters:
    ListCursor: {in: query, name: cursor, schema: {type: string}}
    Limit: {in: query, name: limit, schema: {type: integer, minimum: 1, maximum: 200, default: 50}}
  schemas:
    ErrorCode: {type: string, enum: [conflict]}
    Id: {type: string, format: uuid}
    Kind: {type: string, enum: [small, large]}
"##;

const TYPED: &str = r##"
paths:
  /things:
    get:
      operationId: getThing
      summary: Read a thing.
      responses:
        "200": {description: The thing., content: {application/json: {schema: {$ref: "#/components/schemas/Thing"}}}}
        "404": {$ref: "#/components/responses/Problem"}
    put:
      operationId: putThing
      summary: Replace a thing.
      requestBody: {content: {application/json: {schema: {$ref: "#/components/schemas/Thing"}}}}
      responses:
        "204": {description: Replaced.}
    post:
      operationId: countThings
      summary: Count things.
      requestBody: {content: {application/json: {schema: {type: object, properties: {kind: {type: string}}}}}}
      responses:
        "200": {description: The count., content: {application/json: {schema: {type: object, properties: {count: {type: integer}}}}}}
    patch:
      operationId: touchThing
      summary: Touch a thing.
      responses:
        "200": {description: Touched., content: {application/json: {schema: {$ref: "#/components/schemas/Thing"}}}}
        "202": {description: Later.}
components:
  responses:
    Problem: {description: A problem., content: {application/problem+json: {schema: {type: object}}}}
  schemas:
    ErrorCode: {type: string, enum: [conflict]}
    Thing: {type: object, properties: {name: {type: string}}}
"##;

/// A method returns the type of its successful response and takes the type
/// of its request body.
#[test]
fn methods_name_their_request_and_response_types() {
    let files = generate(TYPED).unwrap();
    let methods = generated(&files, "operations.rs");
    for line in [
        "    get_thing: GET_THING\n        ()\n        -> crate::types::Thing;\n",
        "    put_thing: PUT_THING\n        () json [body: crate::types::Thing]\n        -> ();\n",
        "    count_things: COUNT_THINGS\n        () json [body: crate::types::CountThingsRequest]\n        -> crate::types::CountThingsResponse;\n",
        // Two successes with different bodies stay JSON.
        "    touch_thing: TOUCH_THING\n        ()\n        -> serde_json::Value;\n",
    ] {
        assert!(methods.contains(line), "{line}\n{methods}");
    }
    let types = generated(&files, "types.rs");
    for name in ["CountThingsRequest", "CountThingsResponse", "Thing"] {
        assert!(
            types.contains(&format!("pub struct {name} ")),
            "{name}\n{types}"
        );
    }
}

#[test]
fn methods_and_options_follow_the_contract() {
    let files = generate(SMALL).unwrap();
    let methods = generated(&files, "operations.rs");
    assert!(methods.contains(
        "    /// List the parts of a thing.\n    ///\n    /// `listThingParts`: `GET /things/{thingId}`\n    list_thing_parts: LIST_THING_PARTS\n        (thing_id) query [page: ListOptions]\n        -> serde_json::Value;\n"
    ), "{methods}");
    assert!(methods.contains(
        "    /// Edit a thing.\n    ///\n    /// `editThing`: `PUT /things/{thingId}`\n    edit_thing: EDIT_THING\n        (thing_id) if_match [version] query [options: EditThingOptions] json [body: crate::types::EditThingRequest]\n        -> serde_json::Value;\n"
    ), "{methods}");

    let options = generated(&files, "options.rs");
    for line in [
        "    #[derive(Default)]\n    ListOptions {\n",
        "        cursor: Option<String> => \"cursor\",\n",
        "        /// The API defaults to `50`.\n        limit: Option<u16> => \"limit\",\n",
        "    EditThingOptions {\n        mode: EditThingMode => \"mode\",\n",
        "        kind: Option<crate::types::Kind> => \"kind\",\n",
        "        /// Change nothing.\n        /// The API defaults to `false`.\n        dry_run: Option<bool> => \"dryRun\",\n",
        "        also: Vec<Uuid> => \"also\",\n",
        "        size: u64 => \"size\",\n",
        "string_enum! {\n    EditThingMode {\n        Fast => \"fast\",\n        Slow => \"slow\",\n    }\n}\n",
        "crate::operations::query_enums!(EditThingMode, crate::types::Kind);\n",
    ] {
        assert!(options.contains(line), "{line}\n{options}");
    }
    // A required enum has no default, so neither have the options.
    assert!(!options.contains("#[derive(Default)]\n    EditThingOptions"));
}

#[test]
fn a_query_parameter_the_sdk_cannot_send_is_refused() {
    let contract = SMALL.replace(
        "schema: {type: array, items: {$ref: \"#/components/schemas/Id\"}}",
        "schema: {type: array, items: {type: string}}",
    );
    let error = generate(&contract).unwrap_err().to_string();
    assert!(error.contains("also of editThing"), "{error}");
}

/// The operation IDs that the reference has a section for.
fn reference_ids(reference: &str) -> Vec<String> {
    reference
        .lines()
        .filter_map(|line| line.strip_prefix("### `")?.strip_suffix('`'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_reference_names_the_operations_of_the_routes_both_ways() {
    let files = generate(&contract()).unwrap();
    let reference = generated(&files, "api-reference.md");
    assert!(files
        .iter()
        .any(|(path, _)| path == Path::new(REFERENCE_PATH)));
    let routes = generated(&files, "routes.rs");
    let mut routed: Vec<String> = routes
        .lines()
        .filter_map(|line| line.trim().strip_prefix("operation_id: \""))
        .filter_map(|rest| rest.strip_suffix("\","))
        .map(str::to_owned)
        .collect();
    let mut referenced = reference_ids(&reference);
    // Sorted by operation ID, each once.
    let mut sorted = referenced.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(referenced, sorted);
    routed.sort();
    referenced.sort();
    assert!(!routed.is_empty());
    for id in &routed {
        assert!(referenced.contains(id), "the reference lacks {id}");
    }
    for id in &referenced {
        assert!(routed.contains(id), "{id} has no route");
    }
}

#[test]
fn the_reference_covers_every_schema_and_hand_built_entry_point() {
    let contract: serde_json::Value = serde_yaml_ng::from_str(&contract()).unwrap();
    let files = generate(&self::contract()).unwrap();
    let reference = generated(&files, "api-reference.md");
    for name in contract["components"]["schemas"]
        .as_object()
        .unwrap()
        .keys()
    {
        let row = format!("| `{name}` | `canaveral_sdk::types::{name}` |");
        assert_eq!(reference.matches(&row).count(), 1, "{name}");
    }
    for entry in [
        "`CanaveralClient::invoke_capability`",
        "`CanaveralClient::capability_session`",
        "`CanaveralClient::watch_resources`",
        "`canaveral.network.v1`",
        "`CanaveralClient::sign_in`",
    ] {
        assert!(reference.contains(entry), "{entry}");
    }
}

#[test]
fn the_reference_describes_parameters_bodies_responses_and_errors() {
    let files = generate(TYPED).unwrap();
    let reference = generated(&files, "api-reference.md");
    for line in [
        "### `getThing`",
        "SDK: `CanaveralClient::get_thing`.",
        "Success: `200`: `Thing`.",
        "SDK response type: `canaveral_sdk::types::Thing`.",
        "| `404` | none named |",
        "Request body (optional): `Thing`. SDK type: `canaveral_sdk::types::Thing`.",
        "Success: `204`: no body.",
        "| `Thing` | `canaveral_sdk::types::Thing` |",
    ] {
        assert!(reference.contains(line), "{line}\n{reference}");
    }
    let files = generate(SMALL).unwrap();
    let reference = generated(&files, "api-reference.md");
    for line in [
        "| `thingId` | `Id` | yes |  |",
        "| `limit` | integer 1 to 200 | no | default `50` |",
        "| `mode` | one of `fast`, `slow` | yes |  |",
        "| `also` | array of `Id` | no |  |",
        "| `If-Match` | string | yes |  |",
    ] {
        assert!(reference.contains(line), "{line}\n{reference}");
    }
}

#[test]
fn the_check_command_reports_a_stale_reference() {
    let scratch = std::env::temp_dir().join(format!(
        "canaveral-sdk-codegen-reference-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join(CONTRACT).parent().unwrap()).unwrap();
    std::fs::write(scratch.join(CONTRACT), contract()).unwrap();
    for (path, contents) in generate(&contract()).unwrap() {
        let target = scratch.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, contents).unwrap();
    }
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_canaveral-sdk-codegen"))
            .arg("--check")
            .arg("--repo")
            .arg(&scratch)
            .output()
            .unwrap()
    };
    assert!(run().status.success());
    let reference = scratch.join(REFERENCE_PATH);
    let edited = std::fs::read_to_string(&reference).unwrap() + "\nA manual edit.\n";
    std::fs::write(&reference, edited).unwrap();
    let output = run();
    assert!(!output.status.success());
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(errors.contains("api-reference.md: stale"), "{errors}");
    std::fs::remove_file(&reference).unwrap();
    let errors = String::from_utf8_lossy(&run().stderr).into_owned();
    assert!(errors.contains("api-reference.md: missing"), "{errors}");
    std::fs::remove_dir_all(&scratch).unwrap();
}
