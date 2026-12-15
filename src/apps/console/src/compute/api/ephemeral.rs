//! The changes of an ephemeral request: cancel one that waits, and renew or
//! release its lease. Each names the request's generation as it was read, so
//! the API refuses a change of a request that has moved on.

use canaveral_sdk::types::{EphemeralGeneration, EphemeralRenew};
use gpui_kit::App;

use super::{
    changes::{client, send},
    permanent::Place,
    MutationId,
};
use crate::model::errors::Wording;

/// Cancels a request that waits: `cancelEphemeral`.
pub fn cancel_ephemeral(
    (organisation, project, request): Place,
    generation: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.cancel_ephemeral(
        organisation,
        project,
        request,
        EphemeralGeneration { generation },
    );
    Ok(send(call, true, reload, cx))
}

/// Renews a lease to last `ttl_seconds` from now: `renewEphemeral`.
pub fn renew_ephemeral(
    (organisation, project, request): Place,
    generation: u64,
    ttl_seconds: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.renew_ephemeral(
        organisation,
        project,
        request,
        EphemeralRenew {
            generation,
            ttl_seconds,
        },
    );
    Ok(send(call, true, reload, cx))
}

/// Releases a lease before its deadline: `releaseEphemeral`.
pub fn release_ephemeral(
    (organisation, project, request): Place,
    generation: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.release_ephemeral(
        organisation,
        project,
        request,
        EphemeralGeneration { generation },
    );
    Ok(send(call, true, reload, cx))
}
