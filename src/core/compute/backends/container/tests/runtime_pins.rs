//! The shell fixtures download the container runtime from `runtime-pins.json`
//! and check each asset against its size and digest.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use serde_json::Value;

#[test]
fn pins_name_containerd_then_runc_with_verifiable_release_assets() {
    let catalog: Value = serde_json::from_str(include_str!("../runtime-pins.json")).unwrap();
    for (arch, asset) in [("x86_64", "amd64"), ("aarch64", "arm64")] {
        let pins = catalog[arch].as_array().unwrap();
        let names: Vec<_> = pins.iter().map(|pin| pin["name"].as_str()).collect();
        assert_eq!(names, [Some("containerd"), Some("runc")], "{arch}");
        for pin in pins {
            let name = pin["name"].as_str().unwrap();
            let version = pin["version"].as_str().unwrap();
            let url = match name {
                "containerd" => format!(
                    "https://github.com/containerd/containerd/releases/download/v{version}/containerd-static-{version}-linux-{asset}.tar.gz"
                ),
                _ => format!(
                    "https://github.com/opencontainers/runc/releases/download/v{version}/runc.{asset}"
                ),
            };
            assert_eq!(pin["url"].as_str(), Some(url.as_str()), "{arch} {name}");
            assert!(pin["bytes"].as_u64().unwrap() > 0, "{arch} {name}");
            let digest = pin["sha256"].as_str().unwrap();
            assert!(
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "{arch} {name}"
            );
        }
    }
}
