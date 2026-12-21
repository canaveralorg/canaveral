use super::{resources::Page, Api, Failure};
use canaveral_sdk::types::{DatabaseBinding, DatabaseEngine, DatabaseSpec};
use clap::{Subcommand, ValueEnum};
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone, ValueEnum)]
pub(super) enum Engine {
    Postgresql,
    Sqlite,
}

#[derive(Subcommand)]
pub(super) enum Command {
    Create {
        id: Uuid,
        #[arg(long)]
        name: String,
        #[arg(long)]
        engine: Engine,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    Connect {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        service: Uuid,
    },
    Disconnect {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

impl Command {
    pub(super) async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Create { id, name, engine } => {
                let engine = match engine {
                    Engine::Postgresql => DatabaseEngine::Postgresql,
                    Engine::Sqlite => DatabaseEngine::Sqlite,
                };
                client
                    .create_database(org, project, id, DatabaseSpec { name, engine })
                    .untyped()
            }
            Self::List(page) => client.list_databases(org, project, page.into()).untyped(),
            Self::Show { id } => client.get_database(org, project, id).untyped(),
            Self::Connect {
                id,
                version,
                service,
            } => client
                .bind_database(
                    org,
                    project,
                    id,
                    version,
                    DatabaseBinding {
                        service_id: Some(service),
                    },
                )
                .untyped(),
            Self::Disconnect { id, version } => client
                .bind_database(
                    org,
                    project,
                    id,
                    version,
                    DatabaseBinding { service_id: None },
                )
                .untyped(),
        };
        api.send(call).await
    }
}
