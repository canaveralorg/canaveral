//! One method per API operation. A method carries the operation's
//! `operationId` in snake_case, and `tests/contract.rs` compares every route
//! here with `api/openapi.yaml`.

use crate::client::{Call, CanaveralClient};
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
    ROUTES
        .iter()
        .chain([&INVOKE_CAPABILITY, &STREAM_CAPABILITIES, &WATCH_RESOURCES])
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

macro_rules! operations {
    ($(
        $(#[$doc:meta])*
        $name:ident: $id:literal $method:ident $path:literal ($($param:ident),*)
        $(if_match [$version:ident])?
        $(query [$options:ident: $options_type:ident])?
        $(json [$body:ident])?;
    )+) => {
        const ROUTES: &[Route] = &[$(
            operations!(@route $id $method $path [$($version)?] [$($options_type)?] [$($body)?]),
        )+];

        impl CanaveralClient {$(
            $(#[$doc])*
            #[doc = ""]
            #[doc = concat!("`", $id, "`: `", stringify!($method), " ", $path, "`")]
            pub fn $name(
                &self
                $(, $param: Uuid)*
                $(, $version: u64)?
                $(, $options: $options_type)?
                $(, $body: Value)?
            ) -> Call {
                const ROUTE: Route =
                    operations!(@route $id $method $path [$($version)?] [$($options_type)?] [$($body)?]);
                Call::new(self, &ROUTE, &[$($param.to_string()),*])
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
                        $({ let _ = stringify!($body); serde_json::json!({"sample": $id}) },)?
                    ),
                )+]
            }
        }
    };
    (@route $id:literal $method:ident $path:literal [$($version:ident)?] [$($options:ident)?] [$($body:ident)?]) => {
        Route {
            operation_id: $id,
            method: stringify!($method),
            path: $path,
            query: or!(&[] $(, <$options as QueryOptions>::NAMES)?),
            versioned: or!(false $(, { let _ = stringify!($version); true })?),
            body: or!(false $(, { let _ = stringify!($body); true })?),
        }
    };
}

operations! {
    /// Claim the lease key.
    issue_lease_key: "issueLeaseKey" PUT "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/leases/{leaseId}/key"
        (organisation_id, project_id, request_id, lease_id) json [body];
    /// Discover a lease's target capabilities.
    get_capabilities: "getCapabilities" GET "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/leases/{leaseId}/capabilities"
        (organisation_id, project_id, request_id, lease_id);
    /// List volumes.
    list_volumes: "listVolumes" GET "/organisations/{organisationId}/projects/{projectId}/volumes"
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a volume.
    get_volume: "getVolume" GET "/organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}"
        (organisation_id, project_id, resource_id);
    /// Create a volume.
    create_volume: "createVolume" PUT "/organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}"
        (organisation_id, project_id, resource_id) json [body];
    /// Grow a volume.
    grow_volume: "growVolume" PATCH "/organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}"
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// Mark a volume for deletion.
    delete_volume: "deleteVolume" DELETE "/organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}"
        (organisation_id, project_id, resource_id) if_match [version];
    /// Read recovery status for a volume copy.
    get_volume_recovery: "getVolumeRecovery" GET "/organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}/recovery"
        (organisation_id, project_id, resource_id);
    /// Record an operator clear of a volume hold.
    clear_volume_hold: "clearVolumeHold" PUT "/organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}/clear-hold"
        (organisation_id, project_id, resource_id) json [body];
    /// Record operator discard of a stale volume copy.
    discard_volume_copy: "discardVolumeCopy" PUT "/organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}/discard-copy"
        (organisation_id, project_id, resource_id) json [body];
    /// List VMs.
    list_vms: "listVms" GET "/organisations/{organisationId}/projects/{projectId}/vms"
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a VM.
    get_vm: "getVm" GET "/organisations/{organisationId}/projects/{projectId}/vms/{resourceId}"
        (organisation_id, project_id, resource_id);
    /// Create a VM.
    create_vm: "createVm" PUT "/organisations/{organisationId}/projects/{projectId}/vms/{resourceId}"
        (organisation_id, project_id, resource_id) json [body];
    /// Edit the desired state of a VM.
    edit_vm: "editVm" PATCH "/organisations/{organisationId}/projects/{projectId}/vms/{resourceId}"
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// Mark a VM for deletion.
    delete_vm: "deleteVm" DELETE "/organisations/{organisationId}/projects/{projectId}/vms/{resourceId}"
        (organisation_id, project_id, resource_id) if_match [version];
    /// Set who manages a VM.
    manage_vm: "manageVm" PUT "/organisations/{organisationId}/projects/{projectId}/vms/{resourceId}/management"
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// List services.
    list_services: "listServices" GET "/organisations/{organisationId}/projects/{projectId}/services"
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a service.
    get_service: "getService" GET "/organisations/{organisationId}/projects/{projectId}/services/{resourceId}"
        (organisation_id, project_id, resource_id) query [options: ServiceOptions];
    /// Create a service.
    create_service: "createService" PUT "/organisations/{organisationId}/projects/{projectId}/services/{resourceId}"
        (organisation_id, project_id, resource_id) json [body];
    /// Edit the desired state of a service.
    edit_service: "editService" PATCH "/organisations/{organisationId}/projects/{projectId}/services/{resourceId}"
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// Mark a service for deletion.
    delete_service: "deleteService" DELETE "/organisations/{organisationId}/projects/{projectId}/services/{resourceId}"
        (organisation_id, project_id, resource_id) if_match [version];
    /// Set who manages a service.
    manage_service: "manageService" PUT "/organisations/{organisationId}/projects/{projectId}/services/{resourceId}/management"
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// List routes.
    list_routes: "listRoutes" GET "/organisations/{organisationId}/projects/{projectId}/routes"
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a route.
    get_route: "getRoute" GET "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}"
        (organisation_id, project_id, resource_id);
    /// Create a route.
    create_route: "createRoute" PUT "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}"
        (organisation_id, project_id, resource_id) json [body];
    /// Edit the desired state of a route.
    edit_route: "editRoute" PATCH "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}"
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// Mark a route for deletion.
    delete_route: "deleteRoute" DELETE "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}"
        (organisation_id, project_id, resource_id) if_match [version];
    /// Set who manages a route.
    manage_route: "manageRoute" PUT "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/management"
        (organisation_id, project_id, resource_id) if_match [version] json [body];
    /// List ephemeral requests.
    list_ephemeral: "listEphemeral" GET "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests"
        (organisation_id, project_id) query [page: ListOptions];
    /// Read an ephemeral request.
    get_ephemeral: "getEphemeral" GET "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}"
        (organisation_id, project_id, request_id);
    /// Submit an ephemeral request.
    submit_ephemeral: "submitEphemeral" PUT "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}"
        (organisation_id, project_id, request_id) json [body];
    /// Cancel a waiting ephemeral request.
    cancel_ephemeral: "cancelEphemeral" PUT "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/cancel"
        (organisation_id, project_id, request_id) json [body];
    /// Renew an ephemeral lease.
    renew_ephemeral: "renewEphemeral" PUT "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/renew"
        (organisation_id, project_id, request_id) json [body];
    /// Release an ephemeral lease.
    release_ephemeral: "releaseEphemeral" PUT "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/release"
        (organisation_id, project_id, request_id) json [body];
    /// Explain placement for an ephemeral request.
    explain_ephemeral: "explainEphemeral" GET "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/placement"
        (organisation_id, project_id, request_id);
    /// Get organisation ephemeral policy.
    get_organisation_ephemeral_policy: "getOrganisationEphemeralPolicy" GET "/organisations/{organisationId}/ephemeral-policy"
        (organisation_id);
    /// Set organisation ephemeral policy.
    set_organisation_ephemeral_policy: "setOrganisationEphemeralPolicy" PUT "/organisations/{organisationId}/ephemeral-policy"
        (organisation_id) json [body];
    /// Get project ephemeral policy.
    get_project_ephemeral_policy: "getProjectEphemeralPolicy" GET "/organisations/{organisationId}/projects/{projectId}/ephemeral-policy"
        (organisation_id, project_id);
    /// Set project ephemeral policy.
    set_project_ephemeral_policy: "setProjectEphemeralPolicy" PUT "/organisations/{organisationId}/projects/{projectId}/ephemeral-policy"
        (organisation_id, project_id) json [body];
    /// Get organisation ephemeral ceiling.
    get_organisation_ephemeral_ceiling: "getOrganisationEphemeralCeiling" GET "/organisations/{organisationId}/ephemeral-ceiling"
        (organisation_id);
    /// Set organisation ephemeral ceiling.
    set_organisation_ephemeral_ceiling: "setOrganisationEphemeralCeiling" PUT "/organisations/{organisationId}/ephemeral-ceiling"
        (organisation_id) json [body];
    /// Get ephemeral queue.
    get_ephemeral_queue: "getEphemeralQueue" GET "/ephemeral-queue"
        ();
    /// Read hostname limits.
    get_hostname_limits: "getHostnameLimits" GET "/installation/hostname-limits"
        ();
    /// Set hostname limits.
    set_hostname_limits: "setHostnameLimits" PUT "/installation/hostname-limits"
        () json [body];
    /// Read shared web listener reservations.
    get_shared_web_listeners: "getSharedWebListeners" GET "/nodes/{nodeId}/shared-web-listeners"
        (node_id);
    /// Reserve shared web listeners on a node.
    set_shared_web_listeners: "setSharedWebListeners" PUT "/nodes/{nodeId}/shared-web-listeners"
        (node_id) json [body];
    /// Read the hostname claim, DNS proof and certificate status.
    get_hostname: "getHostname" GET "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/hostname"
        (organisation_id, project_id, resource_id);
    /// Claim the exact hostname of an HTTPS route.
    claim_hostname: "claimHostname" PUT "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/hostname"
        (organisation_id, project_id, resource_id) json [body];
    /// Withdraw the hostname claim.
    withdraw_hostname: "withdrawHostname" DELETE "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/hostname"
        (organisation_id, project_id, resource_id) if_match [version];
    /// Verify the TXT record at `_canaveral.<hostname>` and commit the result.
    verify_hostname: "verifyHostname" POST "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/hostname/verification"
        (organisation_id, project_id, resource_id) if_match [version];
    /// Read ingress limits.
    get_ingress_limits: "getIngressLimits" GET "/installation/ingress-limits"
        ();
    /// Set ingress limits.
    set_ingress_limits: "setIngressLimits" PUT "/installation/ingress-limits"
        () json [body];
    /// Read ingress addresses.
    get_ingress_addresses: "getIngressAddresses" GET "/nodes/{nodeId}/ingress-addresses"
        (node_id);
    /// Set ingress addresses.
    set_ingress_addresses: "setIngressAddresses" PUT "/nodes/{nodeId}/ingress-addresses"
        (node_id) json [body];
    /// Read ingress delegation.
    get_ingress_delegation: "getIngressDelegation" GET "/organisations/{organisationId}/projects/{projectId}/ingress-delegation"
        (organisation_id, project_id);
    /// Set ingress delegation.
    set_ingress_delegation: "setIngressDelegation" PUT "/organisations/{organisationId}/projects/{projectId}/ingress-delegation"
        (organisation_id, project_id) json [body];
    /// Read ingress permission.
    get_ingress_permission: "getIngressPermission" GET "/organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}/ingress-permission"
        (organisation_id, project_id, project_member_id);
    /// Set ingress permission.
    set_ingress_permission: "setIngressPermission" PUT "/organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}/ingress-permission"
        (organisation_id, project_id, project_member_id) json [body];
    /// Read ingress publication.
    get_ingress_publication: "getIngressPublication" GET "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/publication"
        (organisation_id, project_id, resource_id);
    /// Reserve a TCP publication.
    publish_ingress: "publishIngress" PUT "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/publication"
        (organisation_id, project_id, resource_id) json [body];
    /// Withdraw a TCP publication.
    withdraw_ingress: "withdrawIngress" DELETE "/organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/publication"
        (organisation_id, project_id, resource_id) if_match [version];
    /// Read installation settings.
    get_installation: "getInstallation" GET "/installation"
        ();
    /// Rename the installation.
    edit_installation: "editInstallation" PATCH "/installation"
        () if_match [version] json [body];
    /// Read diagnostics from the answering control node.
    get_installation_diagnostics: "getInstallationDiagnostics" GET "/installation/diagnostics"
        ();
    /// Read the committed control set and member confirmations.
    get_control_set: "getControlSet" GET "/installation/control-set"
        ();
    /// Prepare, apply, archive or withdraw a control membership intent.
    manage_control_membership: "manageControlMembership" PUT "/installation/control-membership"
        () json [body];
    /// Explain placement for an operator-supplied request.
    explain_placement: "explainPlacement" GET "/placement"
        () query [options: PlacementOptions];
    /// List nodes.
    list_nodes: "listNodes" GET "/nodes"
        () query [page: ListOptions];
    /// Read aggregate node budget usage.
    get_node_usage: "getNodeUsage" GET "/nodes/{nodeId}/usage"
        (node_id);
    /// Read public join string material.
    get_join_material: "getJoinMaterial" GET "/installation/join-material"
        ();
    /// Read a node.
    get_node: "getNode" GET "/nodes/{nodeId}"
        (node_id);
    /// Edit a node's name, roles or budgets.
    edit_node: "editNode" PATCH "/nodes/{nodeId}"
        (node_id) if_match [version] json [body];
    /// Remove a node from the installation.
    remove_node: "removeNode" DELETE "/nodes/{nodeId}"
        (node_id) if_match [version] query [options: RemoveNodeOptions];
    /// List visible organisations.
    list_organisations: "listOrganisations" GET "/organisations"
        () query [page: ListOptions];
    /// Read organisation metadata.
    get_organisation: "getOrganisation" GET "/organisations/{organisationId}"
        (organisation_id);
    /// Create an organisation and provision its first owner.
    create_organisation: "createOrganisation" PUT "/organisations/{organisationId}"
        (organisation_id) json [body];
    /// Disable or re-enable an organisation.
    edit_organisation: "editOrganisation" PATCH "/organisations/{organisationId}"
        (organisation_id) if_match [version] json [body];
    /// List organisation members.
    list_organisation_members: "listOrganisationMembers" GET "/organisations/{organisationId}/members"
        (organisation_id) query [page: ListOptions];
    /// Read an organisation member.
    get_organisation_member: "getOrganisationMember" GET "/organisations/{organisationId}/members/{organisationMemberId}"
        (organisation_id, organisation_member_id);
    /// Provision an organisation member with a setup credential.
    create_organisation_member: "createOrganisationMember" PUT "/organisations/{organisationId}/members/{organisationMemberId}"
        (organisation_id, organisation_member_id) json [body];
    /// Change an organisation member role.
    edit_organisation_member: "editOrganisationMember" PATCH "/organisations/{organisationId}/members/{organisationMemberId}"
        (organisation_id, organisation_member_id) if_match [version] json [body];
    /// Remove an organisation member.
    delete_organisation_member: "deleteOrganisationMember" DELETE "/organisations/{organisationId}/members/{organisationMemberId}"
        (organisation_id, organisation_member_id) if_match [version];
    /// List setup credential audit records.
    list_setup_audit: "listSetupAudit" GET "/organisations/{organisationId}/setup-credentials"
        (organisation_id) query [page: ListOptions];
    /// Read a setup credential audit record.
    get_setup_audit: "getSetupAudit" GET "/organisations/{organisationId}/setup-credentials/{setupId}"
        (organisation_id, setup_id);
    /// Replace a pending member setup credential.
    issue_setup_credential: "issueSetupCredential" PUT "/organisations/{organisationId}/setup-credentials/{setupId}"
        (organisation_id, setup_id) json [body];
    /// Replace the pending first owner's setup credential.
    issue_first_owner_setup: "issueFirstOwnerSetup" PUT "/organisations/{organisationId}/first-owner-setup"
        (organisation_id) json [body];
    /// List visible projects in an organisation.
    list_projects: "listProjects" GET "/organisations/{organisationId}/projects"
        (organisation_id) query [page: ListOptions];
    /// Read a project.
    get_project: "getProject" GET "/organisations/{organisationId}/projects/{projectId}"
        (organisation_id, project_id);
    /// Create a project with the caller as first owner.
    create_project: "createProject" PUT "/organisations/{organisationId}/projects/{projectId}"
        (organisation_id, project_id) json [body];
    /// Rename a project.
    edit_project: "editProject" PATCH "/organisations/{organisationId}/projects/{projectId}"
        (organisation_id, project_id) if_match [version] json [body];
    /// Delete an empty project.
    delete_project: "deleteProject" DELETE "/organisations/{organisationId}/projects/{projectId}"
        (organisation_id, project_id) if_match [version];
    /// List project members.
    list_project_members: "listProjectMembers" GET "/organisations/{organisationId}/projects/{projectId}/members"
        (organisation_id, project_id) query [page: ListOptions];
    /// Read a project member.
    get_project_member: "getProjectMember" GET "/organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}"
        (organisation_id, project_id, project_member_id);
    /// Grant project access to an organisation member.
    create_project_member: "createProjectMember" PUT "/organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}"
        (organisation_id, project_id, project_member_id) json [body];
    /// Change a project member role.
    edit_project_member: "editProjectMember" PATCH "/organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}"
        (organisation_id, project_id, project_member_id) if_match [version] json [body];
    /// Remove a project membership.
    delete_project_member: "deleteProjectMember" DELETE "/organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}"
        (organisation_id, project_id, project_member_id) if_match [version];
    /// List project key metadata.
    list_project_keys: "listProjectKeys" GET "/organisations/{organisationId}/projects/{projectId}/keys"
        (organisation_id, project_id) query [page: ListOptions];
    /// Read project key metadata.
    get_project_key: "getProjectKey" GET "/organisations/{organisationId}/projects/{projectId}/keys/{keyId}"
        (organisation_id, project_id, key_id);
    /// Register a project key verifier.
    create_project_key: "createProjectKey" PUT "/organisations/{organisationId}/projects/{projectId}/keys/{keyId}"
        (organisation_id, project_id, key_id) json [body];
    /// Revoke a project key.
    delete_project_key: "deleteProjectKey" DELETE "/organisations/{organisationId}/projects/{projectId}/keys/{keyId}"
        (organisation_id, project_id, key_id) if_match [version];
    /// List organisation memberships eligible for a project grant.
    list_grant_candidates: "listGrantCandidates" GET "/projects/{projectId}/grant-candidates"
        (project_id) query [options: GrantCandidateOptions];
    /// Read the signed-in account and its organisation memberships.
    get_me: "getMe" GET "/me"
        ();
    /// Change the signed-in display name.
    edit_me: "editMe" PATCH "/me"
        () if_match [version] json [body];
    /// Redeem an unexpired setup credential.
    redeem_setup: "redeemSetup" PUT "/auth/setup"
        () json [body];
    /// Sign in using an account ID and password.
    sign_in: "signIn" PUT "/auth/sessions/{sessionId}"
        (session_id) json [body];
    /// Revoke the current session.
    sign_out: "signOut" DELETE "/auth/sessions/current"
        ();
    /// Read defaults for joining nodes.
    get_node_defaults: "getNodeDefaults" GET "/installation/node-defaults"
        ();
    /// Set the defaults applied to joining nodes.
    set_node_defaults: "setNodeDefaults" PATCH "/installation/node-defaults"
        () if_match [version] json [body];
    /// Replace a node's public identity material.
    rotate_node_identity: "rotateNodeIdentity" PATCH "/nodes/{nodeId}/identity"
        (node_id) if_match [version] json [body];
    /// List join token metadata.
    list_join_tokens: "listJoinTokens" GET "/join-tokens"
        () query [page: ListOptions];
    /// Create a join token.
    create_join_token: "createJoinToken" PUT "/join-tokens/{joinTokenId}"
        (join_token_id) json [body];
    /// Revoke a join token.
    revoke_join_token: "revokeJoinToken" DELETE "/join-tokens/{joinTokenId}"
        (join_token_id) if_match [version];
}

pub(crate) const INVOKE_CAPABILITY: Route = Route {
    operation_id: "invokeCapability",
    method: "PUT",
    path: "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/leases/{leaseId}/capabilities/{capabilityOperation}",
    query: &[],
    versioned: false,
    body: true,
};

pub(crate) const STREAM_CAPABILITIES: Route = Route {
    operation_id: "streamCapabilities",
    method: "GET",
    path: "/organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/leases/{leaseId}/capability-stream",
    query: &[],
    versioned: false,
    body: false,
};

pub(crate) const WATCH_RESOURCES: Route = Route {
    operation_id: "watchResources",
    method: "GET",
    path: "/watch",
    query: &["scope", "organisationId", "projectId", "cursor"],
    versioned: false,
    body: false,
};
