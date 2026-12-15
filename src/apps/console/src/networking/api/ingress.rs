//! What a route publishes: the hostname claim of an HTTPS route and the
//! publication of a TCP one, as `canaveral ingress project` makes them. A
//! claim and a publication are made on the route's generation; verifying and
//! withdrawing a claim, and withdrawing a publication, on the claim's own
//! generation.

use canaveral_sdk::types::{ClaimHostname, Id, IngressPublish, IngressPublishBindsItem};
use gpui_kit::App;

use super::{
    changes::{client, send},
    permanent::Place,
    MutationId,
};
use crate::model::errors::Wording;

/// Claims the exact hostname of an HTTPS route, served by `nodes`:
/// `claimHostname`, on the route's generation.
pub fn claim_hostname(
    (organisation, project, route): Place,
    route_generation: u64,
    nodes: Vec<Id>,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.claim_hostname(
        organisation,
        project,
        route,
        ClaimHostname {
            nodes,
            route_generation,
        },
    );
    Ok(send(call, true, reload, cx))
}

/// Makes the installation look up the hostname's TXT record and commit what
/// it finds: `verifyHostname`, on the claim's generation. Each verification
/// is a new operation, as the contract asks for a new observation.
pub fn verify_hostname(
    (organisation, project, route): Place,
    generation: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.verify_hostname(organisation, project, route, generation);
    Ok(send(call, true, reload, cx))
}

/// Withdraws the hostname claim: `withdrawHostname`, on the claim's
/// generation.
pub fn withdraw_hostname(
    (organisation, project, route): Place,
    generation: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.withdraw_hostname(organisation, project, route, generation);
    Ok(send(call, true, reload, cx))
}

/// Reserves a TCP publication on `binds`, each a node and its addresses:
/// `publishIngress`, on the route's generation.
pub fn publish(
    (organisation, project, route): Place,
    route_generation: u64,
    binds: Vec<(Id, Vec<String>)>,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let binds = binds
        .into_iter()
        .map(|(node_id, addresses)| IngressPublishBindsItem { addresses, node_id })
        .collect();
    let call = client(cx)?.publish_ingress(
        organisation,
        project,
        route,
        IngressPublish {
            binds,
            route_generation,
        },
    );
    Ok(send(call, true, reload, cx))
}

/// Withdraws a TCP publication: `withdrawIngress`, on the claim's
/// generation.
pub fn withdraw_publication(
    (organisation, project, route): Place,
    claim_generation: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.withdraw_ingress(organisation, project, route, claim_generation);
    Ok(send(call, true, reload, cx))
}
