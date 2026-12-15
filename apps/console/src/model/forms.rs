//! The checks a form makes before it sends anything.

use canaveral_sdk::types::{
    HostRoleV1, Id, Node, NodeBudgets, NodeDefaults, NodeDefaultsPatch, NodePatch, NodeRoles,
    ResourceAmounts,
};

use super::{
    errors::{self, Wording},
    format,
};

/// The words of a list that a person typed, separated by commas or spaces.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| character == ',' || character.is_whitespace())
        .filter(|word| !word.is_empty())
}

/// Node roles that a person typed, such as "control, vm, container": the
/// word `control` and host roles. As the command line tool does, a role that
/// the API does not define is refused, and each host role is kept once, in the
/// API's order. Nothing typed is no role at all.
pub fn roles(text: &str) -> Result<NodeRoles, Wording> {
    let mut roles = NodeRoles {
        control: false,
        host: Vec::new(),
    };
    for word in words(text) {
        let word = word.to_ascii_lowercase();
        if word == "control" {
            roles.control = true;
            continue;
        }
        match HostRoleV1::from(word.as_str()) {
            HostRoleV1::Unknown(_) => return Err(errors::ROLES_INVALID),
            role => roles.host.push(role),
        }
    }
    roles.host.sort();
    roles.host.dedup();
    Ok(roles)
}

/// Roles as a person types them, which [`roles`] reads back.
pub fn roles_entry(roles: &NodeRoles) -> String {
    roles
        .control
        .then_some("control")
        .into_iter()
        .chain(roles.host.iter().map(HostRoleV1::as_str))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A whole number of CPU millicores.
fn millicores(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse()
        .ok()
        .filter(|millicores| *millicores <= format::MAX_AMOUNT)
}

/// Resource amounts as a person types them: CPU millicores, memory, disk and
/// GPU memory, separated by commas, such as "4000, 8 GiB, 100 GiB, 0 bytes".
pub fn amounts(text: &str) -> Result<ResourceAmounts, Wording> {
    let parts: Vec<_> = text.split(',').collect();
    let [cpu, memory, disk, gpu] = parts.as_slice() else {
        return Err(errors::AMOUNTS_INVALID);
    };
    let size = |text: &str| format::parse_bytes(text).ok_or(errors::AMOUNTS_INVALID);
    Ok(ResourceAmounts {
        cpu_millicores: millicores(cpu).ok_or(errors::AMOUNTS_INVALID)?,
        memory_bytes: size(memory)?,
        disk_bytes: size(disk)?,
        gpu_memory_bytes: size(gpu)?,
    })
}

/// Resource amounts as a person types them, which [`amounts`] reads back.
pub fn amounts_entry(amounts: &ResourceAmounts) -> String {
    format!(
        "{}, {}, {}, {}",
        amounts.cpu_millicores,
        format::exact_bytes(amounts.memory_bytes),
        format::exact_bytes(amounts.disk_bytes),
        format::exact_bytes(amounts.gpu_memory_bytes)
    )
}

/// A node's new mesh public key and endpoints. The command line tool needs
/// the key and takes any number of endpoints; the API checks the rest.
pub fn identity(mesh_public_key: &str, endpoints: &str) -> Result<(String, Vec<String>), Wording> {
    let key = mesh_public_key.trim();
    if key.is_empty() {
        return Err(errors::MESH_KEY_MISSING);
    }
    Ok((
        key.to_owned(),
        words(endpoints).map(str::to_owned).collect(),
    ))
}

/// The lifetime of a join token in seconds, or `None` for the installation's
/// default. The command line tool takes a 32-bit number.
pub fn lifetime(text: &str) -> Result<Option<u32>, Wording> {
    match text.trim() {
        "" => Ok(None),
        text if text.bytes().all(|byte| byte.is_ascii_digit()) => {
            text.parse().map(Some).map_err(|_| errors::LIFETIME_INVALID)
        }
        _ => Err(errors::LIFETIME_INVALID),
    }
}

/// An optional name, without the spaces around it.
pub fn optional_name(text: &str) -> Option<String> {
    Some(text.trim())
        .filter(|name| !name.is_empty())
        .map(Into::into)
}

/// What the budget fields hold: the permanent and ephemeral budgets and the
/// headroom, as [`amounts`] reads them.
pub struct BudgetForm<'a> {
    pub permanent: &'a str,
    pub ephemeral: &'a str,
    pub headroom: &'a str,
}

/// The budgets typed into `form`, with the failover reserve and the volume
/// budget of `current`, which the form does not show.
fn budgets(current: &NodeBudgets, form: &BudgetForm<'_>) -> Result<NodeBudgets, Wording> {
    Ok(NodeBudgets {
        permanent: amounts(form.permanent)?,
        ephemeral: amounts(form.ephemeral)?,
        headroom: amounts(form.headroom)?,
        failover_reserve: current.failover_reserve.clone(),
        volume_bytes: current.volume_bytes,
    })
}

/// An edit of `node`: only what the person changed, as the command line tool
/// sends only what it is given. An edit that changes nothing is refused.
pub fn node_edit(
    node: &Node,
    name: &str,
    roles: &str,
    form: &BudgetForm<'_>,
) -> Result<NodePatch, Wording> {
    let name = self::name(name)?;
    let roles = self::roles(roles)?;
    let current = &node.cluster;
    let budgets = budgets(&current.budgets, form)?;
    let patch = NodePatch {
        name: (name != node.name).then_some(name),
        roles: (roles != current.roles).then_some(roles),
        budgets: (budgets != current.budgets).then_some(budgets),
        tenancy: None,
    };
    if patch.name.is_none() && patch.roles.is_none() && patch.budgets.is_none() {
        return Err(errors::NOTHING_CHANGED);
    }
    Ok(patch)
}

/// New defaults for joining nodes. The API takes the roles and budgets
/// whole.
pub fn defaults_patch(
    current: &NodeDefaults,
    roles: &str,
    form: &BudgetForm<'_>,
) -> Result<NodeDefaultsPatch, Wording> {
    Ok(NodeDefaultsPatch {
        roles: self::roles(roles)?,
        budgets: budgets(&current.budgets, form)?,
    })
}

/// Optional roles: `None` when nothing is typed.
pub fn optional_roles(text: &str) -> Result<Option<NodeRoles>, Wording> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    roles(text).map(Some)
}

/// The bucket a placement query asks about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bucket {
    Permanent,
    Ephemeral,
}

/// What a person typed into the placement form, field by field.
pub struct PlacementForm<'a> {
    pub architecture: &'a str,
    pub role: &'a str,
    pub bucket: &'a str,
    pub cpu_millicores: &'a str,
    pub memory: &'a str,
    pub disk: &'a str,
    pub gpu_memory: &'a str,
    pub organisation: &'a str,
    pub failover: &'a str,
    pub required_node: &'a str,
}

/// A placement query that checks out, ready to send.
#[derive(Clone, Debug, PartialEq)]
pub struct PlacementQuery {
    pub architecture: String,
    pub role: HostRoleV1,
    pub bucket: Bucket,
    pub amounts: ResourceAmounts,
    pub organisation: Option<Id>,
    pub failover: bool,
    pub required_node: Option<Id>,
}

/// Checks the placement form against the contract's limits, so nothing that
/// the API would refuse for its form is sent.
pub fn placement(form: &PlacementForm<'_>) -> Result<PlacementQuery, Wording> {
    let architecture = form.architecture.trim();
    if architecture.is_empty() || architecture.chars().count() > 64 {
        return Err(errors::ARCHITECTURE_INVALID);
    }
    let role = match HostRoleV1::from(form.role.trim().to_ascii_lowercase().as_str()) {
        HostRoleV1::Unknown(_) => return Err(errors::ROLE_INVALID),
        role => role,
    };
    let bucket = match form.bucket.trim().to_ascii_lowercase().as_str() {
        "permanent" => Bucket::Permanent,
        "ephemeral" => Bucket::Ephemeral,
        _ => return Err(errors::BUCKET_INVALID),
    };
    let cpu_millicores = millicores(form.cpu_millicores).ok_or(errors::CPU_INVALID)?;
    let size = |text: &str| format::parse_bytes(text).ok_or(errors::SIZE_INVALID);
    let amounts = ResourceAmounts {
        cpu_millicores,
        memory_bytes: size(form.memory)?,
        disk_bytes: size(form.disk)?,
        gpu_memory_bytes: size(form.gpu_memory)?,
    };
    let optional_id = |text: &str, wording: Wording| match text.trim() {
        "" => Ok(None),
        text => Id::parse_str(text).map(Some).map_err(|_| wording),
    };
    let organisation = optional_id(form.organisation, errors::ORGANISATION_ID_INVALID)?;
    let failover = match form.failover.trim().to_ascii_lowercase().as_str() {
        "" | "no" => false,
        "yes" => true,
        _ => return Err(errors::YES_NO_INVALID),
    };
    let required_node = optional_id(form.required_node, errors::NODE_ID_INVALID)?;
    Ok(PlacementQuery {
        architecture: architecture.to_owned(),
        role,
        bucket,
        amounts,
        organisation,
        failover,
        required_node,
    })
}

/// The account ID that a person typed, as `canaveral login` reads it.
pub fn account_id(text: &str) -> Result<Id, Wording> {
    Id::parse_str(text.trim()).map_err(|_| errors::ACCOUNT_ID_INVALID)
}

/// A name for something, such as an account or an organisation, without the
/// spaces around it. The API checks the rest.
pub fn name(text: &str) -> Result<String, Wording> {
    match text.trim() {
        "" => Err(errors::NAME_MISSING),
        name => Ok(name.to_owned()),
    }
}

/// The account ID of the first owner of a new organisation.
pub fn first_owner(text: &str) -> Result<Id, Wording> {
    Id::parse_str(text.trim()).map_err(|_| errors::FIRST_OWNER_INVALID)
}

/// What a new account needs besides its setup credential: a name, and the same
/// password twice.
pub fn new_account(display_name: &str, password: &str, repeated: &str) -> Result<(), Wording> {
    if display_name.trim().is_empty() {
        return Err(errors::DISPLAY_NAME_MISSING);
    }
    if password.is_empty() {
        return Err(errors::PASSWORD_MISSING);
    }
    if password != repeated {
        return Err(errors::PASSWORDS_DIFFER);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_id_is_a_uuid() {
        let id = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5";
        assert_eq!(account_id(&format!(" {id}\n")).unwrap().to_string(), id);
        for text in ["", "ada", "0b7d6c1e-3f2a"] {
            assert_eq!(account_id(text), Err(errors::ACCOUNT_ID_INVALID));
        }
    }

    #[test]
    fn a_name_is_trimmed_and_not_empty() {
        assert_eq!(name("  Example Lab \n"), Ok("Example Lab".into()));
        assert_eq!(name(" \t"), Err(errors::NAME_MISSING));
        let id = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5";
        assert_eq!(first_owner(id).unwrap().to_string(), id);
        assert_eq!(first_owner("ada"), Err(errors::FIRST_OWNER_INVALID));
    }

    #[test]
    fn a_new_account_needs_a_name_and_the_same_password_twice() {
        assert_eq!(new_account("Ada", "secret", "secret"), Ok(()));
        assert_eq!(
            new_account(" ", "secret", "secret"),
            Err(errors::DISPLAY_NAME_MISSING)
        );
        assert_eq!(new_account("Ada", "", ""), Err(errors::PASSWORD_MISSING));
        assert_eq!(
            new_account("Ada", "secret", "secrets"),
            Err(errors::PASSWORDS_DIFFER)
        );
    }

    #[test]
    fn roles_are_known_kept_once_and_in_order() {
        let roles = roles(" Container, control vm,container ").unwrap();
        assert!(roles.control);
        assert_eq!(roles.host, [HostRoleV1::Vm, HostRoleV1::Container]);
        assert_eq!(roles_entry(&roles), "control, vm, container");
        assert_eq!(super::roles(&roles_entry(&roles)), Ok(roles));
        let none = super::roles("").unwrap();
        assert!(!none.control && none.host.is_empty());
        assert_eq!(super::roles("vm, gpu"), Err(errors::ROLES_INVALID));
        assert_eq!(optional_roles("  "), Ok(None));
    }

    #[test]
    fn amounts_are_millicores_and_three_sizes() {
        let amounts = amounts("4000, 8 GiB, 100 GiB, 0").unwrap();
        assert_eq!(amounts.cpu_millicores, 4000);
        assert_eq!(amounts.memory_bytes, 8 << 30);
        assert_eq!(amounts.disk_bytes, 100 << 30);
        assert_eq!(amounts.gpu_memory_bytes, 0);
        assert_eq!(amounts_entry(&amounts), "4000, 8 GiB, 100 GiB, 0 bytes");
        assert_eq!(super::amounts(&amounts_entry(&amounts)), Ok(amounts));
        for text in [
            "4000, 8 GiB, 100 GiB",
            "4 CPUs, 8 GiB, 1 GiB, 0",
            "1, 2, 3, 4, 5",
            "",
        ] {
            assert_eq!(super::amounts(text), Err(errors::AMOUNTS_INVALID), "{text}");
        }
    }

    #[test]
    fn the_small_fields_check_what_the_tool_checks() {
        assert_eq!(
            identity(" key ", "10.0.0.1:7000, 10.0.0.2:7000"),
            Ok((
                "key".into(),
                vec!["10.0.0.1:7000".into(), "10.0.0.2:7000".into()]
            ))
        );
        assert_eq!(identity(" ", "x"), Err(errors::MESH_KEY_MISSING));
        assert_eq!(lifetime(""), Ok(None));
        assert_eq!(lifetime(" 3600 "), Ok(Some(3600)));
        for text in ["-1", "1h", "4294967296"] {
            assert_eq!(lifetime(text), Err(errors::LIFETIME_INVALID), "{text}");
        }
        assert_eq!(optional_name("  "), None);
        assert_eq!(optional_name(" Rack 1 "), Some("Rack 1".into()));
    }

    fn form() -> PlacementForm<'static> {
        PlacementForm {
            architecture: " aarch64 ",
            role: "VM",
            bucket: "ephemeral",
            cpu_millicores: "2000",
            memory: "4 GiB",
            disk: "20 GiB",
            gpu_memory: "0",
            organisation: "",
            failover: "",
            required_node: "",
        }
    }

    #[test]
    fn a_placement_query_is_checked_before_it_is_sent() {
        let query = placement(&form()).unwrap();
        assert_eq!(query.architecture, "aarch64");
        assert_eq!(query.role, HostRoleV1::Vm);
        assert_eq!(query.bucket, Bucket::Ephemeral);
        assert_eq!(query.amounts.memory_bytes, 4 << 30);
        assert_eq!(
            (query.organisation, query.failover, query.required_node),
            (None, false, None)
        );

        let id = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f5";
        let full = placement(&PlacementForm {
            organisation: id,
            failover: "Yes",
            required_node: id,
            ..form()
        })
        .unwrap();
        assert_eq!(full.organisation.unwrap().to_string(), id);
        assert!(full.failover);

        let long = "a".repeat(65);
        for (wrong, wording) in [
            (
                PlacementForm {
                    architecture: " ",
                    ..form()
                },
                errors::ARCHITECTURE_INVALID,
            ),
            (
                PlacementForm {
                    architecture: &long,
                    ..form()
                },
                errors::ARCHITECTURE_INVALID,
            ),
            (
                PlacementForm {
                    role: "control",
                    ..form()
                },
                errors::ROLE_INVALID,
            ),
            (
                PlacementForm {
                    bucket: "both",
                    ..form()
                },
                errors::BUCKET_INVALID,
            ),
            (
                PlacementForm {
                    cpu_millicores: "2 CPUs",
                    ..form()
                },
                errors::CPU_INVALID,
            ),
            (
                PlacementForm {
                    memory: "4 GB",
                    ..form()
                },
                errors::SIZE_INVALID,
            ),
            (
                PlacementForm {
                    organisation: "lab",
                    ..form()
                },
                errors::ORGANISATION_ID_INVALID,
            ),
            (
                PlacementForm {
                    failover: "maybe",
                    ..form()
                },
                errors::YES_NO_INVALID,
            ),
            (
                PlacementForm {
                    required_node: "n1",
                    ..form()
                },
                errors::NODE_ID_INVALID,
            ),
        ] {
            assert_eq!(placement(&wrong), Err(wording));
        }
    }
}
