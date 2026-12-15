//! Container-owned pieces of a local run: member indices and health probes.

use super::{AttachmentPort, ReconcileError, Reconciler, Result};
use crate::workload_host::{Execution, WorkloadDriver};
use canaveral_domain::{
    Applied, ErrorCode, Mutation, PermanentConfig, PermanentResource, Store, Version,
};

/// The index of a service member by name, for an exit report. `None` for a
/// workload that is not a service or a name it does not declare.
pub(super) fn container_index(resource: Option<&PermanentResource>, name: &str) -> Option<u16> {
    match resource.map(|resource| &resource.spec.workload) {
        Some(PermanentConfig::Service(service)) => service
            .containers
            .iter()
            .position(|item| item.name == name)
            .and_then(|index| u16::try_from(index).ok()),
        _ => None,
    }
}

impl<D: WorkloadDriver, A: AttachmentPort> Reconciler<D, A> {
    /// Probe a ready service's health checks and report each result.
    /// Returns whether a report changed the resource.
    pub(super) async fn report_probes(
        &mut self,
        store: &impl Store,
        execution: Execution,
        resource: Option<&PermanentResource>,
        version: Version,
    ) -> Result<bool> {
        let mut changed = false;
        let Some(PermanentConfig::Service(service)) =
            resource.map(|resource| &resource.spec.workload)
        else {
            return Ok(changed);
        };
        if !service
            .containers
            .iter()
            .any(|container| container.health_check.is_some())
        {
            return Ok(changed);
        }
        if let Ok(Ok(reports)) = tokio::time::timeout(
            self.driver_timeout,
            self.driver.probe_service(execution, service),
        )
        .await
        {
            if reports.len() > service.containers.len() {
                return Err(ReconcileError::Rejected(ErrorCode::InvalidRequest));
            }
            for report in reports {
                match self
                    .propose(
                        store,
                        Mutation::ReportServiceProbe {
                            work: execution,
                            report,
                        },
                        version,
                    )
                    .await
                {
                    Ok(Applied::Resource(_)) => changed = true,
                    Ok(_) | Err(ReconcileError::Rejected(ErrorCode::PermanentReportStale)) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(changed)
    }
}
