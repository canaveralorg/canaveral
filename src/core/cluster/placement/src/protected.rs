//! Cluster's protected-execution contract: the lease admission and renewal
//! a host presents, and the ledger Cluster keeps for each admitted
//! execution. The records and the checks that read them live in
//! `crate::cluster_records::protected`.
use crate::{ErrorCode, Fingerprint, NodeActor, PermanentWork, StorageResult, StoreError, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const INITIAL_EPOCH: u64 = 1;
// Compatibility name for host and daemon paths until they use the committed epoch.
pub use INITIAL_EPOCH as LEASE_EPOCH;
pub const LEASE_DURATION_NS: u64 = 90_000_000_000;
/// Longest prospective maintenance authority, measured from the original host request.
pub const MAX_MAINTENANCE_DURATION_NS: u64 = 3_600_000_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LeasePosition {
    pub term: u64,
    pub index: u64,
    pub leader: Uuid,
}

impl LeasePosition {
    /// Whether this names an applied position: a term, an index and a leader.
    pub fn is_valid(self) -> bool {
        self.term != 0 && self.index != 0 && !self.leader.is_nil()
    }

    /// Whether this is the position before the first applied entry.
    pub fn is_genesis(self) -> bool {
        self.term == 0 && self.index == 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtectedExecution {
    pub installation_id: Uuid,
    pub workload_id: Uuid,
    pub node: NodeActor,
    pub generation: Version,
    pub execution_generation: Uuid,
    pub epoch: u64,
    pub boot_origin: Uuid,
    pub supervisor_origin: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LeaseAdmission {
    pub execution: ProtectedExecution,
    pub binding: LeaseBinding,
    pub permit_id: Version,
    pub admission: LeasePosition,
    pub required_revocation: u64,
    pub roster: LeasePosition,
    pub voter_keys_digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LeaseBinding {
    Vm,
    /// `launch` is the domain's `container_launch_digest` of the committed spec
    /// and pinned images at the permit's generation.
    Container {
        work: PermanentWork,
        launch: Fingerprint,
    },
}

/// All fields of the canonical v1 request, with the applied authority
/// positions the controller must carry through commit and signing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LeaseRenewal {
    pub execution: ProtectedExecution,
    pub challenge: u64,
    pub sent_nanos: u64,
    pub roster: LeasePosition,
    pub voter_keys_digest: [u8; 32],
    pub duration_nanos: u64,
    pub term_floor: u64,
    pub permit_id: Version,
    pub admission: LeasePosition,
    pub required_revocation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LeaseLedger {
    admission: LeaseAdmission,
    retired: bool,
    last: Option<AcceptedRenewal>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AcceptedRenewal {
    challenge: u64,
    digest: Fingerprint,
    sent_nanos: u64,
    term: u64,
}

impl LeaseLedger {
    /// The live ledger of a new admission, with no renewal recorded.
    pub fn new(admission: LeaseAdmission) -> Self {
        Self {
            admission,
            retired: false,
            last: None,
        }
    }

    /// The admission this ledger was opened for.
    pub fn admission(&self) -> LeaseAdmission {
        self.admission
    }

    /// Whether the execution was retired. A retired ledger admits nothing.
    pub fn retired(&self) -> bool {
        self.retired
    }

    /// Whether a renewal was recorded on this ledger.
    pub fn renewed(&self) -> bool {
        self.last.is_some()
    }

    /// Whether a grant was recorded for a challenge other than the start.
    pub fn renewed_after_start(&self, start_challenge: u64) -> bool {
        self.last
            .is_some_and(|last| last.challenge != start_challenge)
    }

    /// Marks the execution retired.
    pub fn retire(&mut self) {
        self.retired = true;
    }

    /// Clears the retired mark, so a test can stage a ledger that an older
    /// release left live.
    #[cfg(any(test, feature = "testing"))]
    pub fn unretire(&mut self) {
        self.retired = false;
    }

    /// Records an accepted renewal at `term`, or the error code that refuses
    /// it. The digest of the canonical request detects a changed replay.
    pub fn record(
        mut self,
        request: &LeaseRenewal,
        term: u64,
    ) -> StorageResult<Result<Self, ErrorCode>> {
        if term == 0 || term < request.term_floor || term < request.admission.term {
            return Ok(Err(ErrorCode::InvalidRequest));
        }
        let contents = serde_json::to_vec(request).map_err(|_| StoreError::Corrupt)?;
        let digest = Fingerprint::of(&contents);
        if let Some(last) = self.last {
            if request.challenge == last.challenge && digest == last.digest && term == last.term {
                return Ok(Err(ErrorCode::AlreadyExists));
            }
            if term < last.term
                || request.challenge < last.challenge
                || (request.challenge == last.challenge && digest != last.digest)
                || (request.challenge > last.challenge && request.sent_nanos <= last.sent_nanos)
            {
                return Ok(Err(ErrorCode::OperationConflict));
            }
        }
        self.last = Some(AcceptedRenewal {
            challenge: request.challenge,
            digest,
            sent_nanos: request.sent_nanos,
            term,
        });
        Ok(Ok(self))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaseRefusal {
    UnsupportedEpoch,
    NotAdmitted,
    ExecutionMismatch,
    RosterMismatch,
    InvalidRequest,
    SharedContainerHost,
}
