use crate::{Reader, Record, RecordKey, StorageResult, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::NodeActor;

/// A host incarnation's committed renewal observation and completed
/// five-second intervals of silence.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtectedHostLiveness {
    pub renewal_revision: u64,
    pub silent_intervals: u8,
}

impl ProtectedHostLiveness {
    pub fn suspect(self) -> bool {
        self.silent_intervals >= 3
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LossTimingProvenance {
    MeasuredNative,
    MeasuredLab,
    Unqualified,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionLossBounds {
    pub slow_host_ppm: u32,
    pub fast_controller_ppm: u32,
    pub stop_host_ns: u64,
    pub lost_host_ns: u64,
    pub initiation_real_ns: u64,
    pub controller_error_ns: u64,
}

/// Operator-supplied cluster configuration. Keys identify exact execution
/// generations, including retired admissions whose grant can still drain.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LossTimingProfile {
    pub version: u64,
    pub provenance: LossTimingProvenance,
    pub evidence: String,
    pub executions: BTreeMap<Uuid, ExecutionLossBounds>,
}

impl LossTimingProfile {
    pub fn valid(&self) -> bool {
        self.version > 0
            && !self.evidence.trim().is_empty()
            && self.evidence.len() <= 2048
            && !self.evidence.chars().any(char::is_control)
            && (self.provenance == LossTimingProvenance::Unqualified || !self.executions.is_empty())
            && self.executions.iter().all(|(id, bounds)| {
                !id.is_nil()
                    && (1..=1_000_000).contains(&bounds.slow_host_ppm)
                    && bounds.fast_controller_ppm >= 1_000_000
                    && bounds.stop_host_ns > 0
            })
    }
}

pub fn protected_host_liveness(
    reader: &dyn Reader,
    node: NodeActor,
) -> StorageResult<ProtectedHostLiveness> {
    match reader.get(&RecordKey::ProtectedHostLiveness(node))? {
        None => Ok(ProtectedHostLiveness::default()),
        Some(Record::ProtectedHostLiveness(value)) if value.silent_intervals <= 3 => Ok(value),
        _ => Err(StoreError::Corrupt),
    }
}

pub fn loss_timing_profile(reader: &dyn Reader) -> StorageResult<Option<LossTimingProfile>> {
    match reader.get(&RecordKey::LossTimingProfile)? {
        None => Ok(None),
        Some(Record::LossTimingProfile(value)) if value.valid() => Ok(Some(*value)),
        _ => Err(StoreError::Corrupt),
    }
}
