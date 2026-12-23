//! What the Virtual machines screens say: the permanent virtual machines of a
//! project, one of them, and what the API cannot do with them yet.

use canaveral_sdk::types::{PermanentVmConfigArchitecture, VmResource};

use super::permanent;
use crate::model::specs::{self, Platform};

pub const LIST: &str = "Virtual machines";
pub const LOADING: &str = "Loading virtual machines…";
pub const EMPTY: &str = "This project has no virtual machine.";
pub const NEW: &str = "New virtual machine";
pub const NEW_INTRO: &str =
    "The virtual machine is permanent: the installation keeps it as described until it is deleted.";
pub const NEW_JSON_TITLE: &str = "New virtual machine from JSON";
pub const EDIT_TITLE: &str = "Edit virtual machine";
pub const EDIT_INTRO: &str = "Saving sends the whole spec on the version shown. Fields that this form does not show are kept as they are.";
pub const EDIT_JSON_TITLE: &str = "Edit virtual machine as JSON";
pub const DELETE_TITLE: &str = "Delete virtual machine";
pub const DELETE_INTRO: &str = "The virtual machine is marked for deletion, and the installation removes it. Its volumes stay.";

pub const ARCHITECTURE: &str = "Architecture";
pub const PLATFORM: &str = "Platform";
pub const IMAGE: &str = "Image ID";
pub const WINDOWS_MEDIA: &str =
    "Supply your own Windows x64 ISO. Enter its registered install media image ID above.";
pub const WINDOWS_ARCHITECTURE_REQUIRED: &str =
    "Windows VMs require x86-64. Change the architecture to continue.";
pub const OPEN_WINDOWS_ISO: &str = "Open Microsoft’s Windows 11 ISO page";
pub const RESOURCES: &str =
    "Resources: CPU millicores, memory, disk and GPU memory, separated by commas";
pub const SECRETS: &str = "Secret IDs (optional), separated by commas";
pub const VOLUMES: &str = "Volume IDs (optional), separated by commas";

pub const DETAILS_SECTION: &str = "Details";
pub const VM_LOADING: &str = "Loading the virtual machine…";
pub const BOOTS: &str = "Boots";
pub const RESOURCES_LABEL: &str = "Resources";
pub const SECRETS_LABEL: &str = "Secrets";
pub const VOLUMES_LABEL: &str = "Volumes";
pub const NONE: &str = "None";
pub const GAPS_SECTION: &str = "Not offered yet";

/// What a person may look for here and not find, because the API does not
/// offer it yet.
pub fn gaps() -> Vec<String> {
    vec![
        "No operation of the API starts or stops a virtual machine, so there is no Start or Stop here.".into(),
        "The installation does not start permanent virtual machines yet: it keeps what is described here.".into(),
        "Permanent virtual machines have no capability routes yet, so there is no screen, terminal or logs here.".into(),
    ]
}

pub fn architecture(architecture: &PermanentVmConfigArchitecture) -> String {
    match architecture {
        PermanentVmConfigArchitecture::X8664 => "x86-64".into(),
        PermanentVmConfigArchitecture::Aarch64 => "ARM64 (aarch64)".into(),
        PermanentVmConfigArchitecture::Unknown(other) => format!("Other ({other})"),
    }
}

pub fn platform(platform: Platform) -> &'static str {
    match platform {
        Platform::Linux => "Linux",
        Platform::Macos => "macOS",
        Platform::Windows => "Windows",
    }
}

/// The choices of the form, as each option's id and words.
pub fn architecture_options() -> Vec<(String, String)> {
    specs::ARCHITECTURES
        .iter()
        .map(|option| {
            (
                format!("architecture-{}", option.as_str()),
                architecture(option),
            )
        })
        .collect()
}

pub fn platform_options() -> Vec<(String, String)> {
    specs::PLATFORMS
        .iter()
        .map(|option| {
            (
                format!("platform-{}", option.as_str()),
                platform(*option).into(),
            )
        })
        .collect()
}

/// What a virtual machine boots, such as "Linux from image 1a00…".
pub fn boots(vm: &VmResource) -> String {
    let (platform, image) = Platform::of(&vm.spec.workload.config.boot);
    match platform {
        Platform::Windows => format!("Windows from install media {image}"),
        platform => format!("{} from image {image}", self::platform(platform)),
    }
}

pub fn row_detail(vm: &VmResource) -> String {
    format!(
        "{}, {}, {}",
        permanent::state(&vm.state),
        architecture(&vm.spec.workload.config.architecture),
        permanent::placement(&vm.conditions, &vm.observed)
    )
}

pub fn row_name(vm: &VmResource) -> String {
    format!("{}, {}", vm.spec.name, row_detail(vm))
}

pub fn open(vm: &VmResource) -> String {
    format!("Open virtual machine {}", vm.spec.name)
}

fn ids(ids: impl Iterator<Item = canaveral_sdk::types::Id>) -> String {
    let list = specs::id_list(ids);
    if list.is_empty() {
        NONE.into()
    } else {
        list
    }
}

/// Every part of a virtual machine, under a plain label.
pub fn details(vm: &VmResource) -> Vec<(&'static str, String)> {
    let config = &vm.spec.workload.config;
    vec![
        (super::NAME, vm.spec.name.clone()),
        (permanent::STATE, permanent::state(&vm.state)),
        (ARCHITECTURE, architecture(&config.architecture)),
        (BOOTS, boots(vm)),
        (RESOURCES_LABEL, permanent::amounts(&config.resources)),
        (
            SECRETS_LABEL,
            ids(config.secrets.iter().map(|item| item.id)),
        ),
        (
            VOLUMES_LABEL,
            ids(config.volumes.iter().map(|item| item.id)),
        ),
        (permanent::MANAGED_BY, permanent::manager(&vm.managed_by)),
        (
            permanent::DRIFT,
            vm.drift
                .as_ref()
                .map(permanent::manager)
                .unwrap_or_else(|| NONE.into()),
        ),
        (permanent::CONDITIONS, permanent::conditions(&vm.conditions)),
        (permanent::REPLICAS, permanent::replicas(&vm.observed)),
        (permanent::VERSION, vm.version.to_string()),
        (permanent::GENERATION, vm.generation.to_string()),
        (permanent::ID, vm.id.to_string()),
    ]
}
