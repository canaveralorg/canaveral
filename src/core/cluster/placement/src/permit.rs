//! Cluster's execution-permit contract: the permit a node holds to run one
//! replica of a permanent workload, the work it names and the stable slot
//! identity a reservation is taken under.

use crate::{Fingerprint, NodeActor, Object, ProtectedExecution, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermanentProtection {
    #[default]
    Local,
    FailoverProtected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentWork {
    pub object: Object,
    pub replica: u16,
    pub permit: ReportPermit,
}

impl PermanentWork {
    pub fn node(self) -> NodeActor {
        self.permit.node
    }
    pub fn generation(self) -> Version {
        self.permit.generation
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportPermit {
    pub id: Version,
    pub reservation_revision: Option<Version>,
    pub protection: PermanentProtection,
    pub node: NodeActor,
    pub generation: Version,
}

/// Stable reservation identity for one project resource and replica slot.
/// The reconciler reuses the slot across desired generations. The ID is a
/// version 8 UUID, so apply can recognise a slot identity and refuse an
/// `Assign` that reserves one without naming its live slot.
pub fn permanent_assignment(object: Object, replica: u16) -> Uuid {
    // All fields in Object and the slot are infallibly JSON serializable.
    let bytes = serde_json::to_vec(&("permanent-replica-v1", object, replica))
        .expect("reservation identity");
    uuid::Builder::from_custom_bytes(
        Fingerprint::of(&bytes).bytes()[..16]
            .try_into()
            .expect("fixed length"),
    )
    .into_uuid()
}

use crate::Timestamp;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermanentHold {
    Create,
    Start,
    Stop,
    Destroy,
    Observe,
}

impl PermanentHold {
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Create => "execution_create_indeterminate",
            Self::Start => "execution_start_indeterminate",
            Self::Stop => "execution_stop_indeterminate",
            Self::Destroy => "execution_destroy_indeterminate",
            Self::Observe => "execution_observation_indeterminate",
        }
    }

    /// A remote start hold whose host accepted the launch but never
    /// confirmed a start.
    pub const LAUNCH_UNCONFIRMED: &'static str = "execution_launch_unconfirmed";
    /// A remote start hold whose host reported a start and then stopped
    /// confirming that it still supervises the replica.
    pub const SUPERVISION_LOST: &'static str = "execution_supervision_lost";

    /// Whether a condition reason names a start hold. Remote start holds
    /// stored before the two remote reasons existed carry the generic start
    /// reason, which a local start hold still uses.
    pub fn is_start_reason(reason: &str) -> bool {
        [
            Self::Start.reason(),
            Self::LAUNCH_UNCONFIRMED,
            Self::SUPERVISION_LOST,
        ]
        .contains(&reason)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermanentResolution {
    Running,
    Stopped,
    Absent,
    Operator,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PermanentRunUpdate {
    Track {
        retiring: bool,
    },
    MarkDispatched {
        operation_id: Uuid,
        unstarted: bool,
    },
    Hold(PermanentHold),
    Resolve(PermanentResolution),
    Observe(PermanentObservation),
    /// The supervised VM owner irreversibly abandoned this exact start before dispatch.
    AbandonVmStart {
        execution: ProtectedExecution,
        /// Older committed commands did not carry the start challenge.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_challenge: Option<u64>,
    },
    Cleaned,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentRun {
    pub work: PermanentWork,
    pub retiring: bool,
    pub first_dispatch: Option<Uuid>,
    pub hold: Option<PermanentHold>,
    pub resolution: Option<PermanentResolution>,
    pub sample: Option<PermanentObservation>,
    pub exit: Option<PermanentExit>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentObservation {
    pub sequence: Version,
    pub exits: u32,
    pub restarts: u32,
    pub state: PermanentObservationState,
    /// A known absence or stop outside initial creation is uncertain unless
    /// it matches an accepted exit or a retiring permit.
    pub uncertain_if_live: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PermanentObservationState {
    Running {
        ready: bool,
    },
    Stopped,
    Absent,
    Exited {
        container: Option<u16>,
        failed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending_hold: Option<PermanentHold>,
    },
    Indeterminate {
        reason: PermanentHold,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentExit {
    pub count: u32,
    pub observed_at: Timestamp,
    pub restart: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentRestart {
    pub generation: Version,
    /// Exit attempts accumulated across permits at this generation.
    #[serde(default)]
    pub attempts: u32,
    /// None means the policy suppresses another execution at this generation.
    pub retry_at: Option<Timestamp>,
}

/// Immutable identity of a committed declarative reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentReservation {
    pub object: Object,
    pub replica: u16,
    pub generation: Version,
    pub node: NodeActor,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Collection, PermanentKind, ProjectScope};

    #[test]
    fn vm_reservation_matches_the_phase1_evidence_selector() {
        let object = Object {
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(1),
                    project_id: Uuid::from_u128(2),
                },
                resource_kind: PermanentKind::Vm,
            },
            id: Uuid::from_u128(3),
        };
        assert_eq!(
            permanent_assignment(object, 0).to_string(),
            "1043aab4-5602-8f4d-b139-8d0258f454fa"
        );
    }
}
