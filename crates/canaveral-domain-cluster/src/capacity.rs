use crate::{ErrorCode, HostRole, NodeInventory, NodeState, Version, WorkloadKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Limit on ordinary reservations per node: every reservation that is not a
/// failover claim. Failover claims are exempt and never refused for a slot,
/// so the work of one fencing commit, which clears every reservation and
/// assignment index of the fenced node, is bounded by this number plus the
/// failover claims that fit the node's free permanent budget and failover
/// reserve, not by a fixed count.
pub const MAX_NODE_RESERVATIONS: usize = 1_024;
pub const MAX_API_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resources {
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
    pub gpu_memory_bytes: u64,
}

impl Resources {
    fn components(self) -> [u64; 4] {
        [
            self.cpu_millicores,
            self.memory_bytes,
            self.disk_bytes,
            self.gpu_memory_bytes,
        ]
    }

    fn from_components(
        [cpu_millicores, memory_bytes, disk_bytes, gpu_memory_bytes]: [u64; 4],
    ) -> Self {
        Self {
            cpu_millicores,
            memory_bytes,
            disk_bytes,
            gpu_memory_bytes,
        }
    }

    /// The component-wise saturating sum. Named for what it does rather than
    /// as `std::ops::Add`, which would hide the saturation.
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, rhs: Self) -> Self {
        let lhs = self.components();
        let rhs = rhs.components();
        Self::from_components(std::array::from_fn(|i| lhs[i].saturating_add(rhs[i])))
    }

    pub fn shortage(self, limit: Self) -> Option<ErrorCode> {
        self.components()
            .into_iter()
            .zip(limit.components())
            .zip([
                ErrorCode::InsufficientCpu,
                ErrorCode::InsufficientMemory,
                ErrorCode::InsufficientDisk,
                ErrorCode::InsufficientGpuMemory,
            ])
            .find_map(|((needed, available), error)| (needed > available).then_some(error))
    }

    pub fn component_max(self, other: Self) -> Self {
        let lhs = self.components();
        let rhs = other.components();
        Self::from_components(std::array::from_fn(|i| lhs[i].max(rhs[i])))
    }

    pub fn component_min(self, other: Self) -> Self {
        let lhs = self.components();
        let rhs = other.components();
        Self::from_components(std::array::from_fn(|i| lhs[i].min(rhs[i])))
    }

    pub fn saturating_subtract(self, rhs: Self) -> Self {
        let lhs = self.components();
        let rhs = rhs.components();
        Self::from_components(std::array::from_fn(|i| lhs[i].saturating_sub(rhs[i])))
    }

    pub fn subtract(self, rhs: Self) -> Result<Self, ErrorCode> {
        if rhs.shortage(self).is_some() {
            return Err(ErrorCode::InvalidRequest);
        }
        let lhs = self.components();
        let rhs = rhs.components();
        Ok(Self::from_components(std::array::from_fn(|i| {
            lhs[i] - rhs[i]
        })))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeBudgets {
    pub permanent: Resources,
    pub ephemeral: Resources,
    pub headroom: Resources,
    pub failover_reserve: Option<Resources>,
    #[serde(default, skip_serializing_if = "volume_contribution_disabled")]
    pub volume_bytes: u64,
}

fn volume_contribution_disabled(bytes: &u64) -> bool {
    *bytes == 0
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeUsage {
    pub ledger_revision: Version,
    pub permanent: BucketUsage,
    pub ephemeral: BucketUsage,
    pub headroom: Resources,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BucketUsage {
    pub configured: Resources,
    pub reserved: Resources,
    pub free: Resources,
}

impl BucketUsage {
    fn new(configured: Resources, reserved: Resources) -> Self {
        Self {
            configured,
            reserved,
            free: configured.saturating_subtract(reserved),
        }
    }
}

impl NodeBudgets {
    pub fn validate(self, capacity: Resources) -> Result<(), ErrorCode> {
        if self.volume_bytes > capacity.disk_bytes.min(MAX_API_INTEGER) {
            return Err(ErrorCode::BudgetDiskExceeded);
        }
        if self
            .failover_reserve
            .unwrap_or_default()
            .shortage(self.ephemeral)
            .is_some()
        {
            return Err(ErrorCode::InvalidFailoverReserve);
        }
        let total = self.permanent.add(self.ephemeral).add(self.headroom);
        total
            .shortage(capacity.min_wire_limit())
            .map_or(Ok(()), |code| {
                Err(match code {
                    ErrorCode::InsufficientCpu => ErrorCode::BudgetCpuExceeded,
                    ErrorCode::InsufficientMemory => ErrorCode::BudgetMemoryExceeded,
                    ErrorCode::InsufficientDisk => ErrorCode::BudgetDiskExceeded,
                    _ => ErrorCode::BudgetGpuMemoryExceeded,
                })
            })
    }
}

impl Resources {
    pub fn min_wire_limit(self) -> Self {
        Self::from_components(self.components().map(|value| value.min(MAX_API_INTEGER)))
    }
}

impl NodeInventory {
    pub fn capacity(&self) -> Resources {
        Resources {
            cpu_millicores: u64::from(self.logical_cpus) * 1_000,
            memory_bytes: self.memory_bytes,
            disk_bytes: self.disk.as_ref().map_or(0, |disk| disk.total_bytes),
            gpu_memory_bytes: self.gpu_memory_bytes.unwrap_or_default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    Permanent,
    Ephemeral,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservationRequest {
    pub workload_id: Uuid,
    pub organisation_id: Option<Uuid>,
    pub workload_kind: WorkloadKind,
    pub preemptible: bool,
    pub bucket: Bucket,
    pub architecture: String,
    pub role: HostRole,
    pub resources: Resources,
    /// Explicit portion of a permanent reservation charged to the ephemeral reserve.
    pub borrowed: Resources,
    /// Stored provenance: the reservation is a failover claim admitted by a
    /// committed `Assign`. Only a non-preemptible permanent reservation can be
    /// one, and only a failover claim may borrow from the reserve; see
    /// [`Self::check_shape`]. Counting against [`MAX_NODE_RESERVATIONS`]
    /// reads this field, never a caller's argument.
    pub failover: bool,
}

impl ReservationRequest {
    /// The one rule for what may be a failover claim, shared by placement
    /// requests, direct admission and snapshot install.
    pub fn check_failover_claim(
        failover: bool,
        bucket: Bucket,
        preemptible: bool,
    ) -> Result<(), ErrorCode> {
        if failover && (bucket != Bucket::Permanent || preemptible) {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }

    /// Checks a stored or proposed reservation's shape: a failover claim is
    /// permanent and non-preemptible, only a failover claim borrows, and
    /// the borrowed part fits the reservation.
    pub fn check_shape(&self) -> Result<(), ErrorCode> {
        Self::check_failover_claim(self.failover, self.bucket, self.preemptible)?;
        if (self.preemptible && self.bucket != Bucket::Ephemeral)
            || (!self.failover && self.borrowed != Resources::default())
            || self.resources == Resources::default()
            || self.borrowed.shortage(self.resources).is_some()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapacityLedger {
    pub revision: Version,
    pub reservations: BTreeMap<Uuid, ReservationRequest>,
    pub volume_copies: BTreeMap<Uuid, u64>,
}

/// Why [`CapacityLedger::check_stored`] refuses a ledger read back from
/// storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoredLedgerFault {
    /// A reservation is keyed by another workload or has an invalid shape.
    InvalidReservation,
    /// The ledger holds more than [`MAX_NODE_RESERVATIONS`] ordinary
    /// reservations.
    OverLimit,
}

impl Default for CapacityLedger {
    fn default() -> Self {
        Self {
            revision: 1,
            reservations: BTreeMap::new(),
            volume_copies: BTreeMap::new(),
        }
    }
}

impl CapacityLedger {
    /// Whether any volume copy is charged to this ledger.
    pub fn has_volume_copies(&self) -> bool {
        !self.volume_copies.is_empty()
    }

    pub fn volume_bytes(&self) -> u64 {
        self.volume_copies
            .values()
            .fold(0u64, |total, bytes| total.saturating_add(*bytes))
    }

    pub fn compute_capacity(&self, mut capacity: Resources) -> Resources {
        capacity.disk_bytes = capacity.disk_bytes.saturating_sub(self.volume_bytes());
        capacity
    }

    pub fn usage_summary(&self, budgets: NodeBudgets) -> NodeUsage {
        let (permanent, ephemeral, _) = self.usage();
        NodeUsage {
            ledger_revision: self.revision,
            permanent: BucketUsage::new(budgets.permanent, permanent),
            ephemeral: BucketUsage::new(budgets.ephemeral, ephemeral),
            headroom: budgets.headroom,
        }
    }

    /// Returns permanent, ephemeral and borrowed usage. A failover claim's
    /// borrowed part counts as ephemeral until that reservation is released.
    /// This is the one place that decides it: whether borrowed reserve should
    /// be reclassified as permanent capacity before release is still open.
    pub fn usage(&self) -> (Resources, Resources, Resources) {
        self.reservations.values().fold(
            (
                Resources::default(),
                Resources::default(),
                Resources::default(),
            ),
            |(permanent, ephemeral, borrowed), item| match item.bucket {
                Bucket::Permanent => (
                    permanent.add(
                        item.resources
                            .subtract(item.borrowed)
                            .expect("validated allocation"),
                    ),
                    ephemeral.add(item.borrowed),
                    borrowed.add(item.borrowed),
                ),
                Bucket::Ephemeral => (permanent, ephemeral.add(item.resources), borrowed),
            },
        )
    }

    pub fn preemptible_usage(&self) -> Resources {
        self.reservations
            .values()
            .filter(|item| item.bucket == Bucket::Ephemeral && item.preemptible)
            .fold(Resources::default(), |total, item| {
                total.add(item.resources)
            })
    }

    pub fn non_preemptible_usage(&self) -> Resources {
        self.reservations
            .values()
            .filter(|item| item.bucket == Bucket::Ephemeral && !item.preemptible)
            .fold(Resources::default(), |total, item| {
                total.add(item.resources)
            })
    }

    /// Only preemptible environments may occupy the failover reserve (owner
    /// decision, 10 December 2026). In every resource dimension, non-preemptible
    /// ephemeral usage must stay within the ephemeral budget minus the reserve,
    /// so no non-preemptible environment holds reserve capacity that a
    /// failover claim needs; at worst the claim preempts preemptible ones.
    /// Unlike other budget reductions, a budget change that breaks this is
    /// refused rather than left
    /// over-committed, because non-preemptible usage only shrinks at deadlines.
    pub fn check_reserve_cap(&self, budgets: NodeBudgets) -> Result<(), ErrorCode> {
        let cap = budgets
            .ephemeral
            .saturating_subtract(budgets.failover_reserve.unwrap_or_default());
        match self.non_preemptible_usage().shortage(cap) {
            Some(_) => Err(ErrorCode::FailoverReserveOccupied),
            None => Ok(()),
        }
    }

    fn check_usage(&self, budgets: NodeBudgets, capacity: Resources) -> Result<(), ErrorCode> {
        let (permanent, ephemeral, borrowed) = self.usage();
        self.check_totals(budgets, capacity, permanent, ephemeral, borrowed)
    }

    pub fn check_totals(
        &self,
        budgets: NodeBudgets,
        capacity: Resources,
        permanent: Resources,
        ephemeral: Resources,
        borrowed: Resources,
    ) -> Result<(), ErrorCode> {
        if self.volume_bytes() > budgets.volume_bytes.min(capacity.disk_bytes) {
            return Err(ErrorCode::VolumeContribution);
        }
        let capacity = self.compute_capacity(capacity);
        if borrowed
            .shortage(budgets.failover_reserve.unwrap_or_default())
            .is_some()
        {
            return Err(ErrorCode::InsufficientFailoverReserve);
        }
        self.check_reserve_cap(budgets)?;
        permanent
            .shortage(budgets.permanent)
            .or_else(|| ephemeral.shortage(budgets.ephemeral))
            .or_else(|| {
                permanent
                    .add(ephemeral)
                    .add(budgets.headroom)
                    .shortage(capacity.min_wire_limit())
            })
            .map_or(Ok(()), Err)
    }

    pub fn over_committed(&self, budgets: NodeBudgets, capacity: Resources) -> bool {
        self.check_usage(budgets, capacity).is_err()
    }

    /// Reservations that are not failover claims, by stored provenance.
    /// Checks a ledger read back from storage, such as a snapshot row.
    /// Admission never writes more ordinary reservations than the limit, so a
    /// stored ledger cannot hold more. Failover claims are exempt; their
    /// stored provenance must have a claim's shape, so an ordinary
    /// reservation cannot be relabelled to escape the count.
    pub fn check_stored(&self) -> Result<(), StoredLedgerFault> {
        if self.reservations.iter().any(|(workload, reservation)| {
            *workload != reservation.workload_id || reservation.check_shape().is_err()
        }) {
            return Err(StoredLedgerFault::InvalidReservation);
        }
        if self.ordinary_reservations() > MAX_NODE_RESERVATIONS {
            return Err(StoredLedgerFault::OverLimit);
        }
        Ok(())
    }

    pub fn ordinary_reservations(&self) -> usize {
        self.reservations
            .values()
            .filter(|item| !item.failover)
            .count()
    }

    /// Owner decision, 10 December 2026: a failover claim is never refused
    /// for lack of a slot. Every other reservation, preemptible or not,
    /// stops at [`MAX_NODE_RESERVATIONS`] ordinary reservations; failover
    /// claims on the node do not count toward that.
    pub fn check_reservation_limit(&self, failover: bool) -> Result<(), ErrorCode> {
        if !failover && self.ordinary_reservations() >= MAX_NODE_RESERVATIONS {
            return Err(ErrorCode::ReservationLimitExceeded);
        }
        Ok(())
    }

    /// Only the committed `Assign` admits through here. `request.failover`
    /// is checked against the claim rule in [`ReservationRequest::check_shape`]
    /// before it can exempt the request from the reservation limit.
    pub fn reserve(
        &mut self,
        node: &crate::Node,
        expected_revision: Version,
        request: ReservationRequest,
    ) -> Result<(), ErrorCode> {
        if self.revision != expected_revision {
            return Err(ErrorCode::VersionConflict);
        }
        if node.cluster.state != NodeState::Active {
            return Err(ErrorCode::NodeNotActive);
        }
        if self.reservations.contains_key(&request.workload_id) {
            return Err(ErrorCode::AlreadyExists);
        }
        request.check_shape()?;
        self.check_reservation_limit(request.failover)?;
        if request.architecture != node.inventory.architecture {
            return Err(ErrorCode::ArchitectureMismatch);
        }
        if !node.cluster.roles.host.contains(&request.role) {
            return Err(ErrorCode::NoRole);
        }
        let revision = self.revision.checked_add(1).ok_or(ErrorCode::Internal)?;
        let workload_id = request.workload_id;
        self.reservations.insert(workload_id, request);
        if let Err(error) = self.check_usage(node.cluster.budgets, node.inventory.capacity()) {
            self.reservations.remove(&workload_id);
            return Err(error);
        }
        self.revision = revision;
        Ok(())
    }

    pub fn release(
        &mut self,
        workload_id: Uuid,
        expected_revision: Version,
    ) -> Result<(), ErrorCode> {
        if self.revision != expected_revision {
            return Err(ErrorCode::VersionConflict);
        }
        if self.reservations.contains_key(&workload_id) {
            let revision = self.revision.checked_add(1).ok_or(ErrorCode::Internal)?;
            self.reservations.remove(&workload_id);
            self.revision = revision;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reservation(id: u128, failover: bool) -> ReservationRequest {
        ReservationRequest {
            workload_id: Uuid::from_u128(id),
            organisation_id: None,
            workload_kind: WorkloadKind::General,
            preemptible: false,
            bucket: Bucket::Permanent,
            architecture: "aarch64".into(),
            role: HostRole::Vm,
            resources: Resources {
                cpu_millicores: 1,
                ..Resources::default()
            },
            borrowed: Resources::default(),
            failover,
        }
    }

    fn ledger(ordinary: usize, claims: usize) -> CapacityLedger {
        let mut ledger = CapacityLedger::default();
        for index in 0..ordinary + claims {
            let entry = reservation(index as u128 + 1, index >= ordinary);
            ledger.reservations.insert(entry.workload_id, entry);
        }
        ledger
    }

    #[test]
    fn stored_ledger_accepts_the_limit_and_exempts_failover_claims() {
        assert_eq!(CapacityLedger::default().check_stored(), Ok(()));
        assert_eq!(ledger(MAX_NODE_RESERVATIONS, 3).check_stored(), Ok(()));
    }

    #[test]
    fn stored_ledger_over_the_limit_is_refused() {
        assert_eq!(
            ledger(MAX_NODE_RESERVATIONS + 1, 0).check_stored(),
            Err(StoredLedgerFault::OverLimit)
        );
    }

    #[test]
    fn stored_ledger_with_an_invalid_reservation_is_refused() {
        // Filed under another workload's id.
        let mut misfiled = ledger(1, 0);
        let entry = misfiled.reservations.pop_last().unwrap().1;
        misfiled.reservations.insert(Uuid::from_u128(99), entry);
        assert_eq!(
            misfiled.check_stored(),
            Err(StoredLedgerFault::InvalidReservation)
        );
        // An ordinary reservation relabelled as a failover claim.
        let mut relabelled = ledger(1, 0);
        let entry = relabelled.reservations.values_mut().next().unwrap();
        entry.bucket = Bucket::Ephemeral;
        entry.failover = true;
        assert_eq!(
            relabelled.check_stored(),
            Err(StoredLedgerFault::InvalidReservation)
        );
        // An empty reservation has no valid shape.
        let mut empty = ledger(1, 0);
        empty.reservations.values_mut().next().unwrap().resources = Resources::default();
        assert_eq!(
            empty.check_stored(),
            Err(StoredLedgerFault::InvalidReservation)
        );
    }
}
