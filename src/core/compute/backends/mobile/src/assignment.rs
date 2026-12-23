//! What a caller asks for, what a host offers and what the drivers report.
use crate::error::refuse;
use crate::store::Binding;
use crate::{Code, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arch {
    Arm64,
    Amd64,
}

/// What separates a device from its host and from other devices. Whoever offers, places or
/// reports a device has to show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IsolationClass {
    /// A virtual machine, cut off from the host's loopback services.
    Isolated,
    /// Ordinary processes of the host's own account, with its files and network. For
    /// trusted code only.
    SharedHost,
}

/// A device definition names exact SDK identifiers; nothing is resolved or defaulted.
pub trait Device: Clone + PartialEq + Serialize {
    const KIND: &'static str;
    const ISOLATION: IsolationClass;
    fn validate(&self, arch: Arch) -> Result<()>;
}

/// Identifiers reach tool arguments, so a leading dash or a separator is never allowed.
fn identifier(value: &str) -> Result<&str> {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_.;:-".contains(c);
    if value.is_empty() || value.len() > 200 || value.starts_with('-') || !value.chars().all(safe) {
        return refuse(Code::InvalidSpec, "Invalid SDK identifier.");
    }
    Ok(value)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AndroidDevice {
    /// For example `system-images;android-36;google_apis_playstore;arm64-v8a`.
    pub system_image: String,
    /// A device profile of `avdmanager`, for example `pixel_8`.
    pub profile: String,
}

impl Device for AndroidDevice {
    const KIND: &'static str = "android";
    const ISOLATION: IsolationClass = IsolationClass::Isolated;
    fn validate(&self, arch: Arch) -> Result<()> {
        identifier(&self.profile)?;
        let parts: Vec<&str> = identifier(&self.system_image)?.split(';').collect();
        let abi = match arch {
            Arch::Arm64 => "arm64-v8a",
            Arch::Amd64 => "x86_64",
        };
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let tag = |text: &str| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        };
        match parts[..] {
            ["system-images", api, kind, image_abi]
                if api.strip_prefix("android-").is_some_and(digits)
                    && tag(kind)
                    && image_abi == abi =>
            {
                Ok(())
            }
            _ => refuse(
                Code::InvalidSpec,
                "The Android system image must be a full identifier for this architecture.",
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IosDevice {
    /// For example `com.apple.CoreSimulator.SimRuntime.iOS-27-2`.
    pub runtime: String,
    /// For example `com.apple.CoreSimulator.SimDeviceType.iPhone-17e`.
    pub device_type: String,
}

impl Device for IosDevice {
    const KIND: &'static str = "ios";
    const ISOLATION: IsolationClass = IsolationClass::SharedHost;
    fn validate(&self, _: Arch) -> Result<()> {
        let kind =
            identifier(&self.device_type)?.strip_prefix("com.apple.CoreSimulator.SimDeviceType.");
        if identifier(&self.runtime)?.starts_with("com.apple.CoreSimulator.SimRuntime.iOS-")
            && kind.is_some_and(|kind| kind.starts_with("iPhone-") || kind.starts_with("iPad-"))
        {
            return Ok(());
        }
        refuse(
            Code::InvalidSpec,
            "Use full iOS runtime and iPhone or iPad device type identifiers.",
        )
    }
}

/// The emulator enforces these. For a simulator they only reserve capacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Resources {
    pub cpu: u32,
    pub memory_mib: u32,
    pub disk_gib: u32,
}

impl Resources {
    fn validate(&self) -> Result<()> {
        let bounded = |value: u32, maximum: u32| (1..=maximum).contains(&value);
        if bounded(self.cpu, 1024)
            && bounded(self.memory_mib, 1 << 30)
            && bounded(self.disk_gib, 1 << 30)
        {
            return Ok(());
        }
        refuse(Code::InvalidSpec, "Device resources are out of range.")
    }
}

/// One immutable placement of one device on this host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment<D> {
    pub machine_id: Uuid,
    /// The one lease this device is for. Neither id is ever used again.
    pub lease: Uuid,
    /// Opaque identity of the placement (project, request and generation). It is compared,
    /// never interpreted. It must not contain a secret, because it is stored as given.
    pub context: String,
    pub arch: Arch,
    pub device: D,
    pub resources: Resources,
}

impl<D: Device> Assignment<D> {
    /// The AVD or simulator name, which is also how the process table names the device.
    pub fn device_name(&self) -> String {
        format!("cvm-{}", self.machine_id)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.context.len() > 1024 {
            return refuse(Code::InvalidSpec, "The placement context is too long.");
        }
        self.resources.validate()?;
        self.device.validate(self.arch)
    }

    /// Everything that must stay the same for storage to belong to this assignment.
    pub(crate) fn binding(&self, runtime: Value) -> Binding {
        Binding::new(
            self.machine_id,
            json!({
                "version": 2, "kind": D::KIND, "id": self.machine_id, "lease": self.lease,
                "context": self.context, "arch": self.arch, "device": self.device,
                "resources": self.resources, "runtime": runtime,
            }),
        )
    }
}

/// A configured device and whether this host can run it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer<D> {
    pub device: D,
    pub arch: Arch,
    pub isolation: IsolationClass,
    /// Why it cannot run. `None` means that it can.
    pub missing: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desired {
    Running,
    /// Final. The assignment is fenced for good, also when nothing was started yet.
    Stopped,
}

/// How the lease ended. A device is removed only for an ended lease, so there is no value
/// for one that is still current.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ended {
    Released,
    Expired,
    Preempted,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    /// Every readiness check passed for this boot. Only now may a consumer use the device.
    Ready,
    Stopping,
    /// Positively proven stopped.
    Stopped,
    /// The lease cannot get this device any more. It is never relaunched.
    Failed,
    /// Records contradict each other. An operator has to look.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub phase: Phase,
    pub isolation: IsolationClass,
    /// Access has ended for good, also when the stop is not proven yet.
    pub fenced: bool,
    pub detail: String,
}

impl Report {
    pub(crate) fn new<D: Device>(phase: Phase, detail: impl Into<String>) -> Self {
        Self {
            phase,
            isolation: D::ISOLATION,
            fenced: false,
            detail: detail.into(),
        }
    }

    pub(crate) fn fenced<D: Device>(phase: Phase, detail: impl Into<String>) -> Self {
        Self {
            fenced: true,
            ..Self::new::<D>(phase, detail)
        }
    }
}

/// Finds the offer for exactly this device.
pub(crate) fn offered<'a, D: Device + 'a>(
    mut offers: impl Iterator<Item = (&'a D, Arch)>,
    wanted: &Assignment<D>,
) -> Result<()> {
    if offers.any(|(device, arch)| *device == wanted.device && arch == wanted.arch) {
        return Ok(());
    }
    refuse(
        Code::NotOffered,
        "This host does not offer leases of exactly this device.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn android(image: &str, profile: &str) -> AndroidDevice {
        AndroidDevice {
            system_image: image.into(),
            profile: profile.into(),
        }
    }

    #[test]
    fn android_images_are_exact_and_match_the_architecture() {
        let arm = "system-images;android-36;google_apis_playstore;arm64-v8a";
        assert!(android(arm, "pixel_8").validate(Arch::Arm64).is_ok());
        assert!(android(arm, "pixel_8").validate(Arch::Amd64).is_err());
        let intel = "system-images;android-36;default;x86_64";
        assert!(android(intel, "pixel_8").validate(Arch::Amd64).is_ok());
        for (image, profile) in [
            ("system-images;android-36;google_apis", "pixel_8"),
            ("system-images;android-;default;arm64-v8a", "pixel_8"),
            ("system-images;android-36x;default;arm64-v8a", "pixel_8"),
            ("system-images;android-36;;arm64-v8a", "pixel_8"),
            ("system-images;android-36;a;arm64-v8a;b", "pixel_8"),
            ("platforms;android-36;default;arm64-v8a", "pixel_8"),
            ("-x", "pixel_8"),
            (arm, ""),
            (arm, "--force"),
            (arm, "pixel 8"),
            (arm, "../pixel"),
            (arm, "pixel\n8"),
        ] {
            let error = android(image, profile).validate(Arch::Arm64).unwrap_err();
            assert_eq!(error.code, Code::InvalidSpec, "{image} {profile}");
        }
    }

    #[test]
    fn ios_devices_use_full_identifiers() {
        let device = |runtime: &str, kind: &str| IosDevice {
            runtime: runtime.into(),
            device_type: kind.into(),
        };
        let runtime = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
        let kind = "com.apple.CoreSimulator.SimDeviceType.iPhone-17e";
        assert!(device(runtime, kind).validate(Arch::Arm64).is_ok());
        for (runtime, kind) in [
            ("iOS 27.2", kind),
            ("com.apple.CoreSimulator.SimRuntime.watchOS-27", kind),
            (runtime, "iPhone 17e"),
            (runtime, "com.apple.CoreSimulator.SimDeviceType.iPhone/17"),
        ] {
            assert!(device(runtime, kind).validate(Arch::Arm64).is_err());
        }
    }

    #[test]
    fn definitions_refuse_unknown_fields() {
        let extra = json!({ "runtime": "r", "deviceType": "d", "udid": "x" });
        assert!(serde_json::from_value::<IosDevice>(extra).is_err());
    }

    #[test]
    fn the_binding_covers_every_placement_fact() {
        let base = Assignment {
            machine_id: Uuid::new_v4(),
            lease: Uuid::new_v4(),
            context: "a".into(),
            arch: Arch::Arm64,
            device: android("system-images;android-36;default;arm64-v8a", "pixel_8"),
            resources: Resources {
                cpu: 2,
                memory_mib: 4096,
                disk_gib: 12,
            },
        };
        let print = |a: &Assignment<AndroidDevice>| a.binding(json!({})).fingerprint;
        let mut changed = vec![base.clone(); 5];
        changed[0].context = "b".into();
        changed[1].device.profile = "pixel_9".into();
        changed[2].resources.disk_gib = 13;
        changed[3].lease = Uuid::new_v4();
        changed[4].arch = Arch::Amd64;
        for other in &changed {
            assert_ne!(print(&base), print(other));
        }
        assert_ne!(
            print(&base),
            base.binding(json!({ "sdk": "/other" })).fingerprint
        );
        for resources in [
            Resources {
                cpu: 0,
                ..base.resources
            },
            Resources {
                cpu: 1025,
                ..base.resources
            },
            Resources {
                disk_gib: 0,
                ..base.resources
            },
        ] {
            let bad = Assignment {
                resources,
                ..base.clone()
            };
            assert_eq!(bad.validate().unwrap_err().code, Code::InvalidSpec);
        }
    }
}
