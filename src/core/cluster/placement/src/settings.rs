//! Shipped setting definitions. Existing join records and commands retain
//! their own wire types.

use crate::{ErrorCode, NodeBudgets, NodeRoles, Resources, MAX_API_INTEGER};
use std::{collections::BTreeSet, ops::RangeInclusive};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    ClusterOnly,
    ClusterAndMachine,
    ClusterAndProject,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unit {
    Unitless,
    MillicoresAndBytes,
    Days,
    Percent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Applies {
    OnNewJoin,
    Undecided,
}

#[derive(Clone, Copy)]
pub struct Metadata {
    pub key: &'static str,
    pub description: &'static str,
    pub unit: Unit,
    pub scope: Scope,
    pub applies: Applies,
}

pub struct Setting<T, Range> {
    pub metadata: Metadata,
    pub default: T,
    pub allowed: Range,
}

/// A control-role flag and any set of the recognized host roles.
pub struct JoinRoleChoices;

/// The existing cluster-level budget limits. Enrolment separately checks
/// the chosen budget against the joining machine's actual capacity.
pub struct JoinBudgetLimits {
    pub maximum: Resources,
}

impl JoinBudgetLimits {
    pub fn validate(&self, value: NodeBudgets) -> Result<(), ErrorCode> {
        value.validate(self.maximum)
    }
}

// Generate the CI inventory from the declarations so a newly added setting
// cannot be omitted from definition validation.
macro_rules! registry {
    ($($name:ident: $value:ty, $range:ty = $definition:expr;)+) => {
        $(pub const $name: Setting<$value, $range> = $definition;)+

        #[cfg(test)]
        fn definitions() -> impl IntoIterator<Item = (Metadata, bool)> {
            [$(($name.metadata, Accepts::accepts(&$name.allowed, &$name.default))),+]
        }
    };
}

const ZERO_RESOURCES: Resources = Resources {
    cpu_millicores: 0,
    memory_bytes: 0,
    disk_bytes: 0,
    gpu_memory_bytes: 0,
};

registry! {
    JOIN_ROLES: NodeRoles, JoinRoleChoices = Setting {
        metadata: Metadata {
            key: "machine_join.roles",
            description: "Roles given to a joining machine when its join token does not supply roles.",
            unit: Unit::Unitless,
            scope: Scope::ClusterOnly,
            applies: Applies::OnNewJoin,
        },
        default: NodeRoles { control: false, host: BTreeSet::new() },
        allowed: JoinRoleChoices,
    };
    JOIN_BUDGETS: NodeBudgets, JoinBudgetLimits = Setting {
        metadata: Metadata {
            key: "machine_join.budgets",
            description: "Capacity budgets given to a joining machine. CPU uses millicores and memory, disk and GPU memory use bytes.",
            unit: Unit::MillicoresAndBytes,
            scope: Scope::ClusterOnly,
            applies: Applies::OnNewJoin,
        },
        default: NodeBudgets {
            permanent: ZERO_RESOURCES,
            ephemeral: ZERO_RESOURCES,
            headroom: ZERO_RESOURCES,
            failover_reserve: None,
            volume_bytes: 0,
        },
        allowed: JoinBudgetLimits {
            maximum: Resources {
                cpu_millicores: MAX_API_INTEGER,
                memory_bytes: MAX_API_INTEGER,
                disk_bytes: MAX_API_INTEGER,
                gpu_memory_bytes: MAX_API_INTEGER,
            },
        },
    };
    PAUSED_MICROVM_RETENTION: u64, RangeInclusive<u64> = Setting {
        metadata: Metadata {
            key: "paused_microvm.retention",
            description: "How long a paused microVM is kept before it expires.",
            unit: Unit::Days,
            // Only a cluster value is specified until a narrower scope is decided.
            scope: Scope::ClusterOnly,
            applies: Applies::Undecided,
        },
        default: 14,
        // The value's domain only. Product limits for overrides are undecided.
        allowed: 0..=u64::MAX,
    };
    PAUSED_MICROVM_DISK_BUDGET: u8, RangeInclusive<u8> = Setting {
        metadata: Metadata {
            key: "paused_microvm.disk_budget",
            description: "Share of a machine's disk that all paused microVMs on it may use together.",
            unit: Unit::Percent,
            scope: Scope::ClusterAndMachine,
            applies: Applies::Undecided,
        },
        default: 20,
        // The mathematical range of a share of the whole disk.
        allowed: 0..=100,
    };
}

#[cfg(test)]
trait Accepts<T> {
    fn accepts(&self, value: &T) -> bool;
}

#[cfg(test)]
impl Accepts<NodeRoles> for JoinRoleChoices {
    fn accepts(&self, _: &NodeRoles) -> bool {
        true // NodeRoles already restricts values to the role flag and a set of HostRole.
    }
}

#[cfg(test)]
impl Accepts<NodeBudgets> for JoinBudgetLimits {
    fn accepts(&self, value: &NodeBudgets) -> bool {
        self.validate(*value).is_ok()
    }
}

#[cfg(test)]
impl<T: PartialOrd> Accepts<T> for RangeInclusive<T> {
    fn accepts(&self, value: &T) -> bool {
        self.contains(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(definitions: impl IntoIterator<Item = (Metadata, bool)>) -> Result<(), String> {
        let mut keys = BTreeSet::new();
        for (metadata, default_allowed) in definitions {
            let key = metadata.key;
            if key.is_empty() || key.chars().any(char::is_whitespace) || !keys.insert(key) {
                return Err(format!("invalid or duplicate setting key: {key:?}"));
            }
            if metadata.description.trim().is_empty() {
                return Err(format!("{key}: missing explanation"));
            }
            if !default_allowed {
                return Err(format!("{key}: default outside allowed values"));
            }
        }
        Ok(())
    }

    #[test]
    fn all_settings_have_valid_definitions() {
        validate(definitions()).unwrap();
        assert_eq!(PAUSED_MICROVM_RETENTION.default, 14);
        assert_eq!(PAUSED_MICROVM_DISK_BUDGET.default, 20);
    }

    #[test]
    fn invalid_definitions_are_refused() {
        let metadata = PAUSED_MICROVM_DISK_BUDGET.metadata;
        const MISSING_EXPLANATION: Metadata = Metadata {
            description: " ",
            ..PAUSED_MICROVM_DISK_BUDGET.metadata
        };
        assert!(validate([(metadata, true), (metadata, true)]).is_err());
        assert!(validate([(MISSING_EXPLANATION, true)]).is_err());
        assert!(validate([(metadata, PAUSED_MICROVM_DISK_BUDGET.allowed.accepts(&101))]).is_err());
        assert!(validate([(metadata, RangeInclusive::new(30, 10).accepts(&20))]).is_err());
    }
}
