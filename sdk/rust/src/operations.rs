//! One method per API operation. A method carries the operation's
//! `operationId` in snake_case. Its route comes from `generated/routes.rs`,
//! which `canaveral-sdk-codegen` writes from `api/openapi.yaml`, and
//! `tests/contract.rs` compares every route with the contract.

use crate::client::{Call, CanaveralClient};
use crate::generated::routes;
use serde_json::Value;
use uuid::Uuid;

/// Where the API serves an operation and what the operation takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Route {
    /// The `operationId` in the API description.
    pub operation_id: &'static str,
    pub method: &'static str,
    /// Path template below `/api/v1`.
    pub path: &'static str,
    pub query: &'static [&'static str],
    /// The operation takes the resource version as `If-Match`.
    pub versioned: bool,
    /// The operation takes a JSON body.
    pub body: bool,
}

/// Every operation that this SDK covers.
pub fn routes() -> impl Iterator<Item = &'static Route> {
    routes::ROUTES.iter()
}

/// Query parameters of an operation.
pub(crate) trait QueryOptions {
    const NAMES: &'static [&'static str];
    fn pairs(self) -> Vec<(&'static str, String)>;
}

macro_rules! options {
    ($(
        $(#[$doc:meta])*
        $name:ident { $($(#[$field_doc:meta])* $field:ident: $type:ty => $query:literal,)+ }
    )+) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, Default, Eq, PartialEq)]
        pub struct $name { $($(#[$field_doc])* pub $field: $type,)+ }

        impl QueryOptions for $name {
            const NAMES: &'static [&'static str] = &[$($query),+];

            fn pairs(self) -> Vec<(&'static str, String)> {
                let mut pairs = Vec::new();
                $(self.$field.add_to(&mut pairs, $query);)+
                pairs
            }
        }

        #[cfg(feature = "testing")]
        impl $name {
            fn sample() -> Self {
                Self { $($field: Sample::sample($query),)+ }
            }
        }
    )+};
}

trait QueryValue {
    fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str);
}

macro_rules! plain_values {
    ($($type:ty),+) => {$(
        impl QueryValue for $type {
            fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str) {
                pairs.push((name, self.to_string()));
            }
        }
    )+};
}
plain_values!(bool, u16, u64, String, Uuid);

impl<T: QueryValue> QueryValue for Option<T> {
    fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str) {
        if let Some(value) = self {
            value.add_to(pairs, name);
        }
    }
}

/// Array parameters use OpenAPI's form style without explode: one
/// comma-separated value.
impl QueryValue for Vec<Uuid> {
    fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str) {
        if !self.is_empty() {
            let ids: Vec<_> = self.iter().map(Uuid::to_string).collect();
            pairs.push((name, ids.join(",")));
        }
    }
}

/// Which host-local output [`CanaveralClient::get_service`] reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServiceOutput {
    /// Prefer the tail of the last container that exited.
    LastExit,
    /// Prefer the tail of the running container.
    Running,
}

impl QueryValue for ServiceOutput {
    fn add_to(self, pairs: &mut Vec<(&'static str, String)>, name: &'static str) {
        let value = match self {
            Self::LastExit => "last_exit",
            Self::Running => "running",
        };
        pairs.push((name, value.to_owned()));
    }
}

options! {
    /// A page of a list. See [`crate::collect_pages`] to read all of them.
    ListOptions {
        /// `next_cursor` of the previous page.
        cursor: Option<String> => "cursor",
        /// Between 1 and 200. The API defaults to 50.
        limit: Option<u16> => "limit",
    }
    /// A page of the members of an organisation that a project can admit.
    GrantCandidateOptions {
        /// Project IDs are unique within an organisation, so this is required.
        organisation_id: Uuid => "organisationId",
        cursor: Option<String> => "cursor",
        limit: Option<u16> => "limit",
    }
    /// Options of [`CanaveralClient::get_service`].
    ServiceOptions {
        /// Read bounded output from the host. `None` skips the host read.
        output: Option<ServiceOutput> => "output",
    }
    /// Options of [`CanaveralClient::remove_node`].
    RemoveNodeOptions {
        /// Remove the node although it still holds reservations.
        force: bool => "force",
    }
    /// The workload that [`CanaveralClient::explain_placement`] previews.
    PlacementOptions {
        architecture: String => "architecture",
        role: String => "role",
        bucket: String => "bucket",
        cpu_millicores: u64 => "cpuMillicores",
        memory_bytes: u64 => "memoryBytes",
        disk_bytes: u64 => "diskBytes",
        gpu_memory_bytes: u64 => "gpuMemoryBytes",
        organisation_id: Option<Uuid> => "organisationId",
        workload_kind: Option<String> => "workloadKind",
        preemptible: Option<bool> => "preemptible",
        failover: Option<bool> => "failover",
        required_node: Option<Uuid> => "requiredNode",
        excluded_nodes: Vec<Uuid> => "excludedNodes",
    }
}

/// A sample value of a path or query parameter, derived from its name in the
/// API description, for the contract test.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub fn sample_id(name: &str) -> Uuid {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(name.as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    uuid::Builder::from_random_bytes(bytes).into_uuid()
}

/// `organisation_id` as the API description names it: `organisationId`.
#[cfg(feature = "testing")]
fn camel(snake: &str) -> String {
    let mut parts = snake.split('_');
    let mut name = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let mut letters = part.chars();
        name.extend(letters.next().map(|first| first.to_ascii_uppercase()));
        name.push_str(letters.as_str());
    }
    name
}

/// A sample value of each type of query parameter.
#[cfg(feature = "testing")]
trait Sample {
    fn sample(name: &'static str) -> Self;
}

#[cfg(feature = "testing")]
mod samples {
    use super::{sample_id, Sample, ServiceOutput};
    use uuid::Uuid;

    impl Sample for String {
        fn sample(name: &'static str) -> Self {
            format!("{name}-value")
        }
    }
    impl Sample for u16 {
        fn sample(_: &'static str) -> Self {
            7
        }
    }
    impl Sample for u64 {
        fn sample(_: &'static str) -> Self {
            9
        }
    }
    impl Sample for bool {
        fn sample(_: &'static str) -> Self {
            true
        }
    }
    impl Sample for Uuid {
        fn sample(name: &'static str) -> Self {
            sample_id(name)
        }
    }
    impl Sample for ServiceOutput {
        fn sample(_: &'static str) -> Self {
            Self::Running
        }
    }
    impl<T: Sample> Sample for Option<T> {
        fn sample(name: &'static str) -> Self {
            Some(T::sample(name))
        }
    }
    impl Sample for Vec<Uuid> {
        fn sample(name: &'static str) -> Self {
            vec![sample_id(name), sample_id(&format!("{name}+"))]
        }
    }
}

macro_rules! or {
    ($default:expr) => {
        $default
    };
    ($default:expr, $value:expr) => {
        $value
    };
}

/// Whether two lists of names are equal, at compile time.
const fn same_names(left: &[&str], right: &[&str]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        let (a, b) = (left[index].as_bytes(), right[index].as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut byte = 0;
        while byte < a.len() {
            if a[byte] != b[byte] {
                return false;
            }
            byte += 1;
        }
        index += 1;
    }
    true
}

/// The number of `{parameter}` segments of a path template.
const fn path_parameters(path: &str) -> usize {
    let bytes = path.as_bytes();
    let (mut count, mut index) = (0, 0);
    while index < bytes.len() {
        if bytes[index] == b'{' {
            count += 1;
        }
        index += 1;
    }
    count
}

/// One method per operation. The route comes from the table generated from
/// the contract; the compiler checks that each signature matches it.
macro_rules! operations {
    ($(
        $(#[$doc:meta])*
        $name:ident: $route:ident ($($param:ident),*)
        $(if_match [$version:ident])?
        $(query [$options:ident: $options_type:ident])?
        $(json [$body:ident])?;
    )+) => {
        $(
            const _: () = assert!(
                routes::$route.versioned == or!(false $(, { let _ = stringify!($version); true })?)
                    && routes::$route.body == or!(false $(, { let _ = stringify!($body); true })?)
                    && same_names(
                        routes::$route.query,
                        or!(&[] $(, <$options_type as QueryOptions>::NAMES)?),
                    )
                    && path_parameters(routes::$route.path) == <[&str]>::len(&[$(stringify!($param)),*]),
                concat!("the signature of ", stringify!($name), " does not match the contract"),
            );
        )+

        impl CanaveralClient {$(
            $(#[$doc])*
            #[doc = ""]
            #[doc = routes::route_doc!($route)]
            pub fn $name(
                &self
                $(, $param: Uuid)*
                $(, $version: u64)?
                $(, $options: $options_type)?
                $(, $body: Value)?
            ) -> Call {
                Call::new(self, &routes::$route, &[$($param.to_string()),*])
                    $(.version($version))?
                    $(.query($options.pairs()))?
                    $(.body($body))?
            }
        )+}

        #[cfg(feature = "testing")]
        impl CanaveralClient {
            /// One call of each operation above with sample arguments, for the
            /// contract test. A path parameter's value is [`sample_id`] of its
            /// name in the API description.
            #[doc(hidden)]
            pub fn sample_calls(&self) -> Vec<Call> {
                vec![$(
                    self.$name(
                        $(sample_id(&camel(stringify!($param))),)*
                        $({ let _ = stringify!($version); 3 },)?
                        $(<$options_type>::sample(),)?
                        $({ let _ = stringify!($body); serde_json::json!({"sample": routes::$route.operation_id}) },)?
                    ),
                )+]
            }
        }
    };
}

operations! {
    /// Claim the lease key.
    issue_lease_key: ISSUE_LEASE_KEY
        (organisation_id, project_id, request_id, lease_id) json [body];
    /// Discover a lease's target capabilities.
    get_capabilities: GET_CAPABILITIES
        (organisation_id, project_id, request_id, lease_id);
    /// List volumes.
    list_volumes: LIST_VOLUMES
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a volume.
    get_volume: GET_VOLUME
        (organisation_id, project_id, resource_id);
    /// Create a volume.
    create_volume: CREATE_VOLUME
        (organisation_id, project_id, resource_id) json [body];
    /// Grow a volume.
    grow_volume: GROW_VOLUME
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// Mark a volume for deletion.
    delete_volume: DELETE_VOLUME
        (organisation_id, project_id, resource_id) if_match [version];
    /// Read recovery status for a volume copy.
    get_volume_recovery: GET_VOLUME_RECOVERY
        (organisation_id, project_id, resource_id);
    /// Record an operator clear of a volume hold.
    clear_volume_hold: CLEAR_VOLUME_HOLD
        (organisation_id, project_id, resource_id) json [body];
    /// Record operator discard of a stale volume copy.
    discard_volume_copy: DISCARD_VOLUME_COPY
        (organisation_id, project_id, resource_id) json [body];
    /// List VMs.
    list_vms: LIST_VMS
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a VM.
    get_vm: GET_VM
        (organisation_id, project_id, resource_id);
    /// Create a VM.
    create_vm: CREATE_VM
        (organisation_id, project_id, resource_id) json [body];
    /// Edit the desired state of a VM.
    edit_vm: EDIT_VM
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// Mark a VM for deletion.
    delete_vm: DELETE_VM
        (organisation_id, project_id, resource_id) if_match [version];
    /// Set who manages a VM.
    manage_vm: MANAGE_VM
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// List services.
    list_services: LIST_SERVICES
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a service.
    get_service: GET_SERVICE
        (organisation_id, project_id, resource_id) query [options: ServiceOptions];
    /// Create a service.
    create_service: CREATE_SERVICE
        (organisation_id, project_id, resource_id) json [body];
    /// Edit the desired state of a service.
    edit_service: EDIT_SERVICE
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// Mark a service for deletion.
    delete_service: DELETE_SERVICE
        (organisation_id, project_id, resource_id) if_match [version];
    /// Set who manages a service.
    manage_service: MANAGE_SERVICE
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// List routes.
    list_routes: LIST_ROUTES
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a route.
    get_route: GET_ROUTE
        (organisation_id, project_id, resource_id);
    /// Create a route.
    create_route: CREATE_ROUTE
        (organisation_id, project_id, resource_id) json [body];
    /// Edit the desired state of a route.
    edit_route: EDIT_ROUTE
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// Mark a route for deletion.
    delete_route: DELETE_ROUTE
        (organisation_id, project_id, resource_id) if_match [version];
    /// Set who manages a route.
    manage_route: MANAGE_ROUTE
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// List ephemeral requests.
    list_ephemeral: LIST_EPHEMERAL
        (organisation_id, project_id) query [page: ListOptions];
    /// Read an ephemeral request.
    get_ephemeral: GET_EPHEMERAL
        (organisation_id, project_id, request_id);
    /// Submit an ephemeral request.
    submit_ephemeral: SUBMIT_EPHEMERAL
        (organisation_id, project_id, request_id) json [body];
    /// Cancel a waiting ephemeral request.
    cancel_ephemeral: CANCEL_EPHEMERAL
        (organisation_id, project_id, request_id) json [body];
    /// Renew an ephemeral lease.
    renew_ephemeral: RENEW_EPHEMERAL
        (organisation_id, project_id, request_id) json [body];
    /// Release an ephemeral lease.
    release_ephemeral: RELEASE_EPHEMERAL
        (organisation_id, project_id, request_id) json [body];
    /// Explain placement for an ephemeral request.
    explain_ephemeral: EXPLAIN_EPHEMERAL
        (organisation_id, project_id, request_id);
    /// Get organisation ephemeral policy.
    get_organisation_ephemeral_policy: GET_ORGANISATION_EPHEMERAL_POLICY
        (organisation_id);
    /// Set organisation ephemeral policy.
    set_organisation_ephemeral_policy: SET_ORGANISATION_EPHEMERAL_POLICY
        (organisation_id) json [body];
    /// Get project ephemeral policy.
    get_project_ephemeral_policy: GET_PROJECT_EPHEMERAL_POLICY
        (organisation_id, project_id);
    /// Set project ephemeral policy.
    set_project_ephemeral_policy: SET_PROJECT_EPHEMERAL_POLICY
        (organisation_id, project_id) json [body];
    /// Get organisation ephemeral ceiling.
    get_organisation_ephemeral_ceiling: GET_ORGANISATION_EPHEMERAL_CEILING
        (organisation_id);
    /// Set organisation ephemeral ceiling.
    set_organisation_ephemeral_ceiling: SET_ORGANISATION_EPHEMERAL_CEILING
        (organisation_id) json [body];
    /// Get ephemeral queue.
    get_ephemeral_queue: GET_EPHEMERAL_QUEUE
        ();
    /// Read hostname limits.
    get_hostname_limits: GET_HOSTNAME_LIMITS
        ();
    /// Set hostname limits.
    set_hostname_limits: SET_HOSTNAME_LIMITS
        () json [body];
    /// Read shared web listener reservations.
    get_shared_web_listeners: GET_SHARED_WEB_LISTENERS
        (node_id);
    /// Reserve shared web listeners on a node.
    set_shared_web_listeners: SET_SHARED_WEB_LISTENERS
        (node_id) json [body];
    /// Read the hostname claim, DNS proof and certificate status.
    get_hostname: GET_HOSTNAME
        (organisation_id, project_id, resource_id);
    /// Claim the exact hostname of an HTTPS route.
    claim_hostname: CLAIM_HOSTNAME
        (organisation_id, project_id, resource_id) json [body];
    /// Withdraw the hostname claim.
    withdraw_hostname: WITHDRAW_HOSTNAME
        (organisation_id, project_id, resource_id) if_match [version];
    /// Verify the TXT record at `_canaveral.<hostname>` and commit the result.
    verify_hostname: VERIFY_HOSTNAME
        (organisation_id, project_id, resource_id) if_match [version];
    /// Read ingress limits.
    get_ingress_limits: GET_INGRESS_LIMITS
        ();
    /// Set ingress limits.
    set_ingress_limits: SET_INGRESS_LIMITS
        () json [body];
    /// Read ingress addresses.
    get_ingress_addresses: GET_INGRESS_ADDRESSES
        (node_id);
    /// Set ingress addresses.
    set_ingress_addresses: SET_INGRESS_ADDRESSES
        (node_id) json [body];
    /// Read ingress delegation.
    get_ingress_delegation: GET_INGRESS_DELEGATION
        (organisation_id, project_id);
    /// Set ingress delegation.
    set_ingress_delegation: SET_INGRESS_DELEGATION
        (organisation_id, project_id) json [body];
    /// Read ingress permission.
    get_ingress_permission: GET_INGRESS_PERMISSION
        (organisation_id, project_id, project_member_id);
    /// Set ingress permission.
    set_ingress_permission: SET_INGRESS_PERMISSION
        (organisation_id, project_id, project_member_id) json [body];
    /// Read ingress publication.
    get_ingress_publication: GET_INGRESS_PUBLICATION
        (organisation_id, project_id, resource_id);
    /// Reserve a TCP publication.
    publish_ingress: PUBLISH_INGRESS
        (organisation_id, project_id, resource_id) json [body];
    /// Withdraw a TCP publication.
    withdraw_ingress: WITHDRAW_INGRESS
        (organisation_id, project_id, resource_id) if_match [version];
    /// Read installation settings.
    get_installation: GET_INSTALLATION
        ();
    /// Rename the installation.
    edit_installation: EDIT_INSTALLATION
        () if_match [version] json [body];
    /// Read diagnostics from the answering control node.
    get_installation_diagnostics: GET_INSTALLATION_DIAGNOSTICS
        ();
    /// Read the committed control set and member confirmations.
    get_control_set: GET_CONTROL_SET
        ();
    /// Prepare, apply, archive or withdraw a control membership intent.
    manage_control_membership: MANAGE_CONTROL_MEMBERSHIP
        () json [body];
    /// Explain placement for an operator-supplied request.
    explain_placement: EXPLAIN_PLACEMENT
        () query [options: PlacementOptions];
    /// List nodes.
    list_nodes: LIST_NODES
        () query [page: ListOptions];
    /// Read aggregate node budget usage.
    get_node_usage: GET_NODE_USAGE
        (node_id);
    /// Read public join string material.
    get_join_material: GET_JOIN_MATERIAL
        ();
    /// Read a node.
    get_node: GET_NODE
        (node_id);
    /// Edit a node's name, roles or budgets.
    edit_node: EDIT_NODE
        (node_id) if_match [version] json [body];
    /// Remove a node from the installation.
    remove_node: REMOVE_NODE
        (node_id) if_match [version] query [options: RemoveNodeOptions];
    /// List visible organisations.
    list_organisations: LIST_ORGANISATIONS
        () query [page: ListOptions];
    /// Read organisation metadata.
    get_organisation: GET_ORGANISATION
        (organisation_id);
    /// Create an organisation and provision its first owner.
    create_organisation: CREATE_ORGANISATION
        (organisation_id) json [body];
    /// Disable or re-enable an organisation.
    edit_organisation: EDIT_ORGANISATION
        (organisation_id) if_match [version] json [body];
    /// List organisation members.
    list_organisation_members: LIST_ORGANISATION_MEMBERS
        (organisation_id) query [page: ListOptions];
    /// Read an organisation member.
    get_organisation_member: GET_ORGANISATION_MEMBER
        (organisation_id, organisation_member_id);
    /// Provision an organisation member with a setup credential.
    create_organisation_member: CREATE_ORGANISATION_MEMBER
        (organisation_id, organisation_member_id) json [body];
    /// Change an organisation member role.
    edit_organisation_member: EDIT_ORGANISATION_MEMBER
        (organisation_id, organisation_member_id) if_match [version] json [body];
    /// Remove an organisation member.
    delete_organisation_member: DELETE_ORGANISATION_MEMBER
        (organisation_id, organisation_member_id) if_match [version];
    /// List setup credential audit records.
    list_setup_audit: LIST_SETUP_AUDIT
        (organisation_id) query [page: ListOptions];
    /// Read a setup credential audit record.
    get_setup_audit: GET_SETUP_AUDIT
        (organisation_id, setup_id);
    /// Replace a pending member setup credential.
    issue_setup_credential: ISSUE_SETUP_CREDENTIAL
        (organisation_id, setup_id) json [body];
    /// Replace the pending first owner's setup credential.
    issue_first_owner_setup: ISSUE_FIRST_OWNER_SETUP
        (organisation_id) json [body];
    /// List visible projects in an organisation.
    list_projects: LIST_PROJECTS
        (organisation_id) query [page: ListOptions];
    /// Read a project.
    get_project: GET_PROJECT
        (organisation_id, project_id);
    /// Create a project with the caller as first owner.
    create_project: CREATE_PROJECT
        (organisation_id, project_id) json [body];
    /// Rename a project.
    edit_project: EDIT_PROJECT
        (organisation_id, project_id) if_match [version] json [body];
    /// Delete an empty project.
    delete_project: DELETE_PROJECT
        (organisation_id, project_id) if_match [version];
    /// List project members.
    list_project_members: LIST_PROJECT_MEMBERS
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a project member.
    get_project_member: GET_PROJECT_MEMBER
        (organisation_id, project_id, project_member_id);
    /// Grant project access to an organisation member.
    create_project_member: CREATE_PROJECT_MEMBER
        (organisation_id, project_id, project_member_id) json [body];
    /// Change a project member role.
    edit_project_member: EDIT_PROJECT_MEMBER
        (organisation_id, project_id, project_member_id) if_match [version] json [body];
    /// Remove a project membership.
    delete_project_member: DELETE_PROJECT_MEMBER
        (organisation_id, project_id, project_member_id) if_match [version];
    /// List project key metadata.
    list_project_keys: LIST_PROJECT_KEYS
        (organisation_id, project_id) query [page: ListOptions];
    /// Read project key metadata.
    get_project_key: GET_PROJECT_KEY
        (organisation_id, project_id, key_id);
    /// Register a project key verifier.
    create_project_key: CREATE_PROJECT_KEY
        (organisation_id, project_id, key_id) json [body];
    /// Revoke a project key.
    delete_project_key: DELETE_PROJECT_KEY
        (organisation_id, project_id, key_id) if_match [version];
    /// List organisation memberships eligible for a project grant.
    list_grant_candidates: LIST_GRANT_CANDIDATES
        (project_id) query [options: GrantCandidateOptions];
    /// Read the signed-in account and its organisation memberships.
    get_me: GET_ME
        ();
    /// Change the signed-in display name.
    edit_me: EDIT_ME
        () if_match [version] json [body];
    /// Redeem an unexpired setup credential.
    redeem_setup: REDEEM_SETUP
        () json [body];
    /// Sign in using an account ID and password.
    sign_in: SIGN_IN
        (session_id) json [body];
    /// Revoke the current session.
    sign_out: SIGN_OUT
        ();
    /// Read defaults for joining nodes.
    get_node_defaults: GET_NODE_DEFAULTS
        ();
    /// Set the defaults applied to joining nodes.
    set_node_defaults: SET_NODE_DEFAULTS
        () if_match [version] json [body];
    /// Replace a node's public identity material.
    rotate_node_identity: ROTATE_NODE_IDENTITY
        (node_id) if_match [version] json [body];
    /// List join token metadata.
    list_join_tokens: LIST_JOIN_TOKENS
        () query [page: ListOptions];
    /// Create a join token.
    create_join_token: CREATE_JOIN_TOKEN
        (join_token_id) json [body];
    /// Revoke a join token.
    revoke_join_token: REVOKE_JOIN_TOKEN
        (join_token_id) if_match [version];
}
