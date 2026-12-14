# SDK

The Canaveral SDK is the Rust crate [`canaveral-sdk`](../../sdk/rust). It is the
only way a first-party program reaches the API. The CLI and the MCP server use
it, and so will the Console. None of them builds its own requests. The
architecture sets this rule under [clients and the API](../architecture.md#clients-and-the-api).

## Use it

The crate has one method for each API operation. A method has the operation's
`operationId` in snake case. It takes the IDs of the path, then the expected
version, the query options and the JSON body, as far as the operation has them.

```rust
let origin = ApiOrigin::new("http://127.0.0.1:8080".parse()?)?;
let client = CanaveralClient::new(ClientOptions::new(origin, Credentials::bearer(token)?))?;
let organisations = collect_pages({
    let client = client.clone();
    move |cursor| client.list_organisations(ListOptions { cursor, limit: None })
})
.await?;
```

A response body is JSON as the API sent it, so a field that this version does
not know is still there. `decode` reads it into a type of your own. Start an
edit from the JSON, because a type drops the fields it does not declare.

The client runs on your tokio runtime. It starts no runtime and no task, and it
never blocks a thread. Its clones are cheap and share their connections. Calls
and streams are `Send + 'static`, so a program with an executor of its own can
run them on a small tokio runtime and pass the results back. The few methods that
borrow a client or session need a clone inside such a task.

## Trust and credentials

The API address is an HTTPS origin or a loopback HTTP origin. For HTTPS, pass
the installation's CA certificate. The client trusts no other authority, and it
ignores proxy settings and redirects.

`Credentials` holds a session token, a project key or a lease key. `Debug`
output of credentials, calls and responses leaves secrets out. `Secret`,
`Credentials` and request bodies clear their memory when they are dropped.
Copies that the HTTP library makes while it sends a request are not cleared,
and neither are the bodies of responses.

With the feature `stored-credentials`, `stored::SessionStore::shared()` is the
sign-in that the first-party programs share. It is a file that only its owner
can read, and it belongs to one API origin:

- macOS: `~/Library/Application Support/Canaveral Core/state/session.json`
- Linux: `$XDG_STATE_HOME/canaveral-core/session.json`, by default below
  `~/.local/state`

The client itself never reads a file.

## Errors and repeated requests

`Error` is an enum that can be cloned. It holds no text for people to read.
`code`, `status`, `retry_after` and `current_version` return what the API
reported.

A mutation that was sent and got no definite answer may have taken effect.
The client then reports `Error::UncertainMutation`, and never a definite error,
until the API settles the outcome. `retry` sends the same operation ID, version
and body again, so it returns the outcome instead of making the change twice.
After a sign-in, `retry_with` does this with the new credentials.

If the task that waits can be cancelled, keep a clone of the call. Dropping the
future ends only the wait. `may_have_committed` on the clone tells whether the
request was sent, and sending the clone asks for the outcome.

The API keeps the receipts behind this for 24 hours, and the client does not
replay after that. Sign-in, setup and sign-out have no receipt: read the state
again instead.

By default the client repeats a mutation with an unknown outcome once, and a
read once when the API reports `request_timeout`. `ClientOptions` sets both, the
time limit and the largest response. The CLI and the MCP server repeat nothing
by themselves.

## Watches and streams

Each stream does its work while you read it, so a slow reader slows the API down
instead of filling memory. Drop the stream to close its connection.

| Method | Yields |
| --- | --- |
| `watch_resources` | The changes of a scope, across connections |
| `watch_once` | The changes of a scope over one connection |
| `pages` | The pages of a list |
| `CapabilitySession::display_frames` | Complete images of a display |
| `CapabilitySession::terminal_output` | Output of a terminal |
| `CapabilitySession::command_output` | State and output of a command |

`watch_resources` yields these events:

| Event | Meaning |
| --- | --- |
| `Relist` | Changes may have been missed. Read the lists again now. |
| `Live` | The connection is up. |
| `Message` | A resource changed, or nothing changed up to this cursor. |
| `Reconnecting` | The connection was lost. The view may be out of date. |
| `SignedOut` | The credentials are no longer valid. The watch ends. |
| `AccessLost` | The account may not read this scope. The watch ends. |

The cursor moves past a message when you ask for the next event. After a lost
connection a message can therefore arrive twice: compare its resource version
with the one you have.

A display stream checks the size, digest and dimensions of each image against
the API's manifest, and asks for the next image only when you do.

The API has no stream for service output. Read it with `get_service`. The SDK
does not cover [network access](capabilities.md) to a lease.

## Tests of a program

With the feature `testing`, `testing::FakeApi` answers requests and streams from
memory. Nothing it answers needs a network. A wait between two attempts still
needs a tokio context.

## Transport

Only `sdk/rust/src/transport/http.rs` uses an HTTP or WebSocket library.
`npm run check:boundaries` enforces this, and refuses a direct dependency on
such a library in any other client. It also keeps the SDK free of Canaveral's
server crates.

## Operations

`cargo test -p canaveral-sdk --test contract` compares every method with
[`api/openapi.yaml`](../../api/openapi.yaml): its HTTP method, path, query
parameters, version and body. It also compares the error codes and this table.
To write the table after a change, run the test with `CANAVERAL_UPDATE_DOCS=1`.

<!-- operations: generated by sdk/rust/tests/contract.rs -->

| Operation | Request | SDK |
| --- | --- | --- |
| `cancelEphemeral` | `PUT /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/cancel` | `cancel_ephemeral` |
| `claimHostname` | `PUT /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/hostname` | `claim_hostname` |
| `clearVolumeHold` | `PUT /organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}/clear-hold` | `clear_volume_hold` |
| `createJoinToken` | `PUT /join-tokens/{joinTokenId}` | `create_join_token` |
| `createOrganisation` | `PUT /organisations/{organisationId}` | `create_organisation` |
| `createOrganisationMember` | `PUT /organisations/{organisationId}/members/{organisationMemberId}` | `create_organisation_member` |
| `createProject` | `PUT /organisations/{organisationId}/projects/{projectId}` | `create_project` |
| `createProjectKey` | `PUT /organisations/{organisationId}/projects/{projectId}/keys/{keyId}` | `create_project_key` |
| `createProjectMember` | `PUT /organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}` | `create_project_member` |
| `createRoute` | `PUT /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}` | `create_route` |
| `createService` | `PUT /organisations/{organisationId}/projects/{projectId}/services/{resourceId}` | `create_service` |
| `createVm` | `PUT /organisations/{organisationId}/projects/{projectId}/vms/{resourceId}` | `create_vm` |
| `createVolume` | `PUT /organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}` | `create_volume` |
| `deleteOrganisationMember` | `DELETE /organisations/{organisationId}/members/{organisationMemberId}` | `delete_organisation_member` |
| `deleteProject` | `DELETE /organisations/{organisationId}/projects/{projectId}` | `delete_project` |
| `deleteProjectKey` | `DELETE /organisations/{organisationId}/projects/{projectId}/keys/{keyId}` | `delete_project_key` |
| `deleteProjectMember` | `DELETE /organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}` | `delete_project_member` |
| `deleteRoute` | `DELETE /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}` | `delete_route` |
| `deleteService` | `DELETE /organisations/{organisationId}/projects/{projectId}/services/{resourceId}` | `delete_service` |
| `deleteVm` | `DELETE /organisations/{organisationId}/projects/{projectId}/vms/{resourceId}` | `delete_vm` |
| `deleteVolume` | `DELETE /organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}` | `delete_volume` |
| `discardVolumeCopy` | `PUT /organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}/discard-copy` | `discard_volume_copy` |
| `editInstallation` | `PATCH /installation` | `edit_installation` |
| `editMe` | `PATCH /me` | `edit_me` |
| `editNode` | `PATCH /nodes/{nodeId}` | `edit_node` |
| `editOrganisation` | `PATCH /organisations/{organisationId}` | `edit_organisation` |
| `editOrganisationMember` | `PATCH /organisations/{organisationId}/members/{organisationMemberId}` | `edit_organisation_member` |
| `editProject` | `PATCH /organisations/{organisationId}/projects/{projectId}` | `edit_project` |
| `editProjectMember` | `PATCH /organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}` | `edit_project_member` |
| `editRoute` | `PATCH /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}` | `edit_route` |
| `editService` | `PATCH /organisations/{organisationId}/projects/{projectId}/services/{resourceId}` | `edit_service` |
| `editVm` | `PATCH /organisations/{organisationId}/projects/{projectId}/vms/{resourceId}` | `edit_vm` |
| `explainEphemeral` | `GET /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/placement` | `explain_ephemeral` |
| `explainPlacement` | `GET /placement` | `explain_placement` |
| `getCapabilities` | `GET /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/leases/{leaseId}/capabilities` | `get_capabilities` |
| `getControlSet` | `GET /installation/control-set` | `get_control_set` |
| `getEphemeral` | `GET /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}` | `get_ephemeral` |
| `getEphemeralQueue` | `GET /ephemeral-queue` | `get_ephemeral_queue` |
| `getHostname` | `GET /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/hostname` | `get_hostname` |
| `getHostnameLimits` | `GET /installation/hostname-limits` | `get_hostname_limits` |
| `getIngressAddresses` | `GET /nodes/{nodeId}/ingress-addresses` | `get_ingress_addresses` |
| `getIngressDelegation` | `GET /organisations/{organisationId}/projects/{projectId}/ingress-delegation` | `get_ingress_delegation` |
| `getIngressLimits` | `GET /installation/ingress-limits` | `get_ingress_limits` |
| `getIngressPermission` | `GET /organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}/ingress-permission` | `get_ingress_permission` |
| `getIngressPublication` | `GET /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/publication` | `get_ingress_publication` |
| `getInstallation` | `GET /installation` | `get_installation` |
| `getInstallationDiagnostics` | `GET /installation/diagnostics` | `get_installation_diagnostics` |
| `getJoinMaterial` | `GET /installation/join-material` | `get_join_material` |
| `getMe` | `GET /me` | `get_me` |
| `getNode` | `GET /nodes/{nodeId}` | `get_node` |
| `getNodeDefaults` | `GET /installation/node-defaults` | `get_node_defaults` |
| `getNodeUsage` | `GET /nodes/{nodeId}/usage` | `get_node_usage` |
| `getOrganisation` | `GET /organisations/{organisationId}` | `get_organisation` |
| `getOrganisationEphemeralCeiling` | `GET /organisations/{organisationId}/ephemeral-ceiling` | `get_organisation_ephemeral_ceiling` |
| `getOrganisationEphemeralPolicy` | `GET /organisations/{organisationId}/ephemeral-policy` | `get_organisation_ephemeral_policy` |
| `getOrganisationMember` | `GET /organisations/{organisationId}/members/{organisationMemberId}` | `get_organisation_member` |
| `getProject` | `GET /organisations/{organisationId}/projects/{projectId}` | `get_project` |
| `getProjectEphemeralPolicy` | `GET /organisations/{organisationId}/projects/{projectId}/ephemeral-policy` | `get_project_ephemeral_policy` |
| `getProjectKey` | `GET /organisations/{organisationId}/projects/{projectId}/keys/{keyId}` | `get_project_key` |
| `getProjectMember` | `GET /organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}` | `get_project_member` |
| `getRoute` | `GET /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}` | `get_route` |
| `getService` | `GET /organisations/{organisationId}/projects/{projectId}/services/{resourceId}` | `get_service` |
| `getSetupAudit` | `GET /organisations/{organisationId}/setup-credentials/{setupId}` | `get_setup_audit` |
| `getSharedWebListeners` | `GET /nodes/{nodeId}/shared-web-listeners` | `get_shared_web_listeners` |
| `getVm` | `GET /organisations/{organisationId}/projects/{projectId}/vms/{resourceId}` | `get_vm` |
| `getVolume` | `GET /organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}` | `get_volume` |
| `getVolumeRecovery` | `GET /organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}/recovery` | `get_volume_recovery` |
| `growVolume` | `PATCH /organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}` | `grow_volume` |
| `invokeCapability` | `PUT /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/leases/{leaseId}/capabilities/{capabilityOperation}` | `invoke_capability` |
| `issueFirstOwnerSetup` | `PUT /organisations/{organisationId}/first-owner-setup` | `issue_first_owner_setup` |
| `issueLeaseKey` | `PUT /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/leases/{leaseId}/key` | `issue_lease_key` |
| `issueSetupCredential` | `PUT /organisations/{organisationId}/setup-credentials/{setupId}` | `issue_setup_credential` |
| `listEphemeral` | `GET /organisations/{organisationId}/projects/{projectId}/ephemeral-requests` | `list_ephemeral` |
| `listGrantCandidates` | `GET /projects/{projectId}/grant-candidates` | `list_grant_candidates` |
| `listJoinTokens` | `GET /join-tokens` | `list_join_tokens` |
| `listNodes` | `GET /nodes` | `list_nodes` |
| `listOrganisationMembers` | `GET /organisations/{organisationId}/members` | `list_organisation_members` |
| `listOrganisations` | `GET /organisations` | `list_organisations` |
| `listProjectKeys` | `GET /organisations/{organisationId}/projects/{projectId}/keys` | `list_project_keys` |
| `listProjectMembers` | `GET /organisations/{organisationId}/projects/{projectId}/members` | `list_project_members` |
| `listProjects` | `GET /organisations/{organisationId}/projects` | `list_projects` |
| `listRoutes` | `GET /organisations/{organisationId}/projects/{projectId}/routes` | `list_routes` |
| `listServices` | `GET /organisations/{organisationId}/projects/{projectId}/services` | `list_services` |
| `listSetupAudit` | `GET /organisations/{organisationId}/setup-credentials` | `list_setup_audit` |
| `listVms` | `GET /organisations/{organisationId}/projects/{projectId}/vms` | `list_vms` |
| `listVolumes` | `GET /organisations/{organisationId}/projects/{projectId}/volumes` | `list_volumes` |
| `manageControlMembership` | `PUT /installation/control-membership` | `manage_control_membership` |
| `manageRoute` | `PUT /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/management` | `manage_route` |
| `manageService` | `PUT /organisations/{organisationId}/projects/{projectId}/services/{resourceId}/management` | `manage_service` |
| `manageVm` | `PUT /organisations/{organisationId}/projects/{projectId}/vms/{resourceId}/management` | `manage_vm` |
| `publishIngress` | `PUT /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/publication` | `publish_ingress` |
| `redeemSetup` | `PUT /auth/setup` | `redeem_setup` |
| `releaseEphemeral` | `PUT /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/release` | `release_ephemeral` |
| `removeNode` | `DELETE /nodes/{nodeId}` | `remove_node` |
| `renewEphemeral` | `PUT /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/renew` | `renew_ephemeral` |
| `revokeJoinToken` | `DELETE /join-tokens/{joinTokenId}` | `revoke_join_token` |
| `rotateNodeIdentity` | `PATCH /nodes/{nodeId}/identity` | `rotate_node_identity` |
| `setHostnameLimits` | `PUT /installation/hostname-limits` | `set_hostname_limits` |
| `setIngressAddresses` | `PUT /nodes/{nodeId}/ingress-addresses` | `set_ingress_addresses` |
| `setIngressDelegation` | `PUT /organisations/{organisationId}/projects/{projectId}/ingress-delegation` | `set_ingress_delegation` |
| `setIngressLimits` | `PUT /installation/ingress-limits` | `set_ingress_limits` |
| `setIngressPermission` | `PUT /organisations/{organisationId}/projects/{projectId}/members/{projectMemberId}/ingress-permission` | `set_ingress_permission` |
| `setNodeDefaults` | `PATCH /installation/node-defaults` | `set_node_defaults` |
| `setOrganisationEphemeralCeiling` | `PUT /organisations/{organisationId}/ephemeral-ceiling` | `set_organisation_ephemeral_ceiling` |
| `setOrganisationEphemeralPolicy` | `PUT /organisations/{organisationId}/ephemeral-policy` | `set_organisation_ephemeral_policy` |
| `setProjectEphemeralPolicy` | `PUT /organisations/{organisationId}/projects/{projectId}/ephemeral-policy` | `set_project_ephemeral_policy` |
| `setSharedWebListeners` | `PUT /nodes/{nodeId}/shared-web-listeners` | `set_shared_web_listeners` |
| `signIn` | `PUT /auth/sessions/{sessionId}` | `sign_in` |
| `signOut` | `DELETE /auth/sessions/current` | `sign_out` |
| `streamCapabilities` | `GET /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}/leases/{leaseId}/capability-stream` | `capability_session` |
| `submitEphemeral` | `PUT /organisations/{organisationId}/projects/{projectId}/ephemeral-requests/{requestId}` | `submit_ephemeral` |
| `verifyHostname` | `POST /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/hostname/verification` | `verify_hostname` |
| `watchResources` | `GET /watch` | `watch_resources` |
| `withdrawHostname` | `DELETE /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/hostname` | `withdraw_hostname` |
| `withdrawIngress` | `DELETE /organisations/{organisationId}/projects/{projectId}/routes/{resourceId}/publication` | `withdraw_ingress` |

<!-- /operations -->
