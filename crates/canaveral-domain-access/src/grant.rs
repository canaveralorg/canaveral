//! The typed target grant: what a capability caller has proved, and the key
//! its sessions, advertisements and sockets are admitted under.

use canaveral_domain_environment::{LeaseScope, LeaseTarget};

use canaveral_domain_foundation::NodeActor;

use canaveral_domain_identity::Verifier;
use uuid::Uuid;

/// The identity capability access is granted for. Capability targets are
/// lease-only in this release; other kinds of target are added here when the
/// contract admits them, so matches outside this crate must stay open.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum TargetKey {
    Lease(LeaseScope),
}

impl TargetKey {
    pub fn organisation(self) -> Uuid {
        match self {
            Self::Lease(scope) => scope.project.organisation_id,
        }
    }
}

/// Proof presented by the control role and revalidated against committed
/// state by the host.
#[derive(Clone, Copy, Debug)]
pub struct TargetGrant {
    pub target: LeaseTarget,
    pub key: TargetKey,
    pub verifier: Verifier,
}

impl TargetGrant {
    /// The grant a lease key proves for its exact target.
    pub fn lease(target: LeaseTarget, verifier: Verifier) -> Self {
        Self {
            target,
            key: TargetKey::Lease(target.scope),
            verifier,
        }
    }

    pub fn organisation(&self) -> Uuid {
        self.key.organisation()
    }

    /// The non-reusable generation of the target environment: its lease ID.
    pub fn generation(&self) -> Uuid {
        match self.key {
            TargetKey::Lease(scope) => scope.lease_id,
        }
    }

    /// The node incarnation the grant is bound to.
    pub fn node(&self) -> NodeActor {
        self.target.node
    }
}
