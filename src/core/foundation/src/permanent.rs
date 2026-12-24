use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermanentKind {
    Vm,
    Service,
    Route,
}

impl PermanentKind {
    pub const fn path(self) -> &'static str {
        match self {
            Self::Vm => "vms",
            Self::Service => "services",
            Self::Route => "routes",
        }
    }
}

use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageRef {
    pub id: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeRef {
    pub id: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRef {
    pub id: Uuid,
}

pub fn attachments(volumes: &[VolumeRef], secrets: &[SecretRef]) -> bool {
    attachment_ids(volumes.iter().map(|value| value.id), secrets)
}

/// Shared bounds for guest-specific volume references and secrets.
pub fn attachment_ids(
    mut volumes: impl ExactSizeIterator<Item = Uuid>,
    secrets: &[SecretRef],
) -> bool {
    volumes.len() <= 8
        && secrets.len() <= 8
        && volumes.all(|id| !id.is_nil())
        && secrets.iter().all(|value| !value.id.is_nil())
}

pub fn architecture(value: &str) -> bool {
    matches!(value, "aarch64" | "x86_64")
}

pub fn label(value: &str) -> bool {
    (1..=63).contains(&value.len())
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermanentState {
    Desired,
    Deleting,
}
