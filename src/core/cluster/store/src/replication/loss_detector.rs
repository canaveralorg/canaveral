use crate::SqliteStore;
use canaveral_domain::persistence::{loss_timing_profile, node_row, protected_host_liveness};
use canaveral_domain::{
    LossTimingProfile, NodeActor, NodeState, ProtectedHostLiveness, StorageResult, LEASE_EPOCH,
};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug)]
pub struct ProtectedHostObservation {
    pub node: NodeActor,
    pub execution: Uuid,
    pub liveness: ProtectedHostLiveness,
}

impl SqliteStore {
    /// Read the current protected hosts and profile from a single applied
    /// snapshot. The detector proves leadership on writes and binds each
    /// update to the exact observation read here.
    pub async fn loss_detector_state(
        &self,
    ) -> StorageResult<(Vec<ProtectedHostObservation>, Option<LossTimingProfile>)> {
        let installation = self.identity().installation_id;
        self.database
            .snapshot(move |rows| {
                let mut hosts = BTreeMap::new();
                rows.visit_lease_inventory(|ledger| {
                    let execution = ledger.admission().execution;
                    if !ledger.retired()
                        && execution.epoch == LEASE_EPOCH
                        && execution.installation_id == installation
                    {
                        hosts
                            .entry(execution.node)
                            .or_insert(execution.execution_generation);
                    }
                    Ok(true)
                })?;
                let mut observations = Vec::with_capacity(hosts.len());
                for (node, execution) in hosts {
                    if node_row(rows, node.node_id)?.is_some_and(|row| {
                        row.cluster.incarnation == node.incarnation
                            && row.cluster.state == NodeState::Active
                    }) {
                        observations.push(ProtectedHostObservation {
                            node,
                            execution,
                            liveness: protected_host_liveness(rows, node)?,
                        });
                    }
                }
                Ok((observations, loss_timing_profile(rows)?))
            })
            .await
    }
}
