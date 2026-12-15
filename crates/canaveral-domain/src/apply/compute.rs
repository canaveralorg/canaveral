//! The Compute owner's apply checks for virtual machines.
//!
//! `crate::apply::compute` is distinct from the VM spec module
//! `crate::compute`.

use crate::apply::*;

/// Whether `work` is the current, committed and placed VM replica that a
/// protected lease may bind to: the node's runnable permit, the exact
/// reservation at the permit's generation and reservation revision, the
/// project's live resource at that generation and ready volumes. VMs pin no
/// service images, so no image or registry check applies.
pub(crate) fn committed_vm_work(
    reader: &impl Reader,
    node: &Node,
    project: ProjectScope,
    work: PermanentWork,
) -> StorageResult<bool> {
    if node.id != work.node().node_id {
        return Ok(false);
    }
    let check = || -> Decision<bool> {
        let view = permanent::execution(
            reader,
            Identity::Node(work.node()),
            work.object,
            work.replica,
        )?;
        Ok(view.runnable
            && view.permit == Some(work.permit)
            && view.reservation
                == Some(PermanentReservation {
                    object: work.object,
                    replica: work.replica,
                    generation: work.generation(),
                    node: work.node(),
                })
            && view.reservation_revision == work.permit.reservation_revision
            && view.resource.project == project
            && view.resource.state != PermanentState::Deleting
            && view.resource.generation == work.generation()
            && view.volumes.access == VolumeAccess::Ready)
    };
    match check() {
        Ok(result) => Ok(result),
        Err(Failure::Rejected(_)) => Ok(false),
        Err(Failure::Store(error)) => Err(error),
    }
}

/// Declares a Compute key over one by-kind [`RecordKey`] variant. The field
/// is private and only [`VmView`] builds one, from an object it has checked
/// is a virtual machine, so a staged Compute key always names a VM.
macro_rules! vm_key {
    ($(#[$doc:meta])* $name:ident($($field:ident: $inner:ty),+) => $variant:ident, $value:ty, $record:ident) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(in crate::apply) struct $name($($inner),+);

        impl OwnedKey for $name {
            const OWNER: Owner = Owner::Compute;
            type Value = Option<$value>;

            fn record_key(&self) -> RecordKey {
                let Self($($field),+) = *self;
                RecordKey::$variant($($field),+)
            }

            fn decode(record: Record) -> StorageResult<Self::Value> {
                match record {
                    Record::$record(value) => Ok(Some(value)),
                    _ => Err(StoreError::Corrupt),
                }
            }

            fn encode(value: Self::Value) -> Record {
                value.map_or(Record::Pruned, Record::$record)
            }
        }
    };
}

vm_key!(
    /// The runs tracked for a virtual machine.
    VmRunsKey(object: Object) => PermanentRuns, Vec<PermanentRun>, PermanentRuns
);
vm_key!(
    /// The exit restart state of one VM replica slot.
    VmRestartKey(object: Object, replica: u16) => PermanentRestart, PermanentRestart, PermanentRestart
);
vm_key!(
    /// A virtual machine's protection class.
    VmProtectionKey(object: Object) => PermanentProtection, PermanentProtection, PermanentProtection
);

/// Compute's typed staging port for one virtual machine's by-kind records:
/// its tracked runs, its replicas' restart state and its protection class.
/// It is built only for a VM object, so it cannot stage another kind's rows;
/// the generic permanent flow keeps writing those.
#[derive(Clone, Copy, Debug)]
pub(in crate::apply) struct VmView {
    object: Object,
}

impl VmView {
    /// The view of `object`, or `None` when it is not a virtual machine.
    pub(in crate::apply) fn of(object: Object) -> Option<Self> {
        matches!(
            object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Vm,
                ..
            }
        )
        .then_some(Self { object })
    }

    /// Stages the VM's tracked runs; `None` prunes them.
    pub(in crate::apply) fn runs(self, runs: Option<Vec<PermanentRun>>) -> Staged {
        Staged::new(VmRunsKey(self.object), runs)
    }

    /// Stages one replica's restart state; `None` prunes it.
    pub(in crate::apply) fn restart(
        self,
        replica: u16,
        restart: Option<PermanentRestart>,
    ) -> Staged {
        Staged::new(VmRestartKey(self.object, replica), restart)
    }

    /// Stages the VM's protection class; `None` prunes it.
    pub(in crate::apply) fn protection(self, protection: Option<PermanentProtection>) -> Staged {
        Staged::new(VmProtectionKey(self.object), protection)
    }
}

/// Whether a VM exit restarts. A VM has one workload and restarts on every
/// exit (the `always` policy); an exit that names a container is not a VM
/// exit and is refused, as before.
pub(in crate::apply) fn vm_exit_restarts(container: Option<u16>) -> Decision<bool> {
    match container {
        None => Ok(true),
        Some(_) => Err(ErrorCode::InvalidRequest.into()),
    }
}

#[cfg(test)]
#[path = "compute_tests.rs"]
mod compute_tests;
