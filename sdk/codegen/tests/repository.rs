//! The SDK's generated code matches the repository's contract, so `cargo test`
//! catches a manual edit of a generated file and stale output after a
//! contract change.

use std::path::{Path, PathBuf};
use std::process::Command;

use canaveral_sdk_codegen::{check, generate, operations, CONTRACT, OUTPUT_DIR};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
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
    std::fs::create_dir_all(scratch.join("api")).unwrap();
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
