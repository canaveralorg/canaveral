use crate::SqliteStore;
use canaveral_domain::persistence::{
    installation_epoch, lab_loss_timing, loss_timing_profile, node_row, protected_host_liveness,
    protected_host_loss,
};
use canaveral_domain::{
    LossTimingProfile, NodeActor, NodeState, ProtectedHostLiveness, ProtectedHostLoss,
    StorageResult, StoreError,
};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug)]
pub struct ProtectedHostObservation {
    pub node: NodeActor,
    pub execution: Uuid,
    pub liveness: ProtectedHostLiveness,
    pub host_only: bool,
    pub profile_covers_inventory: bool,
    pub loss_recorded: bool,
    pub authority_closed: bool,
}

#[derive(Default)]
struct HostInventory {
    active: Option<Uuid>,
    missing_bounds: bool,
}

impl SqliteStore {
    /// Read the current protected hosts and profile from a single applied
    /// snapshot. The detector proves leadership on writes and binds each
    /// update to the exact observation read here.
    pub async fn loss_detector_state(
        &self,
    ) -> StorageResult<(
        Vec<ProtectedHostObservation>,
        Option<LossTimingProfile>,
        bool,
    )> {
        let marker = self.marker();
        self.database
            .snapshot(move |rows| {
                let epoch = installation_epoch(rows)?;
                if epoch != marker.epoch {
                    return Err(StoreError::Corrupt);
                }
                let profile = loss_timing_profile(rows)?;
                let mut hosts = BTreeMap::<NodeActor, HostInventory>::new();
                rows.visit_lease_inventory(|ledger| {
                    let execution = ledger.admission().execution;
                    let host = hosts.entry(execution.node).or_default();
                    let same_epoch = execution.epoch == epoch
                        && execution.installation_id == marker.installation_id;
                    if same_epoch && !ledger.retired() {
                        host.active.get_or_insert(execution.execution_generation);
                    }
                    host.missing_bounds |= !same_epoch
                        || profile.as_ref().is_none_or(|profile| {
                            !profile
                                .executions
                                .contains_key(&execution.execution_generation)
                        });
                    Ok(true)
                })?;
                let mut observations = Vec::new();
                for (node, host) in hosts {
                    let Some(execution) = host.active else {
                        continue;
                    };
                    let Some(row) = node_row(rows, node.node_id)?.filter(|row| {
                        row.cluster.incarnation == node.incarnation
                            && row.cluster.state == NodeState::Active
                    }) else {
                        continue;
                    };
                    let loss = protected_host_loss(rows, node)?;
                    observations.push(ProtectedHostObservation {
                        node,
                        execution,
                        liveness: protected_host_liveness(rows, node)?,
                        host_only: !row.cluster.roles.control && !row.cluster.roles.host.is_empty(),
                        profile_covers_inventory: !host.missing_bounds,
                        loss_recorded: loss.is_some(),
                        authority_closed: loss.is_some_and(|loss| loss.closes_authority()),
                    });
                }
                Ok((observations, profile, lab_loss_timing(rows)?))
            })
            .await
    }

    /// Read the immutable failover policy committed at installation bootstrap.
    pub async fn protected_host_failover(&self) -> StorageResult<bool> {
        self.database
            .snapshot(|rows| canaveral_domain::persistence::protected_host_failover(rows))
            .await
    }

    /// Read the immutable lab mode committed by installation bootstrap.
    pub async fn lab_loss_timing(&self) -> StorageResult<bool> {
        self.database.snapshot(|rows| lab_loss_timing(rows)).await
    }

    /// The inert loss record remains readable after the host's admissions retire.
    pub async fn recorded_protected_host_loss(
        &self,
        node: NodeActor,
    ) -> StorageResult<Option<ProtectedHostLoss>> {
        self.database
            .snapshot(move |rows| protected_host_loss(rows, node))
            .await
    }
}
