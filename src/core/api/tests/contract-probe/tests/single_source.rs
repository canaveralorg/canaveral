//! The probe's contract has one source. On temporary copies of `root.yaml`
//! and `api.yaml`: a change to the fragment reaches the bindings and the
//! bundle, deleting it removes the operation from both, and a second
//! fragment with the same operationId fails and names both files.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use canaveral_api_gen::{generate, Failure, Layout};

const DIR: &str = "src/core/api/tests/contract-probe";

fn copy() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    let dir = repo.path().join(DIR);
    fs::create_dir_all(&dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in ["root.yaml", "api.yaml"] {
        fs::copy(source.join(file), dir.join(file)).unwrap();
    }
    repo
}

/// The build script's layout, with every fragment of the probe directory.
fn layout() -> Layout {
    Layout {
        root: format!("{DIR}/root.yaml"),
        fragments: format!("{DIR}/*.yaml"),
        readers: vec!["responses/Problem400".to_owned()],
        ..Layout::default()
    }
    .in_dir("out")
}

fn outputs(repo: &Path) -> BTreeMap<String, String> {
    generate(repo, &layout())
        .unwrap()
        .into_iter()
        .map(|output| {
            (
                output.path.trim_start_matches("out/").to_owned(),
                output.contents,
            )
        })
        .collect()
}

fn edit(repo: &Path, from: &str, to: &str) {
    let path = repo.join(DIR).join("api.yaml");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(from), "{from}");
    fs::write(path, text.replace(from, to)).unwrap();
}

#[test]
fn the_probe_appears_in_the_bindings_and_the_bundle() {
    let repo = copy();
    let outputs = outputs(repo.path());
    assert!(outputs["openapi.json"].contains("\"/contract-probe\""));
    assert!(outputs["openapi.json"].contains("\"getContractProbe\""));
    assert!(outputs["operations.rs"].contains("GetContractProbe"));
    assert!(outputs["operations.rs"].contains("\"/contract-probe\""));
    assert!(outputs["handlers.rs"].contains("fn get_contract_probe"));
    assert!(outputs["calls.rs"].contains("pub struct GetContractProbeParams"));
}

#[test]
fn changing_the_fragment_changes_the_bindings_and_the_bundle() {
    let repo = copy();
    let before = outputs(repo.path());
    edit(repo.path(), "/contract-probe:", "/contract-probe-renamed:");
    edit(repo.path(), "maximum: 10", "maximum: 20");
    let after = outputs(repo.path());
    for file in ["openapi.json", "openapi.yaml", "operations.rs", "calls.rs"] {
        assert_ne!(before[file], after[file], "{file}");
    }
    assert!(after["openapi.json"].contains("\"/contract-probe-renamed\""));
    assert!(!after["openapi.json"].contains("\"/contract-probe\""));
    assert!(after["operations.rs"].contains("\"/contract-probe-renamed\""));
    assert!(!after["operations.rs"].contains("\"/contract-probe\""));
    assert!(after["calls.rs"].contains("Num::Int(20)"));
    assert!(!after["calls.rs"].contains("Num::Int(10)"));
}

#[test]
fn deleting_the_fragment_removes_the_operation_from_both() {
    let repo = copy();
    fs::remove_file(repo.path().join(DIR).join("api.yaml")).unwrap();
    let outputs = outputs(repo.path());
    for (file, contents) in &outputs {
        assert!(
            !contents.contains("contract-probe\""),
            "{file} still has the path"
        );
        assert!(
            !contents.contains("ContractProbe"),
            "{file} still has the operation"
        );
    }
    let bundle: serde_json::Value = serde_json::from_str(&outputs["openapi.json"]).unwrap();
    let paths = bundle.get("paths").and_then(serde_json::Value::as_object);
    assert!(paths.is_none_or(serde_json::Map::is_empty), "{paths:?}");
    assert!(outputs["operations.rs"].contains("pub static OPERATIONS: &[Operation] = &[\n];"));
}

#[test]
fn a_second_fragment_with_the_same_operation_id_names_both_files() {
    let repo = copy();
    let dir = repo.path().join(DIR);
    let text = fs::read_to_string(dir.join("api.yaml"))
        .unwrap()
        .replace("/contract-probe:", "/contract-probe-copy:")
        .replace("ContractProbe:", "ContractProbeCopy:")
        .replace("schemas/ContractProbe'", "schemas/ContractProbeCopy'");
    fs::write(dir.join("copy.yaml"), text).unwrap();
    let Err(Failure::Contract(errors)) = generate(repo.path(), &layout()) else {
        panic!("a repeated operationId assembled");
    };
    let message = errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(message.contains("getContractProbe"), "{message}");
    assert!(message.contains(&format!("{DIR}/api.yaml")), "{message}");
    assert!(message.contains(&format!("{DIR}/copy.yaml")), "{message}");
}
