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

pub(crate) fn protected_host_suspect(reader: &dyn Reader, node: NodeActor) -> StorageResult<bool> {
    Ok(protected_host_liveness(reader, node)?.suspect()
        && reader.has_active_protected_execution(node)?)
}

pub fn loss_timing_profile(reader: &dyn Reader) -> StorageResult<Option<LossTimingProfile>> {
    match reader.get(&RecordKey::LossTimingProfile)? {
        None => Ok(None),
        Some(Record::LossTimingProfile(value)) if value.valid() => Ok(Some(*value)),
        _ => Err(StoreError::Corrupt),
    }
}

/// Lab authority is fixed by the installation bootstrap. Older installations
/// and ordinary bootstraps have no lab marker.
pub fn lab_loss_timing(reader: &dyn Reader) -> StorageResult<bool> {
    match reader.get(&RecordKey::LabLossTiming)? {
        None => Ok(false),
        Some(Record::LabLossTiming) => Ok(true),
        _ => Err(StoreError::Corrupt),
    }
}

impl LossTimingProvenance {
    pub fn qualifies(self, lab: bool) -> bool {
        matches!(
            (self, lab),
            (Self::MeasuredNative, false) | (Self::MeasuredLab, true)
        )
    }
}

/// A decision record only. Its confirmation identity and operation survive
/// loss-log retention release and snapshot installation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtectedHostLoss {
    command: crate::Command,
    pub confirmation: crate::LeasePosition,
    pub provenance: LossTimingProvenance,
    pub evidence: String,
}

pub fn protected_host_loss(
    reader: &dyn Reader,
    node: NodeActor,
) -> StorageResult<Option<ProtectedHostLoss>> {
    match reader.get(&RecordKey::ProtectedHostLoss(node))? {
        None => Ok(None),
        Some(Record::ProtectedHostLoss(value)) => Ok(Some(*value)),
        _ => Err(StoreError::Corrupt),
    }
}

/// Detector IDs are derived from immutable commands so the same decision can
/// be submitted again after an election.
pub fn loss_detector_operation(mutation: &crate::Mutation) -> crate::Operation {
    let fingerprint =
        crate::Fingerprint::of(&serde_json::to_vec(mutation).expect("serializable mutation"));
    let id = Uuid::from_bytes(fingerprint.bytes()[..16].try_into().expect("fixed length"));
    crate::Operation { id, fingerprint }
}

fn bound_loss_operation(body: &crate::CommandV2) -> bool {
    body.actor == crate::Actor::Internal
        && body.at == 0
        && body.if_match.is_none()
        && body.operation.as_ref() == Some(&loss_detector_operation(&body.mutation))
}

pub fn lookup_protected_host_loss(
    reader: &dyn Reader,
    command: &crate::Command,
) -> StorageResult<Option<crate::Outcome>> {
    use crate::{Applied, Command, ErrorCode, Mutation};
    let Command::V2(body) = command;
    let Mutation::DeclareProtectedHostLost { node, .. } = body.mutation else {
        return Ok(None);
    };
    if !bound_loss_operation(body) {
        return Ok(Some(Applied::Rejected(ErrorCode::OperationConflict).into()));
    }
    Ok(protected_host_loss(reader, node)?.map(|record| {
        if record.command == *command {
            Applied::Empty.into()
        } else {
            Applied::Rejected(ErrorCode::OperationConflict).into()
        }
    }))
}

/// Check stable, replica-visible eligibility. The store separately checks the
/// exact Raft configuration, historical pins and all grant drain bounds.
pub fn protected_host_loss_target(
    reader: &dyn Reader,
    command: &crate::Command,
) -> StorageResult<bool> {
    use crate::{Command, Mutation, NodeState, LEASE_EPOCH};
    let Command::V2(body) = command;
    let Mutation::DeclareProtectedHostLost {
        node,
        execution,
        expected,
        profile_version,
    } = body.mutation
    else {
        return Ok(false);
    };
    let lab = lab_loss_timing(reader)?;
    Ok(bound_loss_operation(body)
        && expected.suspect()
        && protected_host_liveness(reader, node)? == expected
        && protected_host_loss(reader, node)?.is_none()
        && crate::persistence::node_row(reader, node.node_id)?.is_some_and(|row| {
            row.cluster.incarnation == node.incarnation
                && row.cluster.state == NodeState::Active
                && !row.cluster.roles.control
                && !row.cluster.roles.host.is_empty()
        })
        && super::lease_admission(reader, execution)?.is_some_and(|admission| {
            admission.execution.node == node && admission.execution.epoch == LEASE_EPOCH
        })
        && loss_timing_profile(reader)?.is_some_and(|profile| {
            profile.version == profile_version
                && profile.provenance.qualifies(lab)
                && profile.executions.contains_key(&execution)
        }))
}

/// Called only by the store adapter when applying a committed, classified
/// loss confirmation. This writes neither node state nor revocation authority.
pub fn record_protected_host_loss(
    transaction: &mut dyn crate::Transaction,
    command: &crate::Command,
    confirmation: crate::LeasePosition,
) -> StorageResult<crate::Outcome> {
    use crate::{Applied, Command, ErrorCode, Mutation};
    let Command::V2(body) = command;
    let Mutation::DeclareProtectedHostLost { node, .. } = body.mutation else {
        return Err(StoreError::Corrupt);
    };
    if let Some(outcome) = lookup_protected_host_loss(&*transaction, command)? {
        return Ok(outcome);
    }
    if !protected_host_loss_target(&*transaction, command)? {
        return Ok(Applied::Rejected(ErrorCode::InvalidRequest).into());
    }
    let profile = loss_timing_profile(&*transaction)?.ok_or(StoreError::Corrupt)?;
    transaction.put(
        RecordKey::ProtectedHostLoss(node),
        Record::ProtectedHostLoss(Box::new(ProtectedHostLoss {
            command: command.clone(),
            confirmation,
            provenance: profile.provenance,
            evidence: profile.evidence,
        })),
    )?;
    Ok(Applied::Empty.into())
}
