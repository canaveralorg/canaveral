//! The changes of the Databases screen: create a managed database, and
//! connect it to a service of its project or disconnect it. A connection is
//! `bindDatabase` on the version that was read, with the service's ID, or an
//! explicit null to disconnect.

use canaveral_sdk::{
    types::{DatabaseBinding, DatabaseSpec, Id},
    Uuid,
};
use gpui_kit::App;

use super::{
    changes::{client, send},
    MutationId,
};
use crate::model::{databases::DatabaseEntry, errors::Wording};

/// Creates a database from its form: `createDatabase`, with a new ID. It
/// starts without a connection. Then, or after a lost answer that cannot be
/// tried again, `reload` reads the list again.
pub fn create_database(
    organisation: Id,
    project: Id,
    entry: &DatabaseEntry,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.create_database(
        organisation,
        project,
        Uuid::new_v4(),
        DatabaseSpec {
            engine: entry.engine.clone(),
            name: entry.name.clone(),
        },
    );
    Ok(send(call, false, reload, cx))
}

/// Saves which service a database is meant for: `bindDatabase` on `version`,
/// with `service` or, for `None`, an explicit null that disconnects it. A
/// version that changed meanwhile reads the list again, as a done change
/// does.
pub fn bind_database(
    (organisation, project, database): (Id, Id, Id),
    version: u64,
    service: Option<Id>,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.bind_database(
        organisation,
        project,
        database,
        version,
        DatabaseBinding {
            service_id: service,
        },
    );
    Ok(send(call, true, reload, cx))
}
