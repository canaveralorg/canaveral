#![cfg(unix)]
//! `canaverald --openapi` exports the contract this build serves without a
//! daemon, configuration, credentials or state.

use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_canaverald");

fn contract() -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core/api/openapi.json"))
        .unwrap()
}

#[test]
fn openapi_probe_prints_the_generated_contract_and_touches_no_state() {
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let state = work.path().join("state");
    let output = Command::new(BIN)
        .arg("--openapi")
        .env_clear()
        .env("HOME", &home)
        .env("CANAVERAL_CORE_STATE_DIR", &state)
        .env("CANAVERAL_CORE_API", "invalid URL: should never be parsed")
        .current_dir(work.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout == contract(),
        "the probe differs from src/core/api/openapi.json"
    );
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
    assert!(!home.exists() && !state.exists());
}

#[test]
fn openapi_probe_embeds_the_generated_file() {
    assert_eq!(canaverald::openapi::OPENAPI_JSON.as_bytes(), contract());
    let document: serde_json::Value =
        serde_json::from_str(canaverald::openapi::OPENAPI_JSON).unwrap();
    assert_eq!(document["servers"][0]["url"], "/api/v1");
}

#[test]
fn openapi_probe_stands_alone() {
    let output = Command::new(BIN)
        .args(["--openapi", "serve"])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let help = Command::new(BIN)
        .arg("--help")
        .env_clear()
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&help.stdout).contains("--openapi"));
}
