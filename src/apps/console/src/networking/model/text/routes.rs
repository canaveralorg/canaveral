//! What the Routes screens say: the routes of a project, one of them, the
//! hostname claim of an HTTPS route and the publication of a TCP one.

use canaveral_sdk::types::{
    HostnameCertificateStatusState, HostnameState, HostnameStatus, HostnameVerificationResult, Id,
    IngressStatus, IngressStatusReason, IngressStatusState, PermanentRouteConfigAudience,
    PermanentRouteConfigBackend, PermanentRouteConfigListener, RouteResource,
};

use super::permanent;
use crate::model::{format, specs};

pub const LIST: &str = "Routes";
pub const LOADING: &str = "Loading routes…";
pub const EMPTY: &str = "This project has no route.";
pub const NEW: &str = "New route";
pub const NEW_INTRO: &str = "A route takes traffic for an HTTPS hostname or a TCP port and sends it to a service or an ephemeral request of the project.";
pub const NEW_JSON_TITLE: &str = "New route from JSON";
pub const EDIT_TITLE: &str = "Edit route";
pub const EDIT_INTRO: &str = "Saving sends the whole spec on the version shown. Fields that this form does not show are kept as they are.";
pub const EDIT_JSON_TITLE: &str = "Edit route as JSON";
pub const DELETE_TITLE: &str = "Delete route";
pub const DELETE_INTRO: &str = "The route is marked for deletion. The installation removes it once its hostname claim or publication is withdrawn.";

pub const LISTENER: &str = "Listens on";
pub const HTTPS: &str = "HTTPS, on a hostname";
pub const TCP: &str = "TCP, on a port";
pub const ADDRESS: &str = "Hostname (HTTPS) or port (TCP)";
pub const BACKEND: &str = "Sends to";
pub const SERVICE: &str = "A service";
pub const ENVIRONMENT: &str = "An ephemeral request";
pub const TARGET: &str = "Service or ephemeral request ID";
pub const PORT: &str = "Port: a service's port name, or a port number";
pub const AUDIENCE: &str = "Audience";

pub const DETAILS_SECTION: &str = "Details";
pub const ROUTE_LOADING: &str = "Loading the route…";

pub const HOSTNAME_SECTION: &str = "Hostname";
pub const HOSTNAME_LOADING: &str = "Loading the hostname claim…";
pub const NO_HOSTNAME: &str = "No hostname is claimed for this route.";
pub const CLAIM: &str = "Claim hostname";
pub const CLAIM_TITLE: &str = "Claim the hostname";
pub const CLAIM_INTRO: &str = "This claims the route's exact hostname for the project. Name the ingress nodes that serve it; each needs the shared web ports reserved.";
pub const NODES: &str = "Serving node IDs, separated by commas";
pub const VERIFY: &str = "Verify";
pub const VERIFY_TITLE: &str = "Verify the hostname";
pub const VERIFY_INTRO: &str =
    "The installation looks up the TXT record and keeps what it finds. Publish the record first.";
pub const WITHDRAW_HOSTNAME: &str = "Withdraw hostname";
pub const WITHDRAW_HOSTNAME_TITLE: &str = "Withdraw the hostname claim";
pub const WITHDRAW_HOSTNAME_INTRO: &str =
    "The project stops holding the hostname. Another project may then claim it.";
pub const WITHDRAW: &str = "Withdraw";

pub const PUBLICATION_SECTION: &str = "Publication";
pub const PUBLICATION_LOADING: &str = "Loading the publication…";
pub const PUBLISH: &str = "Publish";
pub const PUBLISH_TITLE: &str = "Publish the TCP port";
pub const PUBLISH_INTRO: &str = "This reserves the route's port on the addresses given. Each address must be delegated to the project on its node.";
pub const BINDS: &str = "Binds: node ID@address, separated by commas";
pub const WITHDRAW_PUBLICATION: &str = "Withdraw publication";
pub const WITHDRAW_PUBLICATION_TITLE: &str = "Withdraw the publication";
pub const WITHDRAW_PUBLICATION_INTRO: &str =
    "The installation stops listening on the port once the connections have closed.";

pub const HOSTNAME: &str = "Hostname";
pub const CLAIM_STATE: &str = "Claim";
pub const TXT_NAME: &str = "TXT record";
pub const TXT_VALUE: &str = "TXT value";
pub const VERIFICATION: &str = "Verification";
pub const CERTIFICATE: &str = "Certificate";
pub const SERVING_NODES: &str = "Serving nodes";
pub const READY_NODES: &str = "Ready nodes";
pub const PORT_LABEL: &str = "Port";
pub const REASON: &str = "Reason";
pub const CLAIM_GENERATION: &str = "Claim generation";
pub const NOT_YET: &str = "Not yet";
pub const NONE: &str = "None";

pub fn audience(audience: &PermanentRouteConfigAudience) -> String {
    match audience {
        PermanentRouteConfigAudience::Public => "Anyone".into(),
        PermanentRouteConfigAudience::ProjectMembers => "Members of the project".into(),
        PermanentRouteConfigAudience::MeshOnly => "Only the installation's mesh".into(),
        PermanentRouteConfigAudience::Unknown(other) => format!("Other ({other})"),
    }
}

pub fn audience_options() -> Vec<(String, String)> {
    specs::AUDIENCES
        .iter()
        .map(|option| (format!("audience-{}", option.as_str()), audience(option)))
        .collect()
}

pub fn listener(route: &RouteResource) -> String {
    match &route.spec.workload.config.listener {
        PermanentRouteConfigListener::Https(https) => format!("HTTPS {}", https.hostname),
        PermanentRouteConfigListener::Tcp(tcp) => format!("TCP port {}", tcp.port),
    }
}

pub fn backend(route: &RouteResource) -> String {
    match &route.spec.workload.config.backend {
        PermanentRouteConfigBackend::Service(service) => {
            format!("service {}, port {}", service.service_id, service.port)
        }
        PermanentRouteConfigBackend::Environment(environment) => format!(
            "ephemeral request {}, port {}",
            environment.request_id, environment.port
        ),
    }
}

/// Whether the route listens on a hostname rather than a TCP port.
pub fn is_https(route: &RouteResource) -> bool {
    matches!(
        route.spec.workload.config.listener,
        PermanentRouteConfigListener::Https(_)
    )
}

fn publication_state(state: &IngressStatusState) -> String {
    match state {
        IngressStatusState::Inert => "not published".into(),
        IngressStatusState::Pending => "publication pending".into(),
        IngressStatusState::Serving => "serving".into(),
        IngressStatusState::Withdrawing => "being withdrawn".into(),
        IngressStatusState::Unknown(other) => format!("publication in another state ({other})"),
    }
}

fn publication_reason(reason: &IngressStatusReason) -> String {
    use IngressStatusReason::*;
    let text = match reason {
        PublicationRequired => "it has to be published",
        ListenerPending => "the listener is being set up",
        BackendUnresolved => "its backend is not resolved",
        NoReadyReplica => "no replica of its backend is ready",
        NodeUnavailable => "a node is unavailable",
        NodeBindingWithdrawn => "a node's binding was withdrawn",
        BindAddressRevoked => "an address was revoked",
        DelegationRevoked => "the port's delegation was revoked",
        WithdrawalPending => "its withdrawal is pending",
        Serving => "it serves",
        ProjectConnectionShareExhausted => "the project's share of connections is used up",
        NodeConnectionLimitExhausted => "the node's connections are used up",
        ConnectionSharePending => "its share of connections is pending",
        DescriptorLimitInsufficient => "the node cannot open enough connections",
        ListenerAddressInUse => "the address is in use on the node",
        Unknown(other) => return format!("a reason this Console does not know ({other})"),
    };
    text.into()
}

/// Where publication stands, as the route reports it, for its row.
fn route_publication(route: &RouteResource) -> String {
    match route.ingress_routes.as_deref().and_then(<[_]>::first) {
        Some(status) => publication_state(&status.state),
        None => "not published".into(),
    }
}

pub fn row_detail(route: &RouteResource) -> String {
    format!(
        "{}, to {}, {}, {}",
        listener(route),
        backend(route),
        permanent::state(&route.state),
        route_publication(route)
    )
}

pub fn row_name(route: &RouteResource) -> String {
    format!("{}, {}", route.spec.name, row_detail(route))
}

pub fn open(route: &RouteResource) -> String {
    format!("Open route {}", route.spec.name)
}

/// Every part of a route, under a plain label.
pub fn details(route: &RouteResource) -> Vec<(&'static str, String)> {
    vec![
        (super::NAME, route.spec.name.clone()),
        (permanent::STATE, permanent::state(&route.state)),
        (LISTENER, listener(route)),
        (BACKEND, backend(route)),
        (AUDIENCE, audience(&route.spec.workload.config.audience)),
        (PUBLICATION_SECTION, route_publication(route)),
        (permanent::MANAGED_BY, permanent::manager(&route.managed_by)),
        (
            permanent::DRIFT,
            route
                .drift
                .as_ref()
                .map(permanent::manager)
                .unwrap_or_else(|| NONE.into()),
        ),
        (
            permanent::CONDITIONS,
            permanent::conditions(&route.conditions),
        ),
        (permanent::VERSION, route.version.to_string()),
        (permanent::GENERATION, route.generation.to_string()),
        (permanent::ID, route.id.to_string()),
    ]
}

fn hostname_state(state: &HostnameState) -> String {
    match state {
        HostnameState::Pending => "Pending: waiting for its proof".into(),
        HostnameState::Verified => "Verified".into(),
        HostnameState::Active => "Active".into(),
        HostnameState::Withdrawing => "Being withdrawn".into(),
        HostnameState::Released => "Released".into(),
        HostnameState::Unknown(other) => format!("Other state ({other})"),
    }
}

fn verification(result: &HostnameVerificationResult) -> String {
    use HostnameVerificationResult::*;
    let text = match result {
        Matched => "the record matched",
        TokenMissing => "the record was not found, or its value differs",
        LookupFailed => "the lookup failed",
        LookupTimedOut => "the lookup timed out",
        AnswerLimitExceeded => "the answer was too large",
        InvalidAnswer => "the answer was not valid",
        HostnameUnavailable => "another project holds the hostname",
        Unknown(other) => return format!("a result this Console does not know ({other})"),
    };
    text.into()
}

fn certificate(state: &HostnameCertificateStatusState) -> String {
    use HostnameCertificateStatusState::*;
    let text = match state {
        NotRequested => "Not requested",
        Issuing => "Being issued",
        Ready => "Ready",
        Renewing => "Being renewed",
        Expired => "Expired",
        Failed => "Failed",
        Withdrawing => "Being withdrawn",
        Unknown(other) => return format!("Other state ({other})"),
    };
    text.into()
}

fn nodes(nodes: &[Id]) -> String {
    let list = specs::id_list(nodes.iter().copied());
    if list.is_empty() {
        NONE.into()
    } else {
        list
    }
}

/// What a hostname claim needs and where it stands, under plain labels.
pub fn hostname(status: &HostnameStatus) -> Vec<(&'static str, String)> {
    vec![
        (HOSTNAME, status.hostname.clone()),
        (CLAIM_STATE, hostname_state(&status.state)),
        (TXT_NAME, status.txt_name.clone()),
        (TXT_VALUE, status.txt_value.clone()),
        (
            VERIFICATION,
            match &status.verification {
                None => NOT_YET.into(),
                Some(verification) => format!(
                    "On {}, {} (node {})",
                    format::moment(verification.observed_at),
                    self::verification(&verification.result),
                    verification.verifier.node_id
                ),
            },
        ),
        (CERTIFICATE, certificate(&status.certificate.state)),
        (SERVING_NODES, nodes(&status.nodes)),
        (READY_NODES, nodes(&status.ready_nodes)),
        (CLAIM_GENERATION, status.generation.to_string()),
    ]
}

/// What to do to prove the claim.
pub fn proof(status: &HostnameStatus) -> Vec<String> {
    vec![format!(
        "Publish a TXT record named {} with the value {}, then choose Verify.",
        status.txt_name, status.txt_value
    )]
}

/// Where a TCP publication stands, under plain labels.
pub fn publication(status: &IngressStatus) -> Vec<(&'static str, String)> {
    let mut state = publication_state(&status.state);
    if let Some(first) = state.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    vec![
        (permanent::STATE, state),
        (REASON, publication_reason(&status.reason)),
        (
            PORT_LABEL,
            status
                .port
                .map(|port| port.to_string())
                .unwrap_or_else(|| NONE.into()),
        ),
        (
            CLAIM_GENERATION,
            status
                .claim_generation
                .map(|generation| generation.to_string())
                .unwrap_or_else(|| NONE.into()),
        ),
    ]
}
