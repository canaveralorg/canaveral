use super::{permanent, resources::Page, Api, Failure};
use canaveral_sdk::{
    types::{VolumePlacement, VolumeSpec},
    Body,
};
use clap::Subcommand;
use serde_json::{json, Value};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Command {
    Create {
        id: Uuid,
        #[arg(long)]
        spec: PathBuf,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    Grow {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        size_bytes: u64,
    },
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    Recovery {
        id: Uuid,
    },
    ClearHold {
        id: Uuid,
        #[arg(long)]
        copy_id: Uuid,
        #[arg(long)]
        epoch: u64,
    },
    DiscardCopy {
        id: Uuid,
        #[arg(long)]
        copy_id: Uuid,
        #[arg(long)]
        epoch: u64,
    },
    Watch {
        #[arg(long, allow_hyphen_values = true)]
        cursor: Option<String>,
    },
}

impl Command {
    pub(super) async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Create { id, spec } => {
                let spec: VolumeSpec = super::decode_known(&permanent::read_spec(&spec)?)
                    .filter(placement_known)
                    .ok_or_else(|| crate::local("invalid volume spec"))?;
                client
                    .create_volume(org, project, id, Body::raw(json!(spec)))
                    .untyped()
                    .untyped()
                    .untyped()
            }
            Self::List(page) => client
                .list_volumes(org, project, page.into())
                .untyped()
                .untyped()
                .untyped(),
            Self::Show { id } => client.get_volume(org, project, id).untyped(),
            Self::Grow {
                id,
                version,
                size_bytes,
            } => {
                let body = json!({"sizeBytes": size_bytes});
                client
                    .grow_volume(org, project, id, version, Body::raw(body))
                    .untyped()
            }
            Self::Delete { id, version } => client.delete_volume(org, project, id, version),
            Self::Recovery { id } => client.get_volume_recovery(org, project, id).untyped(),
            Self::ClearHold { id, copy_id, epoch } => {
                let body = json!({"copyId": copy_id, "epoch": epoch});
                client
                    .clear_volume_hold(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::DiscardCopy { id, copy_id, epoch } => {
                let body = json!({"copyId": copy_id, "epoch": epoch});
                client
                    .discard_volume_copy(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::Watch { cursor } => {
                return permanent::watch(api, "volume", org, project, cursor).await
            }
        };
        api.send(call).await
    }
}

/// Whether the placement is one that the API defines, with a copy count that
/// fits the 16 bits the API keeps for it.
fn placement_known(spec: &VolumeSpec) -> bool {
    match &spec.placement {
        VolumePlacement::Local(local) => local.kind == "local",
        VolumePlacement::Scheduled(scheduled) => scheduled.kind == "scheduled",
        VolumePlacement::Replicated(replicated) => {
            replicated.kind == "replicated" && u16::try_from(replicated.copies).is_ok()
        }
    }
}
