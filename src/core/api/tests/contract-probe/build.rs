//! Generates the probe's bundle and bindings from `api.yaml` and its own
//! root, `root.yaml`, with the same library that writes the real ones.

use std::env;
use std::fs;
use std::path::PathBuf;

use canaveral_api_gen::{write, Layout};

const ROOT: &str = "src/core/api/tests/contract-probe/root.yaml";
const FRAGMENT: &str = "src/core/api/tests/contract-probe/api.yaml";
const MODULES: [&str; 4] = ["types", "operations", "calls", "handlers"];

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo = manifest.join("../../../../..");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let layout = Layout {
        root: ROOT.to_owned(),
        fragments: FRAGMENT.to_owned(),
        // The shared problem response stays defined even with no operation.
        readers: vec!["responses/Problem400".to_owned()],
        ..Layout::default()
    }
    .in_dir(out.to_str().expect("OUT_DIR is UTF-8"));
    println!("cargo:rerun-if-changed=api.yaml");
    println!("cargo:rerun-if-changed=root.yaml");
    if let Err(failure) = write(&repo, &layout) {
        panic!("the probe contract does not assemble:\n{failure}");
    }
    // The generated files open with inner attributes, so each becomes the
    // body of an inline module that `src/lib.rs` includes.
    let mut modules = String::new();
    for name in MODULES {
        let source = fs::read_to_string(out.join(format!("{name}.rs"))).unwrap();
        modules.push_str(&format!("pub mod {name} {{\n{source}\n}}\n"));
    }
    fs::write(out.join("generated.rs"), modules).unwrap();
}
