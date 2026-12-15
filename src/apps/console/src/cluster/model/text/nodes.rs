//! What the Nodes and Node screens say: the nodes, their capacity, their
//! configuration and the defaults for joining nodes.

use canaveral_sdk::types::{
    BucketUsage, Node, NodeBudgets, NodeDefaults, NodeInventoryPlatform, NodeRoles, NodeState,
    NodeTenancy, NodeUsage, ResourceAmounts,
};

use super::{super::format, NO, YES};

pub const LIST: &str = "Nodes";
pub const LOADING: &str = "Loading nodes…";
pub const EMPTY: &str = "No node has joined the installation yet.";
pub const LOADING_NODE: &str = "Loading the node…";
pub const LOADING_USAGE: &str = "Loading the capacity…";
pub const OPEN: &str = "Open";
pub const DETAILS_SECTION: &str = "Details";
pub const CAPACITY_SECTION: &str = "Capacity";
pub const CAPACITY_INTRO: &str =
    "Each budget beside what is reserved in it and what is free, at one revision of the ledger.";
pub const NONE: &str = "None";

/// What a person who is not an operator sees instead of the nodes.
pub fn operator_only() -> Vec<String> {
    vec![
        "Only an operator of the installation can see its nodes.".into(),
        "Ask the operator for what you need.".into(),
    ]
}

/// The name of the button that opens one node, for a screen reader.
pub fn open(name: &str) -> String {
    format!("Open node {name}")
}

pub fn state(state: &NodeState) -> &str {
    match state {
        NodeState::Joining => "Joining",
        NodeState::Active => "Active",
        NodeState::Removed => "Removed",
        // A state that this version does not know, as the API names it.
        other => other.as_str(),
    }
}

/// The roles of a node, such as "control, vm, container", or "None".
pub fn roles(roles: &NodeRoles) -> String {
    let entry = super::super::forms::roles_entry(roles);
    if entry.is_empty() {
        NONE.into()
    } else {
        entry
    }
}

/// What a row of the list says below the node's name.
pub fn row_detail(node: &Node) -> String {
    format!(
        "{} · {} · {}",
        state(&node.cluster.state),
        roles(&node.cluster.roles),
        node.inventory.architecture
    )
}

/// What a screen reader reads for a row of the list.
pub fn row_name(node: &Node) -> String {
    format!("{}, {}", node.name, row_detail(node))
}

fn yes_no(value: bool) -> String {
    if value { YES } else { NO }.into()
}

fn platform(platform: &NodeInventoryPlatform) -> &str {
    match platform {
        NodeInventoryPlatform::Macos => "macOS",
        NodeInventoryPlatform::Linux => "Linux",
        other => other.as_str(),
    }
}

fn tenancy(tenancy: &NodeTenancy) -> String {
    match tenancy {
        NodeTenancy::Shared(_) => "Shared by every organisation".into(),
        NodeTenancy::Dedicated(dedicated) => {
            format!("Dedicated to organisation {}", dedicated.organisation_id)
        }
    }
}

/// Resource amounts in a few words, such as "4 CPUs, 8.0 GiB memory, 100.0
/// GiB disk, 0 bytes GPU memory".
pub fn amounts(amounts: &ResourceAmounts) -> String {
    format!(
        "{}, {} memory, {} disk, {} GPU memory",
        format::cpu(amounts.cpu_millicores),
        format::bytes(amounts.memory_bytes),
        format::bytes(amounts.disk_bytes),
        format::bytes(amounts.gpu_memory_bytes)
    )
}

fn list(items: &[String]) -> String {
    if items.is_empty() {
        NONE.into()
    } else {
        items.join(", ")
    }
}

/// The budgets of a node or of the defaults, one field each.
pub fn budgets(budgets: &NodeBudgets) -> Vec<(&'static str, String)> {
    vec![
        ("Permanent budget", amounts(&budgets.permanent)),
        ("Ephemeral budget", amounts(&budgets.ephemeral)),
        ("Headroom", amounts(&budgets.headroom)),
        (
            "Failover reserve",
            match &budgets.failover_reserve {
                Some(Some(reserve)) => amounts(reserve),
                _ => NONE.into(),
            },
        ),
        (
            "Volume budget",
            budgets
                .volume_bytes
                .map_or_else(|| NONE.into(), format::bytes),
        ),
    ]
}

/// Every field of a node, with a plain label, in the order shown.
pub fn fields(node: &Node) -> Vec<(&'static str, String)> {
    let cluster = &node.cluster;
    let inventory = &node.inventory;
    let identity = &cluster.identity;
    let mut fields = vec![
        ("Name", node.name.clone()),
        ("Node ID", node.id.to_string()),
        ("State", state(&cluster.state).into()),
        ("Roles", roles(&cluster.roles)),
        ("Tenancy", tenancy(&cluster.tenancy)),
        ("Architecture", inventory.architecture.clone()),
        ("Platform", platform(&inventory.platform).into()),
        (
            "Operating system",
            match (&inventory.os_name, &inventory.os_version) {
                (Some(name), Some(version)) => format!("{name} {version}"),
                (Some(name), None) => name.clone(),
                _ => "Not reported".into(),
            },
        ),
        ("Logical CPUs", inventory.logical_cpus.to_string()),
        ("Memory", format::bytes(inventory.memory_bytes)),
        (
            "Disk",
            inventory.disk.as_ref().map_or_else(
                || "Not reported".into(),
                |disk| {
                    format!(
                        "{} free of {}",
                        format::bytes(disk.available_bytes),
                        format::bytes(disk.total_bytes)
                    )
                },
            ),
        ),
        (
            "GPU memory",
            inventory
                .gpu_memory_bytes
                .map_or_else(|| "Not reported".into(), format::bytes),
        ),
        (
            "Health",
            inventory.health.as_ref().map_or_else(
                || "Not reported".into(),
                |health| {
                    format!(
                        "{} on {}",
                        if health.healthy {
                            "Healthy"
                        } else {
                            "Unhealthy"
                        },
                        format::date(health.reported_at)
                    )
                },
            ),
        ),
        (
            "Virtualisation",
            inventory.virtualisation.as_ref().map_or_else(
                || "Not reported".into(),
                |virtualisation| {
                    let offered: Vec<String> = [
                        (virtualisation.kvm, "KVM"),
                        (virtualisation.apple_virtualization, "Apple Virtualization"),
                        (virtualisation.nested, "nested"),
                        (virtualisation.windows_uefi, "Windows UEFI"),
                        (virtualisation.windows_vtpm, "Windows vTPM"),
                    ]
                    .into_iter()
                    .filter(|(offered, _)| *offered == Some(true))
                    .map(|(_, name)| name.to_owned())
                    .collect();
                    list(&offered)
                },
            ),
        ),
        ("Inventory reported", format::date(inventory.reported_at)),
        ("Draining", yes_no(cluster.placement.draining)),
        ("Fenced", yes_no(cluster.placement.fenced)),
        ("Over-committed", yes_no(cluster.over_committed)),
        ("Reservation limit", cluster.reservation_limit.to_string()),
    ];
    fields.extend(budgets(&cluster.budgets));
    fields.extend([
        ("Mesh public key", identity.mesh_public_key.clone()),
        ("Endpoints", list(&identity.endpoints)),
        ("Identity revision", identity.revision.to_string()),
        (
            "Certificate fingerprint",
            identity
                .certificate_fingerprint
                .clone()
                .unwrap_or_else(|| NONE.into()),
        ),
        (
            "Certificate issuer",
            match &identity.certificate_issuer {
                Some(Some(issuer)) => {
                    format!(
                        "Node {}, authority {}",
                        issuer.node_id, issuer.ca_fingerprint
                    )
                }
                _ => NONE.into(),
            },
        ),
        (
            "Enrolment public key",
            identity
                .enrolment_public_key
                .clone()
                .unwrap_or_else(|| NONE.into()),
        ),
        (
            "Control authority",
            cluster
                .control_ca
                .as_ref()
                .map_or_else(|| NONE.into(), |ca| ca.fingerprint.clone()),
        ),
        (
            "Control set confirmed",
            cluster.control_set_confirmation.as_ref().map_or_else(
                || "Never".into(),
                |confirmation| format!("Entry {}, term {}", confirmation.index, confirmation.term),
            ),
        ),
        ("Joined", format::date(cluster.joined_at)),
        ("Created", format::date(node.created_at)),
        ("Updated", format::date(cluster.updated_at)),
        ("Version", node.version.to_string()),
        ("Incarnation", cluster.incarnation.to_string()),
        ("Ledger revision", cluster.ledger_revision.to_string()),
    ]);
    fields
}

/// One resource of a bucket: what is reserved of the budget, and what is
/// free.
fn use_of(reserved: String, configured: String, free: String) -> String {
    format!("{reserved} reserved of {configured}, {free} free")
}

fn bucket(prefix: Bucket, usage: &BucketUsage) -> [(&'static str, String); 4] {
    let (configured, reserved, free) = (&usage.configured, &usage.reserved, &usage.free);
    let labels = match prefix {
        Bucket::Permanent => [
            "Permanent CPU",
            "Permanent memory",
            "Permanent disk",
            "Permanent GPU memory",
        ],
        Bucket::Ephemeral => [
            "Ephemeral CPU",
            "Ephemeral memory",
            "Ephemeral disk",
            "Ephemeral GPU memory",
        ],
    };
    [
        (
            labels[0],
            use_of(
                format::cpu(reserved.cpu_millicores),
                format::cpu(configured.cpu_millicores),
                format::cpu(free.cpu_millicores),
            ),
        ),
        (
            labels[1],
            use_of(
                format::bytes(reserved.memory_bytes),
                format::bytes(configured.memory_bytes),
                format::bytes(free.memory_bytes),
            ),
        ),
        (
            labels[2],
            use_of(
                format::bytes(reserved.disk_bytes),
                format::bytes(configured.disk_bytes),
                format::bytes(free.disk_bytes),
            ),
        ),
        (
            labels[3],
            use_of(
                format::bytes(reserved.gpu_memory_bytes),
                format::bytes(configured.gpu_memory_bytes),
                format::bytes(free.gpu_memory_bytes),
            ),
        ),
    ]
}

enum Bucket {
    Permanent,
    Ephemeral,
}

/// A node's capacity: each budget beside its use, then the headroom.
pub fn usage(usage: &NodeUsage) -> Vec<(&'static str, String)> {
    let mut fields: Vec<_> = bucket(Bucket::Permanent, &usage.permanent).into();
    fields.extend(bucket(Bucket::Ephemeral, &usage.ephemeral));
    fields.push(("Headroom", amounts(&usage.headroom)));
    fields.push(("Ledger revision", usage.ledger_revision.to_string()));
    fields
}

// Changing a node.
pub const EDIT: &str = "Edit";
pub const EDIT_TITLE: &str = "Edit the node";
pub const EDIT_INTRO: &str = "Change the name, the roles or the budgets. A role or budget that work still uses cannot be taken away.";
pub const NAME: &str = "Node name";
pub const ROLES: &str = "Roles: control and host roles, separated by commas";
pub const PERMANENT: &str = "Permanent budget: CPU millicores, memory, disk, GPU memory";
pub const EPHEMERAL: &str = "Ephemeral budget: CPU millicores, memory, disk, GPU memory";
pub const HEADROOM: &str = "Headroom: CPU millicores, memory, disk, GPU memory";
pub const SAVE: &str = "Save";

pub const ROTATE: &str = "Rotate identity";
pub const ROTATE_TITLE: &str = "Rotate the node's identity";
pub const ROTATE_INTRO: &str = "This replaces the node's public mesh key and endpoints. Other nodes then trust only the new key, so give the node its new key first.";
pub const MESH_KEY: &str = "New mesh public key";
pub const ENDPOINTS: &str = "Endpoints, separated by commas";
pub const ROTATE_SUBMIT: &str = "Rotate";

pub const REMOVE: &str = "Remove";
pub const REMOVE_TITLE: &str = "Remove the node";
pub const REMOVE_INTRO: &str = "The node leaves the installation and must join again to come back. The installation refuses while work is reserved on it.";
pub const FORCE_REMOVE: &str = "Remove with reservations";
pub const FORCE_REMOVE_TITLE: &str = "Remove the node with its reservations";
pub const FORCE_REMOVE_INTRO: &str = "The node leaves the installation even though work is reserved on it. The reservations stay recorded until they are released.";

// The defaults for joining nodes.
pub const DEFAULTS_SECTION: &str = "Defaults for joining nodes";
pub const DEFAULTS_INTRO: &str =
    "A node that joins gets these roles and budgets, unless its join token names roles.";
pub const LOADING_DEFAULTS: &str = "Loading the defaults…";
pub const CHANGE_DEFAULTS: &str = "Change defaults";
pub const DEFAULTS_TITLE: &str = "Change the defaults for joining nodes";
pub const DEFAULTS_DIALOG_INTRO: &str =
    "Nodes that join from now on get these. Nodes that have joined keep their own.";

/// Every field of the defaults, with a plain label.
pub fn defaults(defaults: &NodeDefaults) -> Vec<(&'static str, String)> {
    let mut fields = vec![("Roles", roles(&defaults.roles))];
    fields.extend(budgets(&defaults.budgets));
    fields.push(("Version", defaults.version.to_string()));
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_is_written_with_units() {
        let amounts = |cpu, bytes| ResourceAmounts {
            cpu_millicores: cpu,
            memory_bytes: bytes,
            disk_bytes: bytes * 10,
            gpu_memory_bytes: 0,
        };
        let read = NodeUsage {
            permanent: BucketUsage {
                configured: amounts(4000, 8 << 30),
                reserved: amounts(1500, 2 << 30),
                free: amounts(2500, 6 << 30),
            },
            ephemeral: BucketUsage {
                configured: amounts(2000, 4 << 30),
                reserved: amounts(0, 0),
                free: amounts(2000, 4 << 30),
            },
            headroom: amounts(500, 1 << 30),
            ledger_revision: 7,
        };
        let fields = usage(&read);
        assert_eq!(
            fields[0],
            (
                "Permanent CPU",
                "1.5 CPUs reserved of 4 CPUs, 2.5 CPUs free".into()
            )
        );
        assert_eq!(
            fields[1],
            (
                "Permanent memory",
                "2.0 GiB reserved of 8.0 GiB, 6.0 GiB free".into()
            )
        );
        assert_eq!(
            fields[5],
            (
                "Ephemeral memory",
                "0 bytes reserved of 4.0 GiB, 4.0 GiB free".into()
            )
        );
        assert_eq!(
            fields[8],
            (
                "Headroom",
                "0.5 CPUs, 1.0 GiB memory, 10.0 GiB disk, 0 bytes GPU memory".into()
            )
        );
        assert_eq!(fields[9], ("Ledger revision", "7".into()));
    }
}
