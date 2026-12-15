//! Which execution owner drives a permanent workload's local run.

use canaveral_domain::PermanentKind;

/// The owner whose kind-specific rules apply to a local run. Compute owns
/// virtual machines and Container owns services. Routes have no local run:
/// ingress owns them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ExecutionOwner {
    Compute,
    Container,
}

impl ExecutionOwner {
    pub(super) fn of(kind: PermanentKind) -> Option<Self> {
        match kind {
            PermanentKind::Vm => Some(Self::Compute),
            PermanentKind::Service => Some(Self::Container),
            PermanentKind::Route => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_permanent_kind_maps_to_its_execution_owner() {
        assert_eq!(
            ExecutionOwner::of(PermanentKind::Vm),
            Some(ExecutionOwner::Compute)
        );
        assert_eq!(
            ExecutionOwner::of(PermanentKind::Service),
            Some(ExecutionOwner::Container)
        );
        assert_eq!(ExecutionOwner::of(PermanentKind::Route), None);
    }
}
