//! The changes of permanent virtual machines and routes: create, edit, manage
//! and delete, as `canaveral permanent` makes them. A form builds the
//! contract's types; an edit lays the form over the spec as it was read, so a
//! field that this version does not know is never dropped. A spec typed as
//! JSON is sent as it is, in [`Body::raw`].

use canaveral_sdk::{
    types::{
        Id, ImageRef, PermanentManagement, PermanentResourceAmounts, PermanentRouteConfig,
        PermanentRouteConfigBackend, PermanentRouteConfigBackendEnvironment,
        PermanentRouteConfigBackendService, PermanentRouteConfigListener,
        PermanentRouteConfigListenerHttps, PermanentRouteConfigListenerTcp, PermanentVmBoot,
        PermanentVmBootLinux, PermanentVmBootMacos, PermanentVmBootWindows, PermanentVmConfig,
        PermanentWriteManager, PermanentWriteManagerDirect, PermanentWriteManagerStack, RouteSpec,
        RouteSpecWorkload, RouteWrite, SecretRef, VmSpec, VmSpecWorkload, VmWrite, VolumeRef,
    },
    Body, Call, CanaveralClient, Uuid,
};
use gpui_kit::App;
use serde_json::{json, Value};

use super::{
    changes::{client, send},
    MutationId,
};
use crate::model::{
    errors::{self, Wording},
    specs::{Backend, Listener, Manager, Platform, RouteEntry, VmEntry},
};

/// The kinds of permanent resource that the Console changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vm,
    Route,
}

impl Kind {
    /// The contract's name of the kind, which its spec's workload names.
    fn name(self) -> &'static str {
        match self {
            Kind::Vm => "vm",
            Kind::Route => "route",
        }
    }
}

/// Where a permanent resource lives: its organisation, its project and
/// itself.
pub type Place = (Id, Id, Id);

fn boot(platform: Platform, image: Id) -> PermanentVmBoot {
    let image = ImageRef { id: image };
    match platform {
        Platform::Linux => PermanentVmBoot::Linux(PermanentVmBootLinux {
            image,
            platform: platform.as_str().into(),
        }),
        Platform::Macos => PermanentVmBoot::Macos(PermanentVmBootMacos {
            image,
            platform: platform.as_str().into(),
        }),
        Platform::Windows => PermanentVmBoot::Windows(PermanentVmBootWindows {
            install_media: image,
            platform: platform.as_str().into(),
            uefi: true,
            vtpm: true,
        }),
    }
}

/// The spec of a virtual machine as its form describes it.
fn vm_spec(entry: &VmEntry) -> VmSpec {
    let resources = &entry.resources;
    VmSpec {
        name: entry.name.clone(),
        schema_version: 1,
        workload: VmSpecWorkload {
            kind: Kind::Vm.name().into(),
            config: PermanentVmConfig {
                architecture: entry.architecture.clone(),
                boot: boot(entry.platform, entry.image),
                resources: PermanentResourceAmounts {
                    cpu_millicores: resources.cpu_millicores,
                    memory_bytes: resources.memory_bytes,
                    disk_bytes: resources.disk_bytes,
                    gpu_memory_bytes: resources.gpu_memory_bytes,
                },
                secrets: entry.secrets.iter().map(|&id| SecretRef { id }).collect(),
                volumes: entry.volumes.iter().map(|&id| VolumeRef { id }).collect(),
            },
        },
    }
}

/// The spec of a route as its form describes it.
fn route_spec(entry: &RouteEntry) -> RouteSpec {
    let listener = match &entry.listener {
        Listener::Https(hostname) => {
            PermanentRouteConfigListener::Https(PermanentRouteConfigListenerHttps {
                hostname: hostname.clone(),
                kind: "https".into(),
            })
        }
        Listener::Tcp(port) => PermanentRouteConfigListener::Tcp(PermanentRouteConfigListenerTcp {
            kind: "tcp".into(),
            port: *port,
        }),
    };
    let backend = match &entry.backend {
        Backend::Service { id, port } => {
            PermanentRouteConfigBackend::Service(PermanentRouteConfigBackendService {
                kind: "service".into(),
                port: port.clone(),
                service_id: *id,
            })
        }
        Backend::Environment { id, port } => {
            PermanentRouteConfigBackend::Environment(PermanentRouteConfigBackendEnvironment {
                kind: "environment".into(),
                port: *port,
                request_id: *id,
            })
        }
    };
    RouteSpec {
        name: entry.name.clone(),
        schema_version: 1,
        workload: RouteSpecWorkload {
            kind: Kind::Route.name().into(),
            config: PermanentRouteConfig {
                audience: entry.audience.clone(),
                backend,
                listener,
            },
        },
    }
}

/// Creates a virtual machine from its form: `createVm`, with a new ID.
pub fn create_vm(
    organisation: Id,
    project: Id,
    entry: &VmEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.create_vm(
        organisation,
        project,
        Uuid::new_v4(),
        VmWrite {
            manager: None,
            spec: vm_spec(entry),
        },
    );
    Ok(send(call, false, reload, cx))
}

/// Creates a route from its form: `createRoute`, with a new ID.
pub fn create_route(
    organisation: Id,
    project: Id,
    entry: &RouteEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.create_route(
        organisation,
        project,
        Uuid::new_v4(),
        RouteWrite {
            manager: None,
            spec: route_spec(entry),
        },
    );
    Ok(send(call, false, reload, cx))
}

/// Whether every field of `input` is in `typed`, what the contract's type made
/// of it, at every level. A null stands for a field left out.
fn covered(input: &Value, typed: &Value) -> bool {
    match (input, typed) {
        (Value::Object(input), Value::Object(typed)) => {
            input.iter().all(|(key, value)| match typed.get(key) {
                Some(typed) => covered(value, typed),
                None => value.is_null(),
            })
        }
        (Value::Array(input), Value::Array(typed)) => input
            .iter()
            .zip(typed)
            .all(|(value, typed)| covered(value, typed)),
        _ => true,
    }
}

/// Reads `value` as the contract's type, if it decodes and names no field
/// that the type does not declare, as the command line tool checks a new
/// spec.
macro_rules! known {
    ($name:ident, $type:ty) => {
        fn $name(value: &Value) -> Option<$type> {
            let decoded: $type = serde_json::from_value(value.clone()).ok()?;
            let typed = serde_json::to_value(&decoded).ok()?;
            covered(value, &typed).then_some(decoded)
        }
    };
}

known!(known_vm, VmSpec);
known!(known_route, RouteSpec);

/// A spec typed as JSON: an object, or the refusal.
fn spec_object(text: &str) -> Result<Value, Wording> {
    match serde_json::from_str(text.trim()) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => Err(errors::SPEC_NOT_JSON),
    }
}

/// Creates a resource of `kind` from a spec typed as JSON, with a new ID. As
/// the command line tool does, a spec that does not decode into the kind's
/// spec, names another kind or has a field this version does not know is
/// refused before anything is sent.
pub fn create_from_json(
    kind: Kind,
    organisation: Id,
    project: Id,
    text: &str,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = spec_object(text)?;
    let workload = match kind {
        Kind::Vm => known_vm(&spec).map(|spec| spec.workload.kind),
        Kind::Route => known_route(&spec).map(|spec| spec.workload.kind),
    };
    if workload.as_deref() != Some(kind.name()) {
        return Err(errors::SPEC_UNKNOWN);
    }
    let client = client(cx)?;
    let body = json!({ "spec": spec });
    let id = Uuid::new_v4();
    let call = match kind {
        Kind::Vm => client
            .create_vm(organisation, project, id, Body::raw(body))
            .untyped(),
        Kind::Route => client
            .create_route(organisation, project, id, Body::raw(body))
            .untyped(),
    };
    Ok(send(call, false, reload, cx))
}

/// Lays `typed` over `target`: an object is laid over key by key, so a key
/// that `typed` lacks stays; anything else replaces what was there.
fn overlay(target: &mut Value, typed: Value) {
    match (target, typed) {
        (Value::Object(target), Value::Object(typed)) => {
            for (key, value) in typed {
                overlay(target.entry(key).or_insert(Value::Null), value);
            }
        }
        (target, typed) => *target = typed,
    }
}

/// References by ID, such as secrets: a reference that was read keeps its
/// object, with any field this version does not know, and a new one is only
/// its ID.
fn references(read: &Value, ids: &[Id]) -> Value {
    let read = read.as_array().cloned().unwrap_or_default();
    Value::Array(
        ids.iter()
            .map(|id| {
                read.iter()
                    .find(|item| item["id"].as_str() == Some(&id.to_string()))
                    .cloned()
                    .unwrap_or_else(|| json!({ "id": id }))
            })
            .collect(),
    )
}

/// Drops the part at `pointer` of `spec` when its `kind` (or `platform`)
/// differs from the one in `typed`, so that no field of the old kind stays
/// beside the new one.
fn replace_if_other(spec: &mut Value, typed: &Value, pointer: &str, tag: &str) {
    let read = spec
        .pointer(pointer)
        .and_then(|part| part.get(tag))
        .cloned();
    let new = typed
        .pointer(pointer)
        .and_then(|part| part.get(tag))
        .cloned();
    if read != new {
        if let Some(part) = spec.pointer_mut(pointer) {
            *part = Value::Null;
        }
    }
}

/// The spec that the edit form makes of `read`: the form's fields laid over
/// it, so that what the form does not cover stays.
fn edited_vm(read: &Value, entry: &VmEntry) -> Value {
    let typed = serde_json::to_value(vm_spec(entry)).unwrap_or_default();
    let mut spec = read.clone();
    replace_if_other(&mut spec, &typed, "/workload/config/boot", "platform");
    let secrets = references(&spec["workload"]["config"]["secrets"], &entry.secrets);
    let volumes = references(&spec["workload"]["config"]["volumes"], &entry.volumes);
    overlay(&mut spec, typed);
    spec["workload"]["config"]["secrets"] = secrets;
    spec["workload"]["config"]["volumes"] = volumes;
    spec
}

/// The spec that the edit form makes of the route `read`.
fn edited_route(read: &Value, entry: &RouteEntry) -> Value {
    let typed = serde_json::to_value(route_spec(entry)).unwrap_or_default();
    let mut spec = read.clone();
    replace_if_other(&mut spec, &typed, "/workload/config/listener", "kind");
    replace_if_other(&mut spec, &typed, "/workload/config/backend", "kind");
    overlay(&mut spec, typed);
    spec
}

/// Sends an edit: `editVm` or `editRoute` with the whole spec, on `version`,
/// as `canaveral permanent edit` sends it.
fn edit(
    kind: Kind,
    (organisation, project, id): Place,
    version: u64,
    spec: Value,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let body = json!({ "spec": spec });
    let call = match kind {
        Kind::Vm => client
            .edit_vm(organisation, project, id, version, Body::raw(body))
            .untyped(),
        Kind::Route => client
            .edit_route(organisation, project, id, version, Body::raw(body))
            .untyped(),
    };
    Ok(send(call, true, reload, cx))
}

/// Edits a virtual machine from its form, on the version that was read. The
/// form is laid over `read`, the spec as the API sent it; an edit that
/// changes nothing is refused before sending.
pub fn edit_vm(
    place: Place,
    version: u64,
    read: &Value,
    entry: &VmEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = edited_vm(read, entry);
    if spec == *read {
        return Err(errors::NOTHING_CHANGED);
    }
    edit(Kind::Vm, place, version, spec, reload, cx)
}

/// Edits a route from its form, as [`edit_vm`] does.
pub fn edit_route(
    place: Place,
    version: u64,
    read: &Value,
    entry: &RouteEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = edited_route(read, entry);
    if spec == *read {
        return Err(errors::NOTHING_CHANGED);
    }
    edit(Kind::Route, place, version, spec, reload, cx)
}

/// Edits a resource of `kind` with a spec typed as JSON, sent as it is, as
/// `canaveral permanent edit` sends a file.
pub fn edit_from_json(
    kind: Kind,
    place: Place,
    version: u64,
    text: &str,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let spec = spec_object(text)?;
    edit(kind, place, version, spec, reload, cx)
}

/// The spec of a resource as compact JSON, for the field that edits it.
pub fn spec_text(spec: &Value) -> String {
    spec.to_string()
}

/// Changes who manages a resource: `manageVm` or `manageRoute`, on the
/// version that was read, as `canaveral permanent adopt` and `release` do.
pub fn manage(
    kind: Kind,
    (organisation, project, id): Place,
    version: u64,
    manager: Manager,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let manager = match manager {
        Manager::Direct => PermanentWriteManager::Direct(PermanentWriteManagerDirect {
            kind: "direct".into(),
        }),
        Manager::Stack(id) => PermanentWriteManager::Stack(PermanentWriteManagerStack {
            id,
            kind: "stack".into(),
        }),
    };
    let body = PermanentManagement { manager };
    let call: Call = match kind {
        Kind::Vm => client
            .manage_vm(organisation, project, id, version, body)
            .untyped(),
        Kind::Route => client
            .manage_route(organisation, project, id, version, body)
            .untyped(),
    };
    Ok(send(call, true, reload, cx))
}

/// Marks a resource for deletion: `deleteVm` or `deleteRoute`, on the
/// version that was read.
pub fn delete(
    kind: Kind,
    (organisation, project, id): Place,
    version: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client: CanaveralClient = client(cx)?;
    let call = match kind {
        Kind::Vm => client
            .delete_vm(organisation, project, id, version)
            .untyped(),
        Kind::Route => client
            .delete_route(organisation, project, id, version)
            .untyped(),
    };
    Ok(send(call, true, reload, cx))
}

#[cfg(test)]
mod tests {
    use canaveral_sdk::types::{PermanentRouteConfigAudience, PermanentVmConfigArchitecture};

    use super::*;
    use crate::model::forms;

    const IMAGE: &str = "1a000000-0000-4000-8000-000000000001";
    const SECRET: &str = "2a000000-0000-4000-8000-000000000001";

    fn read_vm() -> Value {
        json!({
            "name": "build", "schemaVersion": 1, "future": { "kept": true },
            "workload": { "kind": "vm", "config": {
                "architecture": "x86_64",
                "boot": { "platform": "linux", "image": { "id": IMAGE }, "later": 1 },
                "resources": { "cpuMillicores": 1000, "memoryBytes": 1, "diskBytes": 1,
                               "gpuMemoryBytes": 0, "burst": 2 },
                "secrets": [ { "id": SECRET, "mount": "/run/secret" } ],
                "volumes": [],
            } },
        })
    }

    fn entry(platform: Platform) -> VmEntry {
        VmEntry {
            name: "build".into(),
            architecture: PermanentVmConfigArchitecture::X8664,
            platform,
            image: IMAGE.parse().unwrap(),
            resources: forms::amounts("2000, 1 bytes, 1 bytes, 0").unwrap(),
            secrets: vec![SECRET.parse().unwrap()],
            volumes: Vec::new(),
        }
    }

    #[test]
    fn an_edit_keeps_what_the_form_does_not_cover() {
        let edited = edited_vm(&read_vm(), &entry(Platform::Linux));
        let config = &edited["workload"]["config"];
        assert_eq!(config["resources"]["cpuMillicores"], 2000);
        // Fields this version does not know stay, at every level.
        assert_eq!(edited["future"], json!({ "kept": true }));
        assert_eq!(config["boot"]["later"], 1);
        assert_eq!(config["resources"]["burst"], 2);
        assert_eq!(config["secrets"][0]["mount"], "/run/secret");

        // Another platform replaces the boot, without the old one's fields.
        let windows = edited_vm(&read_vm(), &entry(Platform::Windows));
        assert_eq!(
            windows["workload"]["config"]["boot"],
            json!({ "platform": "windows", "installMedia": { "id": IMAGE },
                    "uefi": true, "vtpm": true })
        );

        // The form as read changes nothing.
        let mut same = entry(Platform::Linux);
        same.resources.cpu_millicores = 1000;
        assert_eq!(edited_vm(&read_vm(), &same), read_vm());
    }

    #[test]
    fn a_new_spec_typed_as_json_is_checked_as_the_tool_checks_it() {
        let spec = serde_json::to_value(vm_spec(&entry(Platform::Macos))).unwrap();
        assert!(known_vm(&spec).is_some());
        let mut unknown = spec.clone();
        unknown["workload"]["config"]["future"] = json!(1);
        assert!(known_vm(&unknown).is_none());
        // A null stands for a field left out.
        let mut null = spec;
        null["workload"]["config"]["future"] = Value::Null;
        assert!(known_vm(&null).is_some());

        let route = RouteEntry {
            name: "web".into(),
            listener: Listener::Tcp(5432),
            backend: Backend::Service {
                id: IMAGE.parse().unwrap(),
                port: "db".into(),
            },
            audience: PermanentRouteConfigAudience::MeshOnly,
        };
        let spec = serde_json::to_value(route_spec(&route)).unwrap();
        assert_eq!(
            spec["workload"]["config"],
            json!({ "audience": "mesh_only",
                    "backend": { "kind": "service", "port": "db", "serviceId": IMAGE },
                    "listener": { "kind": "tcp", "port": 5432 } })
        );
        assert!(known_route(&spec).is_some());
        assert_eq!(spec_object("[1]"), Err(errors::SPEC_NOT_JSON));
    }
}
