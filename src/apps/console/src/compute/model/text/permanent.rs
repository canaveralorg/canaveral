//! What the screens of permanent resources share: the choice of a project,
//! a resource's state, who manages it, its conditions and replicas, and the
//! dialogs that manage, delete or edit one as JSON.

use canaveral_sdk::types::{
    PermanentCondition, PermanentConditionType, PermanentManager, PermanentReplicaReport,
    PermanentReplicaState, PermanentResourceAmounts, PermanentState, PlacementBlockReason,
    ResourceAmounts,
};

use super::nodes;

pub const ORGANISATION: &str = "Organisation";
pub const PROJECT: &str = "Project";
pub const NO_ORGANISATION: &str =
    "You are not a member of any organisation, so there is no project to show.";
pub const LOADING_PROJECTS: &str = "Loading projects…";
pub const NO_PROJECT: &str = "This organisation has no project that you can see.";

pub const OPEN: &str = "Open";
pub const CREATE: &str = "Create";
pub const NEW_JSON: &str = "New from JSON";
pub const EDIT: &str = "Edit";
pub const EDIT_JSON: &str = "Edit as JSON";
pub const SAVE: &str = "Save";
pub const SPEC_JSON: &str = "Spec, as JSON";
pub const NEW_JSON_INTRO: &str = "Paste the spec as the command canaveral permanent create takes it in a file. A field that this Console does not know is refused, as the command refuses it.";
pub const EDIT_JSON_INTRO: &str = "This is the spec as the installation sent it, with every field. What you save replaces it, as canaveral permanent edit does.";
pub const MANAGE: &str = "Change management";
pub const MANAGE_TITLE: &str = "Change who manages it";
pub const MANAGE_INTRO: &str = "A resource that a stack manages refuses direct changes. Releasing it lets people and programs change it directly again.";
pub const MANAGED_BY_CHOICE: &str = "Managed by";
pub const DIRECT: &str = "Direct changes";
pub const STACK: &str = "A stack";
pub const STACK_ID: &str = "Stack ID (for a stack)";
pub const MANAGE_SUBMIT: &str = "Change";
pub const DELETE: &str = "Delete";
pub const DELETE_SUBMIT: &str = "Delete";

pub const STATE: &str = "State";
pub const MANAGED_BY: &str = "Managed by";
pub const DRIFT: &str = "Drift";
pub const VERSION: &str = "Version";
pub const GENERATION: &str = "Generation";
pub const ID: &str = "ID";
pub const CONDITIONS: &str = "Conditions";
pub const NO_CONDITIONS: &str = "None";
pub const REPLICAS: &str = "Replicas";
pub const NOT_REPORTED: &str = "Not reported yet";

/// The words of a resource's state.
pub fn state(state: &PermanentState) -> String {
    match state {
        PermanentState::Desired => "Desired".into(),
        PermanentState::Deleting => "Being deleted".into(),
        PermanentState::Unknown(other) => format!("Other state ({other})"),
    }
}

/// Who manages a resource, or what drifted from it.
pub fn manager(manager: &PermanentManager) -> String {
    match manager {
        PermanentManager::Direct(_) => "Direct changes".into(),
        PermanentManager::Stack(stack) => format!("Stack {}", stack.id),
        PermanentManager::Gitops(gitops) => format!("GitOps source {}", gitops.id),
        PermanentManager::Terraform(terraform) => format!("Terraform state {}", terraform.id),
    }
}

/// Why the installation cannot place a workload.
pub fn block_reason(reason: &PlacementBlockReason) -> String {
    use PlacementBlockReason::*;
    let text = match reason {
        NoEligibleHost => "no node can take it",
        TenancyNotDedicated => "it needs a node of its own, and none is dedicated",
        PlatformUnsupported => "no node runs its platform",
        RoleMissing => "no node has the host role it needs",
        HostJoining => "the node is still joining",
        HostRemoved => "the node was removed",
        HostFenced => "the node is fenced",
        HostDraining => "the node is draining",
        HostNotEnrolled => "the node is not enrolled",
        MeshAdmissionMissing => "the node is not admitted to the mesh",
        ProjectNetworkPoolExhausted => "the project's network addresses are used up",
        ProjectHostSlicesExhausted => "the project's network slices on nodes are used up",
        ProjectHostAddressesExhausted => "the project's addresses on the node are used up",
        HostProjectNetworkLimit => "the node holds as many project networks as it may",
        ProjectNetworkCleanupPending => {
            "the project's network on the node is still being cleaned up"
        }
        VolumeHostMismatch => "its volumes are on another node",
        CapacityHeld => "the capacity it needs is held",
        ArchitectureMismatch => "no node has its architecture",
        InsufficientBudget => "no node has enough of its budget free",
        ImageSourceNotAllowed => "its image source is not allowed",
        ImagesUnresolved => "its images are not resolved yet",
        VolumeUnavailable => "a volume it needs is unavailable",
        Unknown(other) => return format!("a reason this Console does not know ({other})"),
    };
    text.into()
}

/// One condition of a resource, in a sentence.
pub fn condition(condition: &PermanentCondition) -> String {
    use PermanentConditionType::*;
    let what = match &condition.r#type {
        PlacementBlocked => {
            return format!(
                "Placement blocked: {}.",
                block_reason(&PlacementBlockReason::from(condition.reason.as_str()))
            )
        }
        ReferenceUnresolved => "A reference is not resolved",
        VolumeNotReady => "A volume is not ready",
        VolumeWriterBusy => "A volume is in use by another writer",
        VolumeDetachHeld => "A volume is still held by its old node",
        PublicationPending => "Its publication is pending",
        ReadinessPending => "Its readiness is pending",
        NotReady => "Not ready",
        HostUncertain => "Its node's state is uncertain",
        ManagementDrift => "It drifted from its manager",
        DeletionPending => "Its deletion is pending",
        ScalingDown => "Scaling down",
        Unknown(other) => return format!("Condition {other}: {}.", condition.reason),
    };
    match &condition.message {
        Some(message) => format!("{what} ({}): {message}.", condition.reason),
        None => format!("{what} ({}).", condition.reason),
    }
}

/// The conditions of a resource, or that it has none.
pub fn conditions(conditions: &[PermanentCondition]) -> String {
    if conditions.is_empty() {
        return NO_CONDITIONS.into();
    }
    conditions
        .iter()
        .map(condition)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The first reason the installation cannot place a resource, if any.
pub fn placement_blocked(conditions: &[PermanentCondition]) -> Option<String> {
    conditions
        .iter()
        .find(|condition| condition.r#type == PermanentConditionType::PlacementBlocked)
        .map(|condition| {
            format!(
                "placement blocked, {}",
                block_reason(&PlacementBlockReason::from(condition.reason.as_str()))
            )
        })
}

fn replica_state(state: &PermanentReplicaState) -> String {
    match state {
        PermanentReplicaState::Starting => "starting".into(),
        PermanentReplicaState::Ready => "ready".into(),
        PermanentReplicaState::NotReady => "not ready".into(),
        PermanentReplicaState::Stopped => "stopped".into(),
        PermanentReplicaState::Uncertain => "uncertain".into(),
        PermanentReplicaState::Unknown(other) => format!("in another state ({other})"),
    }
}

/// What the nodes report of the replicas, one sentence each.
pub fn replicas(observed: &[PermanentReplicaReport]) -> String {
    if observed.is_empty() {
        return NOT_REPORTED.into();
    }
    observed
        .iter()
        .map(|report| {
            format!(
                "Replica {} is {}, after {} restarts.",
                report.replica,
                replica_state(&report.state),
                report.restarts
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Where a resource's placement stands, for its row: blocked, what its
/// replicas report, or nothing reported yet.
pub fn placement(conditions: &[PermanentCondition], observed: &[PermanentReplicaReport]) -> String {
    if let Some(blocked) = placement_blocked(conditions) {
        return blocked;
    }
    match observed.first() {
        Some(report) => format!("reported {}", replica_state(&report.state)),
        None => "not reported yet".into(),
    }
}

/// Amounts of CPU, memory, disk and GPU memory.
pub fn amounts(amounts: &PermanentResourceAmounts) -> String {
    nodes::amounts(&ResourceAmounts {
        cpu_millicores: amounts.cpu_millicores,
        memory_bytes: amounts.memory_bytes,
        disk_bytes: amounts.disk_bytes,
        gpu_memory_bytes: amounts.gpu_memory_bytes,
    })
}

pub fn edit_name(name: &str) -> String {
    format!("Edit {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_and_block_reasons_are_worded() {
        let blocked = PermanentCondition {
            choices: None,
            message: None,
            reason: "insufficient_budget".into(),
            r#type: PermanentConditionType::PlacementBlocked,
        };
        assert_eq!(
            condition(&blocked),
            "Placement blocked: no node has enough of its budget free."
        );
        assert_eq!(
            placement_blocked(std::slice::from_ref(&blocked)).as_deref(),
            Some("placement blocked, no node has enough of its budget free")
        );
        let later = PermanentCondition {
            reason: "later_reason".into(),
            ..blocked.clone()
        };
        assert!(condition(&later).contains("later_reason"));
        let drift = PermanentCondition {
            message: Some("edited outside its stack".into()),
            reason: "manager_mismatch".into(),
            r#type: PermanentConditionType::ManagementDrift,
            choices: None,
        };
        assert_eq!(
            condition(&drift),
            "It drifted from its manager (manager_mismatch): edited outside its stack."
        );
        assert_eq!(conditions(&[]), NO_CONDITIONS);
        assert_eq!(
            state(&PermanentState::Unknown("paused".into())),
            "Other state (paused)"
        );
    }
}
