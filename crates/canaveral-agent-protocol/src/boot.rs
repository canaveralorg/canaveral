//! What a node hands a directly booted Linux guest: the boot bundle's
//! manifest and the per-launch configuration.
//!
//! The launcher verifies the bundle and writes the [`Launch`], the bundle's
//! bootstrap finds the launch medium, and the agent as PID 1 reads the
//! launch from it. All three share the fixed paths and the port below. This
//! module checks shape and digests only; it reads, boots and downloads
//! nothing.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Where the root filesystem holds the agent the bootstrap starts as PID 1.
pub const AGENT_PATH: &str = "/sbin/canaveral-agent";
/// Where the bootstrap mounts the launch medium.
pub const LAUNCH_DIRECTORY: &str = "/etc/canaveral";
/// The launch configuration inside [`LAUNCH_DIRECTORY`].
pub const LAUNCH_FILE: &str = "launch.json";
/// The guest reads at most this many bytes of [`LAUNCH_FILE`].
pub const MAX_LAUNCH_BYTES: usize = 16_384;
/// The AF_VSOCK port the agent listens on.
pub const AGENT_VSOCK_PORT: u32 = 1024;
pub const MANIFEST_VERSION: u32 = 3;
pub const LAUNCH_VERSION: u32 = 3;
pub const MIN_WORKSPACE_BYTES: u64 = 16 * 1024 * 1024;

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const LAUNCH_ARGUMENT: &str = "canaveral.launch=";
/// ARM64 `COMMAND_LINE_SIZE` is 2048, which includes the launcher's suffix
/// (a space, [`LAUNCH_ARGUMENT`] and a UUID) and the trailing NUL.
const MAX_COMMAND_LINE: usize = 2048 - 1 - LAUNCH_ARGUMENT.len() - 36 - 1;

/// The virtio block serial of the launch medium of one boot attempt: the
/// first 20 hex digits of its UUID, which is all a virtio serial holds.
pub fn launch_serial(boot_attempt: Uuid) -> String {
    boot_attempt.simple().to_string()[..20].to_owned()
}

/// The boot attempt on a kernel command line. Exactly one canonical,
/// non-nil UUID is required.
pub fn boot_attempt(command_line: &str) -> Result<Uuid> {
    let mut values = command_line
        .split_whitespace()
        .filter_map(|token| token.strip_prefix(LAUNCH_ARGUMENT));
    let (Some(value), None) = (values.next(), values.next()) else {
        return Err("exactly one launch nonce required".into());
    };
    let id = Uuid::parse_str(value)?;
    if id.is_nil() || id.to_string() != value {
        return Err("canonical nonnil launch nonce required".into());
    }
    Ok(id)
}

/// Require the root arguments the bootstrap mounts by, unambiguously: the
/// first virtio disk as a read-only EROFS root. Quotes and `--` would let the
/// kernel read the line differently from this check. The assembler, the
/// launcher and the bootstrap all apply this one rule, to a manifest's
/// arguments or to the full kernel command line.
pub fn check_root_arguments(command_line: &str) -> Result<()> {
    let tokens: Vec<_> = command_line.split_whitespace().collect();
    if !printable(command_line)
        || command_line.contains(['"', '\''])
        || tokens.contains(&"--")
        || tokens.contains(&"rw")
        || tokens.iter().filter(|token| **token == "ro").count() != 1
    {
        return Err("unsafe boot arguments".into());
    }
    for (prefix, required) in [
        ("root=", "root=/dev/vda"),
        ("rootfstype=", "rootfstype=erofs"),
    ] {
        let mut values = tokens.iter().filter(|token| token.starts_with(prefix));
        if values.next() != Some(&required) || values.next().is_some() {
            return Err(format!("exactly one {required} argument required").into());
        }
    }
    Ok(())
}

fn canonical_uuid<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Uuid, D::Error> {
    let text = String::deserialize(deserializer)?;
    let id = Uuid::parse_str(&text).map_err(serde::de::Error::custom)?;
    if id.is_nil() || id.to_string() != text {
        return Err(serde::de::Error::custom("noncanonical UUID"));
    }
    Ok(id)
}

/// Refuse duplicate JSON keys before a map can discard them.
fn unique_map<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, String>, D::Error> {
    struct Unique;
    impl<'de> serde::de::Visitor<'de> for Unique {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("unique string keys")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut entries: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut map = BTreeMap::new();
            while let Some((key, value)) = entries.next_entry::<String, String>()? {
                if map.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate key"));
                }
            }
            Ok(map)
        }
    }
    deserializer.deserialize_map(Unique)
}

fn lower_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A workspace disk's virtio block serial: 20 lowercase hex digits.
pub fn valid_serial(serial: &str) -> bool {
    lower_hex(serial, 20)
}

fn printable(text: &str) -> bool {
    text.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Artifact {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

impl Artifact {
    fn validate(&self) -> Result<()> {
        if !self
            .path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
            || self
                .path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
            || self.size == 0
            || self.size > MAX_SAFE_INTEGER
            || !lower_hex(&self.sha256, 64)
        {
            return Err("invalid artifact; checksum/size are required inputs".into());
        }
        Ok(())
    }
}

/// A directly bootable Linux guest. The digest of its canonical bytes
/// identifies the bundle.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub version: u32,
    pub id: String,
    pub revision: u64,
    pub arch: String,
    pub kernel: Artifact,
    /// The bootstrap that mounts the root filesystem and the launch medium.
    pub initrd: Artifact,
    pub rootfs: Artifact,
    pub command_line: String,
    pub agent_vsock_port: u32,
    /// The frame version the agent in this bundle speaks.
    pub protocol: u16,
    /// The version line each tool printed when the root filesystem was
    /// built. The agent compares `mkfsExt4` before it formats a disk.
    #[serde(deserialize_with = "unique_map")]
    pub tool_versions: BTreeMap<String, String>,
}

impl Manifest {
    pub fn validate(&self) -> Result<()> {
        if self.version != MANIFEST_VERSION
            || self.id.is_empty()
            || self.id.len() > 128
            || !printable(&self.id)
            || self.revision == 0
            || self.revision > MAX_SAFE_INTEGER
            || self.arch != "arm64"
            || self.agent_vsock_port != AGENT_VSOCK_PORT
            || self.protocol != crate::VERSION
            || self.command_line.len() > MAX_COMMAND_LINE
            || self.command_line.contains(LAUNCH_ARGUMENT)
        {
            return Err("invalid boot bundle contract".into());
        }
        check_root_arguments(&self.command_line)?;
        self.kernel.validate()?;
        self.initrd.validate()?;
        self.rootfs.validate()?;
        if self.tool_versions.len() > 16 || !self.tool_versions.contains_key("mkfsExt4") {
            return Err("missing tool pin".into());
        }
        for (name, pin) in &self.tool_versions {
            if name.is_empty()
                || name.len() > 32
                || !name.bytes().all(|b| b.is_ascii_alphanumeric())
                || pin.is_empty()
                || pin.len() > 128
                || !printable(pin)
                || pin.trim() != pin
            {
                return Err("invalid exact tool version line".into());
            }
        }
        Ok(())
    }

    /// ASCII JSON with sorted keys, only quote and backslash escaped, and no
    /// whitespace or final newline.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        fn emit(value: &serde_json::Value, out: &mut String) {
            match value {
                serde_json::Value::Object(map) => {
                    let mut keys: Vec<_> = map.keys().collect();
                    keys.sort();
                    out.push('{');
                    for (i, key) in keys.into_iter().enumerate() {
                        if i != 0 {
                            out.push(',');
                        }
                        emit(&serde_json::Value::String(key.clone()), out);
                        out.push(':');
                        emit(&map[key], out);
                    }
                    out.push('}');
                }
                serde_json::Value::String(text) => {
                    out.push('"');
                    for c in text.chars() {
                        if c == '"' || c == '\\' {
                            out.push('\\');
                        }
                        out.push(c);
                    }
                    out.push('"');
                }
                serde_json::Value::Number(number) => out.push_str(&number.to_string()),
                _ => unreachable!("the manifest holds only objects, strings and numbers"),
            }
        }
        self.validate()?;
        let mut out = String::new();
        emit(&serde_json::to_value(self)?, &mut out);
        Ok(out.into_bytes())
    }

    pub fn digest(&self) -> Result<String> {
        Ok(format!("{:x}", Sha256::digest(self.canonical_bytes()?)))
    }
}

/// The trusted configuration of one boot attempt, delivered on a fresh
/// read-only medium and never baked into the bundle.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Launch {
    pub version: u32,
    /// The target the agent answers for in [`crate::Binding`].
    #[serde(deserialize_with = "canonical_uuid")]
    pub target: Uuid,
    /// Fresh for every boot. The kernel command line repeats it.
    #[serde(deserialize_with = "canonical_uuid")]
    pub boot_attempt: Uuid,
    pub bundle_digest: String,
    pub manifest: Manifest,
    pub workspace: Workspace,
}

/// The blank disk the agent formats as the workspace.
///
/// The launcher must create the backing storage exclusively for this one
/// launch, so that it has never held data, and must check before the guest
/// starts that the storage it attaches is the one it created. The guest finds
/// the disk by the serial and size below, which the launcher chose, and scans
/// only where filesystems and partition tables put their signatures. It
/// cannot tell a blank disk from one whose data lies elsewhere, and it
/// formats either.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Workspace {
    /// The disk's virtio block serial, 20 lowercase hex digits.
    pub serial: String,
    pub bytes: u64,
}

impl Launch {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_LAUNCH_BYTES {
            return Err("launch config too large".into());
        }
        let launch: Self = serde_json::from_slice(bytes)?;
        launch.validate()?;
        Ok(launch)
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != LAUNCH_VERSION
            || self.target.is_nil()
            || self.boot_attempt.is_nil()
            || self.workspace.bytes < MIN_WORKSPACE_BYTES
            || self.workspace.bytes > MAX_SAFE_INTEGER
            || !self.workspace.bytes.is_multiple_of(4096)
            || !valid_serial(&self.workspace.serial)
            || self.workspace.serial == launch_serial(self.boot_attempt)
        {
            return Err("invalid launch".into());
        }
        if self.manifest.digest()? != self.bundle_digest {
            return Err("manifest digest mismatch".into());
        }
        Ok(())
    }

    /// Validated, size-bounded bytes for the launch medium.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_LAUNCH_BYTES {
            return Err("launch config too large".into());
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &[u8] = include_bytes!("../tests/fixtures/boot-manifest-v3.json");
    const DIGEST: &str = include_str!("../tests/fixtures/boot-manifest-v3.sha256");
    const LAUNCH: &[u8] = include_bytes!("../tests/fixtures/boot-launch-v3.json");

    fn manifest() -> Manifest {
        serde_json::from_slice(MANIFEST).unwrap()
    }

    #[test]
    fn published_bytes_digest_and_strict_schema() {
        let manifest = manifest();
        assert_eq!(manifest.canonical_bytes().unwrap(), MANIFEST);
        assert_eq!(manifest.digest().unwrap(), DIGEST.trim());
        // Incoming field order and whitespace do not affect the digest.
        let pretty = serde_json::to_vec_pretty(&manifest).unwrap();
        assert_ne!(pretty, MANIFEST);
        let reread: Manifest = serde_json::from_slice(&pretty).unwrap();
        assert_eq!(reread.digest().unwrap(), DIGEST.trim());
        let text = std::str::from_utf8(MANIFEST).unwrap();
        for (from, to) in [
            (
                "\"toolVersions\":{",
                "\"toolVersions\":{\"mkfsExt4\":\"bad\",",
            ),
            ("\"version\":3", "\"version\":3,\"extra\":1"),
            // The 0.9 bundle's second channel is not part of this contract.
            ("\"version\":3", "\"version\":3,\"dataVsockPort\":1025"),
        ] {
            let changed = text.replace(from, to);
            assert_ne!(changed, text);
            assert!(serde_json::from_str::<Manifest>(&changed).is_err(), "{to}");
        }
        for (from, to) in [
            ("\"version\":3", "\"version\":2"),
            ("\"protocol\":2", "\"protocol\":1"),
            ("\"agentVsockPort\":1024", "\"agentVsockPort\":1025"),
            ("\"mkfsExt4\":", "\"mkfs\":"),
        ] {
            let changed = text.replace(from, to);
            assert_ne!(changed, text);
            let changed: Manifest = serde_json::from_str(&changed).unwrap();
            assert!(changed.validate().is_err(), "{to}");
        }
    }

    #[test]
    fn command_line_tokens_and_arm64_bound() {
        let mut manifest = manifest();
        let root = "root=/dev/vda rootfstype=erofs ro";
        for bad in [
            "".to_owned(),
            "ro".to_owned(),
            "root=/dev/vda rootfstype=erofs".to_owned(),
            "root=/dev/vda ro".to_owned(),
            "rootfstype=erofs ro".to_owned(),
            root.replace("vda", "vdb"),
            root.replace("erofs", "ext4"),
            format!("{root} ro"),
            format!("{root} rw"),
            format!("{root} root=/dev/vdb"),
            format!("root=/dev/vdb {root}"),
            format!("{root} rootfstype=ext4"),
            format!("{root} -- x"),
            format!("{root} \"x\""),
            format!("{root} 'x'"),
            format!("{root} canaveral.launch=x"),
            format!("{root} unicode-é"),
            format!("{root}\n"),
            format!("{root}\tx"),
        ] {
            manifest.command_line = bad.clone();
            assert!(manifest.digest().is_err(), "{bad:?}");
        }
        let padding = "a".repeat(1993 - root.len() - 1);
        manifest.command_line = format!("{root} {padding}");
        assert!(manifest.validate().is_ok());
        let full = format!("{} canaveral.launch={}", manifest.command_line, Uuid::max());
        assert_eq!(full.len() + 1, 2048);
        manifest.command_line.push('a');
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn artifacts_need_a_digest_and_stay_inside_the_bundle() {
        let artifact = |path: &str, sha256: &str, size| Artifact {
            path: path.into(),
            sha256: sha256.into(),
            size,
        };
        let digest = "a".repeat(64);
        assert!(artifact("boot/Image", &digest, 1).validate().is_ok());
        for path in [
            "",
            "/kernel",
            "../kernel",
            "kernel/../image",
            "a//b",
            "a/./b",
            "a\\b",
            "é",
        ] {
            assert!(artifact(path, &digest, 1).validate().is_err(), "{path}");
        }
        assert!(artifact("Image", "REQUIRED", 1).validate().is_err());
        assert!(artifact("Image", &digest, 0).validate().is_err());
    }

    #[test]
    fn launch_is_bound_to_its_manifest_and_workspace() {
        let launch = Launch::parse(LAUNCH).unwrap();
        // The node writes exactly what the guest parses.
        let round = Launch::parse(&launch.to_bytes().unwrap()).unwrap();
        assert_eq!(round.target, launch.target);
        type Change = fn(&mut Launch);
        let changes: [(&str, Change); 9] = [
            ("manifest", |l| {
                let pin = "mke2fs other".to_owned();
                l.manifest.tool_versions.insert("mkfsExt4".into(), pin);
            }),
            ("digest", |l| l.bundle_digest = "0".repeat(64)),
            ("version", |l| l.version = 2),
            ("target", |l| l.target = Uuid::nil()),
            ("attempt", |l| l.boot_attempt = Uuid::nil()),
            ("medium serial", |l| {
                l.workspace.serial = launch_serial(l.boot_attempt);
            }),
            ("serial", |l| l.workspace.serial = "A".repeat(20)),
            ("alignment", |l| l.workspace.bytes += 1),
            ("size", |l| l.workspace.bytes = MIN_WORKSPACE_BYTES - 4096),
        ];
        for (name, change) in changes {
            let mut changed = launch.clone();
            change(&mut changed);
            assert!(changed.to_bytes().is_err(), "{name}");
            let bytes = serde_json::to_vec(&changed).unwrap();
            assert!(Launch::parse(&bytes).is_err(), "{name}");
        }
        let mut oversized = LAUNCH.to_vec();
        oversized.resize(MAX_LAUNCH_BYTES + 1, b' ');
        assert!(Launch::parse(&oversized).is_err());
        // A 0.9 launch does not decode.
        let legacy = std::str::from_utf8(LAUNCH)
            .unwrap()
            .replace("\"version\":3,\"target\"", "\"version\":2,\"lease\"");
        assert_ne!(legacy.as_bytes(), LAUNCH);
        assert!(Launch::parse(legacy.as_bytes()).is_err());
    }

    #[test]
    fn boot_attempt_needs_one_canonical_nonce() {
        let id = Uuid::from_u128(0x123);
        let line = format!("ro canaveral.launch={id}");
        assert_eq!(boot_attempt(&format!("{line}\n")).unwrap(), id);
        assert_eq!(launch_serial(id), "00000000000000000000");
        for bad in [
            "ro".to_owned(),
            format!("{line} canaveral.launch={id}"),
            format!("ro canaveral.launch={}", Uuid::nil()),
            format!("ro canaveral.launch={}", id.simple()),
            "ro canaveral.launch=x".to_owned(),
        ] {
            assert!(boot_attempt(&bad).is_err(), "{bad}");
        }
    }
}
