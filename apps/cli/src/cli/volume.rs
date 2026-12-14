use super::{permanent, resources::Page, Api, Failure};
use canaveral_domain::VolumeSpec;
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
                let spec: VolumeSpec = serde_json::from_value(permanent::read_spec(&spec)?)
                    .map_err(|_| crate::local("invalid volume spec"))?;
                client.create_volume(org, project, id, json!(spec))
            }
            Self::List(page) => client.list_volumes(org, project, page.into()),
            Self::Show { id } => client.get_volume(org, project, id),
            Self::Grow {
                id,
                version,
                size_bytes,
            } => {
                let body = json!({"sizeBytes": size_bytes});
                client.grow_volume(org, project, id, version, body)
            }
            Self::Delete { id, version } => client.delete_volume(org, project, id, version),
            Self::Recovery { id } => client.get_volume_recovery(org, project, id),
            Self::ClearHold { id, copy_id, epoch } => {
                let body = json!({"copyId": copy_id, "epoch": epoch});
                client.clear_volume_hold(org, project, id, body)
            }
            Self::DiscardCopy { id, copy_id, epoch } => {
                let body = json!({"copyId": copy_id, "epoch": epoch});
                client.discard_volume_copy(org, project, id, body)
            }
            Self::Watch { cursor } => {
                return permanent::watch(api, "volume", org, project, cursor).await
            }
        };
        api.send(call).await
    }
}
