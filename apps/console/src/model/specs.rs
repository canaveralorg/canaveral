//! The forms of permanent resources and of what a route publishes: what a
//! person types for a virtual machine or a route, checked before anything is
//! sent, as the command line tool checks a spec before it sends it.
//! `src/api/` turns what these return into the contract's JSON.

use std::{collections::BTreeMap, net::IpAddr};

use canaveral_sdk::types::{
    Id, PermanentRouteConfigAudience, PermanentRouteConfigBackend, PermanentRouteConfigListener,
    PermanentVmBoot, PermanentVmConfigArchitecture, ResourceAmounts, RouteSpec, VmSpec,
};

use super::{
    errors::{self, Wording},
    forms,
};

/// The architectures a virtual machine can have, in the order the form
/// offers them.
pub const ARCHITECTURES: [PermanentVmConfigArchitecture; 2] = [
    PermanentVmConfigArchitecture::X8664,
    PermanentVmConfigArchitecture::Aarch64,
];

/// What a virtual machine boots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Macos,
    /// Boots from install media, with UEFI and a virtual TPM, which the
    /// contract requires.
    Windows,
}

/// The platforms in the order the form offers them.
pub const PLATFORMS: [Platform; 3] = [Platform::Linux, Platform::Macos, Platform::Windows];

impl Platform {
    /// The contract's name of the platform.
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Linux => "linux",
            Platform::Macos => "macos",
            Platform::Windows => "windows",
        }
    }

    /// The platform of a boot that was read, and the image it boots.
    pub fn of(boot: &PermanentVmBoot) -> (Platform, Id) {
        match boot {
            PermanentVmBoot::Linux(linux) => (Platform::Linux, linux.image.id),
            PermanentVmBoot::Macos(macos) => (Platform::Macos, macos.image.id),
            PermanentVmBoot::Windows(windows) => (Platform::Windows, windows.install_media.id),
        }
    }
}

/// What the form of a virtual machine holds.
pub struct VmForm<'a> {
    pub name: &'a str,
    /// The index in [`ARCHITECTURES`].
    pub architecture: Option<usize>,
    /// The index in [`PLATFORMS`].
    pub platform: Option<usize>,
    pub image: &'a str,
    /// As [`forms::amounts`] reads them.
    pub resources: &'a str,
    pub secrets: &'a str,
    pub volumes: &'a str,
}

/// A virtual machine as the form describes it, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct VmEntry {
    pub name: String,
    pub architecture: PermanentVmConfigArchitecture,
    pub platform: Platform,
    pub image: Id,
    pub resources: ResourceAmounts,
    pub secrets: Vec<Id>,
    pub volumes: Vec<Id>,
}

/// Checks the form of a virtual machine.
pub fn vm(form: &VmForm<'_>) -> Result<VmEntry, Wording> {
    let name = forms::name(form.name)?;
    let architecture = form
        .architecture
        .and_then(|index| ARCHITECTURES.get(index).cloned())
        .ok_or(errors::CHOICE_MISSING)?;
    let platform = form
        .platform
        .and_then(|index| PLATFORMS.get(index).copied())
        .ok_or(errors::CHOICE_MISSING)?;
    let image = Id::parse_str(form.image.trim()).map_err(|_| errors::IMAGE_ID_INVALID)?;
    Ok(VmEntry {
        name,
        architecture,
        platform,
        image,
        resources: forms::amounts(form.resources)?,
        secrets: ids(form.secrets)?,
        volumes: ids(form.volumes)?,
    })
}

/// What the form of a virtual machine holds when it edits `spec`: the text of
/// each field, and the architecture and platform chosen.
pub struct VmFill {
    pub name: String,
    pub architecture: Option<usize>,
    pub platform: Option<usize>,
    pub image: String,
    pub resources: String,
    pub secrets: String,
    pub volumes: String,
}

/// The form of a virtual machine, filled in with `spec`.
pub fn vm_fill(spec: &VmSpec) -> VmFill {
    let config = &spec.workload.config;
    let (platform, image) = Platform::of(&config.boot);
    let resources = &config.resources;
    VmFill {
        name: spec.name.clone(),
        architecture: ARCHITECTURES
            .iter()
            .position(|architecture| *architecture == config.architecture),
        platform: PLATFORMS.iter().position(|known| *known == platform),
        image: image.to_string(),
        resources: forms::amounts_entry(&ResourceAmounts {
            cpu_millicores: resources.cpu_millicores,
            memory_bytes: resources.memory_bytes,
            disk_bytes: resources.disk_bytes,
            gpu_memory_bytes: resources.gpu_memory_bytes,
        }),
        secrets: id_list(config.secrets.iter().map(|secret| secret.id)),
        volumes: id_list(config.volumes.iter().map(|volume| volume.id)),
    }
}

/// IDs as a person types them, separated by commas or spaces. Nothing typed
/// is an empty list.
pub fn ids(text: &str) -> Result<Vec<Id>, Wording> {
    text.split(|character: char| character == ',' || character.is_whitespace())
        .filter(|word| !word.is_empty())
        .map(|word| Id::parse_str(word).map_err(|_| errors::IDS_INVALID))
        .collect()
}

/// IDs as [`ids`] reads them back.
pub fn id_list(ids: impl Iterator<Item = Id>) -> String {
    ids.map(|id| id.to_string()).collect::<Vec<_>>().join(", ")
}

/// Where a route listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listener {
    /// The exact hostname, on the shared web ports.
    Https(String),
    /// A TCP port of the ingress nodes.
    Tcp(u64),
}

/// Where a route sends what it receives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// A named port of a service of the project.
    Service { id: Id, port: String },
    /// A port of an ephemeral request of the project.
    Environment { id: Id, port: u64 },
}

/// The audiences a route can have, in the order the form offers them.
pub const AUDIENCES: [PermanentRouteConfigAudience; 3] = [
    PermanentRouteConfigAudience::Public,
    PermanentRouteConfigAudience::ProjectMembers,
    PermanentRouteConfigAudience::MeshOnly,
];

/// What the form of a route holds.
pub struct RouteForm<'a> {
    pub name: &'a str,
    /// 0 for HTTPS, 1 for TCP.
    pub listener: Option<usize>,
    /// The hostname of an HTTPS route, or the port of a TCP one.
    pub address: &'a str,
    /// 0 for a service, 1 for an ephemeral request.
    pub backend: Option<usize>,
    pub target: &'a str,
    pub port: &'a str,
    /// The index in [`AUDIENCES`].
    pub audience: Option<usize>,
}

/// A route as the form describes it, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteEntry {
    pub name: String,
    pub listener: Listener,
    pub backend: Backend,
    pub audience: PermanentRouteConfigAudience,
}

/// A TCP port that a person typed.
fn port(text: &str, wording: Wording) -> Result<u64, Wording> {
    text.trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .map(u64::from)
        .ok_or(wording)
}

/// Checks the form of a route. The API checks the hostname itself.
pub fn route(form: &RouteForm<'_>) -> Result<RouteEntry, Wording> {
    let name = forms::name(form.name)?;
    let listener = match form.listener {
        Some(0) => match form.address.trim() {
            "" => return Err(errors::HOSTNAME_MISSING),
            hostname => Listener::Https(hostname.to_owned()),
        },
        Some(1) => Listener::Tcp(port(form.address, errors::PORT_INVALID)?),
        _ => return Err(errors::CHOICE_MISSING),
    };
    let target = || Id::parse_str(form.target.trim()).map_err(|_| errors::BACKEND_ID_INVALID);
    let backend = match form.backend {
        Some(0) => match form.port.trim() {
            "" => return Err(errors::BACKEND_PORT_INVALID),
            port => Backend::Service {
                id: target()?,
                port: port.to_owned(),
            },
        },
        Some(1) => Backend::Environment {
            id: target()?,
            port: port(form.port, errors::BACKEND_PORT_INVALID)?,
        },
        _ => return Err(errors::CHOICE_MISSING),
    };
    let audience = form
        .audience
        .and_then(|index| AUDIENCES.get(index).cloned())
        .ok_or(errors::CHOICE_MISSING)?;
    Ok(RouteEntry {
        name,
        listener,
        backend,
        audience,
    })
}

/// What the form of a route holds when it edits `spec`.
pub struct RouteFill {
    pub name: String,
    pub listener: Option<usize>,
    pub address: String,
    pub backend: Option<usize>,
    pub target: String,
    pub port: String,
    pub audience: Option<usize>,
}

/// The form of a route, filled in with `spec`.
pub fn route_fill(spec: &RouteSpec) -> RouteFill {
    let config = &spec.workload.config;
    let (listener, address) = match &config.listener {
        PermanentRouteConfigListener::Https(https) => (Some(0), https.hostname.clone()),
        PermanentRouteConfigListener::Tcp(tcp) => (Some(1), tcp.port.to_string()),
    };
    let (backend, target, port) = match &config.backend {
        PermanentRouteConfigBackend::Service(service) => (
            Some(0),
            service.service_id.to_string(),
            service.port.clone(),
        ),
        PermanentRouteConfigBackend::Environment(environment) => (
            Some(1),
            environment.request_id.to_string(),
            environment.port.to_string(),
        ),
    };
    RouteFill {
        name: spec.name.clone(),
        listener,
        address,
        backend,
        target,
        port,
        audience: AUDIENCES
            .iter()
            .position(|audience| *audience == config.audience),
    }
}

/// The serving nodes of a hostname claim, at least one.
pub fn nodes(text: &str) -> Result<Vec<Id>, Wording> {
    match ids(text) {
        Ok(nodes) if !nodes.is_empty() => Ok(nodes),
        _ => Err(errors::NODES_MISSING),
    }
}

/// The binds of a TCP publication as a person types them, NODE@ADDRESS
/// separated by commas or spaces, as the command line tool takes them: each
/// node once, in UUID order, with its addresses once each, in order.
pub fn binds(text: &str) -> Result<Vec<(Id, Vec<String>)>, Wording> {
    let mut by_node = BTreeMap::<Id, Vec<IpAddr>>::new();
    for bind in text
        .split(|character: char| character == ',' || character.is_whitespace())
        .filter(|word| !word.is_empty())
    {
        let (node, address) = bind.split_once('@').ok_or(errors::BINDS_INVALID)?;
        let node = Id::parse_str(node).map_err(|_| errors::BINDS_INVALID)?;
        let address: IpAddr = address.parse().map_err(|_| errors::BINDS_INVALID)?;
        let addresses = by_node.entry(node).or_default();
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    if by_node.is_empty() {
        return Err(errors::BINDS_INVALID);
    }
    Ok(by_node
        .into_iter()
        .map(|(node, mut addresses)| {
            addresses.sort_unstable();
            let addresses = addresses.iter().map(ToString::to_string).collect();
            (node, addresses)
        })
        .collect())
}

/// How long a renewed lease lasts from now, in seconds.
pub fn lifetime(text: &str) -> Result<u64, Wording> {
    text.trim()
        .parse::<u64>()
        .ok()
        .filter(|seconds| *seconds > 0)
        .ok_or(errors::SECONDS_INVALID)
}

/// Who manages a permanent resource after a change of management.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    /// People and programs change it directly.
    Direct,
    /// A stack manages it, and direct changes are refused.
    Stack(Id),
}

/// The manager that a person chose: 0 for direct, 1 for a stack, whose ID
/// `stack` holds.
pub fn manager(choice: Option<usize>, stack: &str) -> Result<Manager, Wording> {
    match choice {
        Some(0) => Ok(Manager::Direct),
        Some(1) => Id::parse_str(stack.trim())
            .map(Manager::Stack)
            .map_err(|_| errors::STACK_ID_INVALID),
        _ => Err(errors::CHOICE_MISSING),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: &str = "1a000000-0000-4000-8000-000000000001";
    const NODE: &str = "4d000000-0000-4000-8000-000000000001";
    const OTHER: &str = "4d000000-0000-4000-8000-000000000002";

    fn vm_form<'a>(image: &'a str, resources: &'a str, secrets: &'a str) -> VmForm<'a> {
        VmForm {
            name: " build ",
            architecture: Some(1),
            platform: Some(0),
            image,
            resources,
            secrets,
            volumes: "",
        }
    }

    #[test]
    fn a_virtual_machine_form_is_checked_before_it_is_sent() {
        let entry = vm(&vm_form(IMAGE, "2000, 4 GiB, 20 GiB, 0", IMAGE)).unwrap();
        assert_eq!(entry.name, "build");
        assert_eq!(entry.architecture, PermanentVmConfigArchitecture::Aarch64);
        assert_eq!(entry.platform, Platform::Linux);
        assert_eq!(entry.resources.memory_bytes, 4 << 30);
        assert_eq!(entry.secrets, [IMAGE.parse::<Id>().unwrap()]);
        assert!(entry.volumes.is_empty());

        let refused = |form: VmForm<'_>| vm(&form).unwrap_err();
        assert_eq!(
            refused(vm_form("image", "2000, 4 GiB, 20 GiB, 0", "")),
            errors::IMAGE_ID_INVALID
        );
        assert_eq!(refused(vm_form(IMAGE, "2000", "")), errors::AMOUNTS_INVALID);
        assert_eq!(
            refused(vm_form(IMAGE, "2000, 4 GiB, 20 GiB, 0", "one, two")),
            errors::IDS_INVALID
        );
        let mut unchosen = vm_form(IMAGE, "2000, 4 GiB, 20 GiB, 0", "");
        unchosen.platform = None;
        assert_eq!(refused(unchosen), errors::CHOICE_MISSING);
    }

    #[test]
    fn a_route_form_is_checked_before_it_is_sent() {
        let form = |listener, address, backend, port| RouteForm {
            name: "web",
            listener: Some(listener),
            address,
            backend: Some(backend),
            target: NODE,
            port,
            audience: Some(0),
        };
        let https = route(&form(0, " app.example.com ", 0, "http")).unwrap();
        assert_eq!(https.listener, Listener::Https("app.example.com".into()));
        assert_eq!(
            https.backend,
            Backend::Service {
                id: NODE.parse().unwrap(),
                port: "http".into()
            }
        );
        assert_eq!(https.audience, PermanentRouteConfigAudience::Public);
        let tcp = route(&form(1, "5432", 1, "5432")).unwrap();
        assert_eq!(tcp.listener, Listener::Tcp(5432));

        assert_eq!(
            route(&form(0, " ", 0, "http")).unwrap_err(),
            errors::HOSTNAME_MISSING
        );
        for port in ["0", "65536", "web"] {
            assert_eq!(
                route(&form(1, port, 0, "http")).unwrap_err(),
                errors::PORT_INVALID
            );
            assert_eq!(
                route(&form(1, "80", 1, port)).unwrap_err(),
                errors::BACKEND_PORT_INVALID
            );
        }
        assert_eq!(
            route(&form(1, "80", 0, "")).unwrap_err(),
            errors::BACKEND_PORT_INVALID
        );
    }

    #[test]
    fn binds_are_grouped_by_node_as_the_tool_groups_them() {
        let binds = binds(&format!(
            "{OTHER}@192.0.2.2, {NODE}@192.0.2.9 {NODE}@192.0.2.1, {NODE}@192.0.2.9"
        ))
        .unwrap();
        assert_eq!(
            binds,
            [
                (
                    NODE.parse().unwrap(),
                    vec!["192.0.2.1".to_owned(), "192.0.2.9".to_owned()]
                ),
                (OTHER.parse().unwrap(), vec!["192.0.2.2".to_owned()]),
            ]
        );
        for wrong in ["", "192.0.2.1", &format!("{NODE}@host")] {
            assert_eq!(super::binds(wrong).unwrap_err(), errors::BINDS_INVALID);
        }
        assert_eq!(nodes("").unwrap_err(), errors::NODES_MISSING);
        assert_eq!(nodes(NODE).unwrap(), [NODE.parse::<Id>().unwrap()]);
    }

    #[test]
    fn the_small_fields_of_workloads_are_checked() {
        assert_eq!(lifetime(" 3600 "), Ok(3600));
        for wrong in ["0", "-1", "soon"] {
            assert_eq!(lifetime(wrong), Err(errors::SECONDS_INVALID));
        }
        assert_eq!(manager(Some(0), "anything"), Ok(Manager::Direct));
        assert_eq!(
            manager(Some(1), NODE),
            Ok(Manager::Stack(NODE.parse().unwrap()))
        );
        assert_eq!(manager(Some(1), "stack"), Err(errors::STACK_ID_INVALID));
        assert_eq!(manager(None, ""), Err(errors::CHOICE_MISSING));
    }
}
