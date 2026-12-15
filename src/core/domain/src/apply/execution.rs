//! Composition of the binding facts Cluster's protected-execution admission
//! asks for. Cluster owns the lease checks; Compute answers for VM work and
//! Container for service work, so Cluster depends on neither.

use crate::apply::*;
use crate::cluster_records::ExecutionBindings;

/// The composed binding facts: Compute's committed VM work and Container's
/// committed service work, with Environment's quota fact for its registry
/// gate.
pub(crate) struct Bindings;

impl ExecutionBindings for Bindings {
    fn committed_vm(
        &self,
        reader: &dyn Reader,
        node: &Node,
        project: ProjectScope,
        work: PermanentWork,
    ) -> StorageResult<bool> {
        compute::committed_vm_work(&reader, node, project, work)
    }

    fn committed_container(
        &self,
        reader: &dyn Reader,
        node: &Node,
        project: ProjectScope,
        work: PermanentWork,
        launch: Fingerprint,
    ) -> StorageResult<bool> {
        committed_container_work(&reader, node, project, work, launch)
    }
}
