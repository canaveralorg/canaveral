# Canaveral Console

Canaveral Console is the native desktop application for Canaveral, written in
Rust with GPUI ([D73](../../../docs/architecture.md#decision-log)). It lives in
`src/apps/console`, and its package and binary are called `canaveral-console`.

**Every screen of the navigation is built.** It is one window with the
navigation, the history and the theme. The connection screen signs in and out,
chooses, adds and removes profiles and sets up an account, sharing the session
with the command line tool. The account screen shows who is signed in, changes
the name and accepts invitations. The installation screen shows its settings
and diagnostics and renames it. The organisations screen lists organisations,
creates one and opens one, whose owner manages its members, their setup
credentials and the audit of those. The nodes screen lists the nodes, the
defaults for joining nodes, the join tokens and the control set, opens one node
with its capacity, and explains placement. The projects screen lists the
projects of an organisation, creates, renames and deletes one, and manages who
has access to it and its keys. The virtual machines screen lists, creates,
edits, manages and deletes a project's permanent virtual machines. The queue
screen shows the installation's queue, a project's ephemeral requests and
their leases, and the policies that bound them. The routes screen lists,
creates, edits, manages and deletes a project's routes, and claims hostnames
and publishes TCP ports for them. The databases screen lists and creates a
project's managed PostgreSQL and SQLite databases, and connects each to a
service of the same project or disconnects it. There is no release, bundle or installer,
and the application has not been accepted in a real window, against a real
installation or with a screen reader on any platform.

## Rules

- **Only the [Rust SDK](../../sdk/rust/guide.md) reaches the API.** The Console contains no HTTP
  or WebSocket client and no wire types of its own, and its manifest names none.
  It reads and sends the SDK's generated types (`canaveral_sdk::types`) through
  the SDK's typed calls; a role or other value that this version does not know
  arrives as the generated enum's `Unknown` and still reads well.
- **Only the `api/` layer names what reaches the API**: the SDK client, its calls,
  credentials, the profiles and the session file. Every other module gets plain
  data, the SDK's generated types and its error types from it.
- **The SDK runs on a tokio runtime that the application owns.** `src/bridge.rs`
  keeps it as a GPUI global, and its `run` turns an SDK future into a GPUI task.
  Dropping that task aborts the request. So a view never owns the task of a
  change it started: it hands the SDK's `Call` to `api::Mutations`, which
  outlives the view, sends it and keeps the outcome. Trying again sends the same
  `Call`, with the same operation ID and body, so the API can tell it is a retry.
- **Every error is worded in one place**, `src/model/errors.rs`: what happened,
  and what to do. Each error code of the SDK has its own words, and a test fails
  when a new code has none. An unknown code is named in the text.
- **It is its own workspace**, with its own `Cargo.lock` and
  `rust-toolchain.toml`. GPUI 0.3 needs Rust 1.100, because `gpui-macros` 0.3.0
  uses `trim_prefix`, which 1.99.1 does not have as a stable function. The core
  stays on 1.99.1, and its lockfile does not carry a user interface library.
- **GPUI Kit stays behind `src/kit/`.** Only that module names its components, so
  an upgrade or a replacement is one module's work. The Kit pins GPUI exactly, so
  the two are upgraded together. Keep its default backend, the official GPUI. The
  optional `gpui-fast` is a fork.
- **The `model/` layer does not use GPUI.** Screens, history, formatting, colours and
  text are plain Rust with plain unit tests.
- **No code from Zed's own crates.** GPUI is Apache-2.0, but `ui`, `terminal` and
  most other crates of the Zed editor are GPL-3.0. Do not copy from them or
  depend on them.
- **Every control has a role and a name, and works from the keyboard.** Text that
  a screen reader should read goes through `src/kit/`: GPUI leaves a plain string
  out of the accessibility tree.
- **No invented data.** A screen that has nothing to show says so.
- **A screen reads through a live entity.** `api::Live` (`src/api/live.rs`) reads
  when someone signs in, clears when they sign out, the session ends or the
  person switches profiles, and reads again when someone signs in again. Its
  state, `LiveState` in `src/model/live.rs`, is signed out, loading, loaded,
  empty or failed, and each screen supplies its own rule for empty.
  `kit::live` draws every state but loaded the same way on every screen, with
  Try again for a failed read. A read is never tried again by itself, a newer
  read replaces and aborts an older one, and a read refused for an ended
  session ends it everywhere. Screens that list the same thing share one
  entity, such as the organisations of the Account and Organisations screens.
  A screen does not follow changes yet: it reads once.
- **A change goes through a dialog.** The change dialog
  (`src/screens/change_dialog.rs`) asks for what the change needs, builds the
  SDK's call in `src/api/changes.rs` and hands it to `api::Mutations`, with
  what to read again once it settles. Submit is disabled while it is on its
  way. A refusal is worded in the dialog, which stays open; a version conflict
  (412) says that someone changed the thing meanwhile, and the Console reads it
  again. When the answer is lost, Try again sends the same call, with the same
  operation ID and body. The API keeps no receipt of a setup, so a lost answer
  to one cannot be sent again: the Console reads the account again instead and
  says so. Closing the dialog never aborts a change, and what it reads again
  afterwards still happens.
- **A secret is shown once.** The one-time credential dialog
  (`src/access/screens/secret_dialog.rs`) shows a credential with a warning that it is
  not shown again, and a Copy button. Only "I have saved it" closes it, not
  Escape or a click beside it, and the dialog then drops the credential, whose
  memory the SDK's `Secret` wipes. A change that issues a credential, such as
  a new member or a project key, shows it only once the API has answered that
  the change is done; a refusal or an outcome that stays unknown drops it.
- **A dialog keeps the keyboard.** It is named by its title, takes the focus in
  its first field, keeps it inside, and gives it back to the control that
  opened it when it closes. Escape closes a change dialog.

`tests/boundaries.rs` checks the rules on the SDK, the `api/` layer, GPUI Kit,
the `model/` layer and wire types: no file outside the `api/` layer derives `Serialize` or
`Deserialize`.

## Layout

| Path | Contains |
| --- | --- |
| `src/main.rs` | Starts the application |
| `src/lib.rs` | The window and its options |
| `src/shell.rs` | Navigation, history, keys, menu and the current screen |
| `src/model/` | Routes, history, session, account, form checks, palette, error text and every string |
| `src/model/live.rs` | The states of data that a screen reads |
| `src/model/specs.rs` | The checks of the virtual machine and route forms, and the specs, binds and lifetimes they make |
| `src/storage/model/databases.rs` | The checks of the database forms: a new database's name and engine, and the service chosen for a connection |
| `src/model/text/` and each area’s `model/text/` | Shared wording and per-screen wording, such as `members.rs` and `projects.rs`; `permanent.rs` holds what virtual machines and routes share |
| `src/kit/` | The controls, such as buttons, text fields, choices, boxes to tick and dialogs, the states of read data, and the theme, on GPUI Kit |
| `src/bridge.rs` | The tokio runtime and the step from an SDK future to a GPUI task |
| `src/api/` and each area’s `api/` | The shared SDK client, session and product-area calls |
| `src/api/live.rs` | Data that a screen reads, as an entity that follows the session |
| `src/api/changes.rs` | The changes that the screens send, and what each reads again |
| `src/cluster/api/nodes.rs` | The changes of the node screens: a node, its identity and removal, the defaults, join tokens and the control membership |
| `src/compute/api/permanent.rs` | The changes of virtual machines and routes: create, edit with the spec as read, manage and delete |
| `src/networking/api/ingress.rs` | A route's hostname claim and its TCP publication |
| `src/storage/api/databases.rs` | Creating a managed database, and connecting it to a service or disconnecting it |
| `src/compute/api/ephemeral.rs` | Cancelling an ephemeral request, and renewing or releasing its lease |
| `src/access/api/sign_in.rs` | Signing in and out, and setting up an account |
| `src/access/api/profiles.rs` | Listing, choosing, adding and removing profiles |
| `src/screens/` and each area’s `screens/` | Screens with data of their own. `mod.rs` keeps one entity per built route, made on its first visit, so a screen that is never opened reads nothing |
| `src/access/screens/connection.rs` | The connection screen: sign-in, profiles and setup |
| `src/access/screens/account.rs` | The account, its name and organisations, and invitations |
| `src/cluster/screens/installation.rs` | The installation's settings and diagnostics, for an operator |
| `src/access/screens/organisations.rs` and `organisation.rs` | The organisations, a new one, and one organisation with its members, setup credentials and audit |
| `src/access/screens/projects.rs` and `project.rs` | The projects of a chosen organisation, a new one, and one project with its access and keys |
| `src/cluster/screens/nodes.rs` | The nodes, the defaults for joining nodes, join tokens and the control set, for an operator |
| `src/cluster/screens/node.rs` | One node, its capacity, and its edit, identity and removal |
| `src/cluster/screens/placement.rs` | Where the installation would place a request, and why |
| `src/access/screens/scope.rs` | The choice of an organisation and one of its projects |
| `src/compute/screens/permanent.rs` | The dialogs that virtual machines and routes share |
| `src/compute/screens/vms.rs` and `vm.rs` | The virtual machines of a project, a new one, and one machine |
| `src/compute/screens/queue.rs` and `ephemeral.rs` | The queue, a project's requests and policies, and one request with its lease |
| `src/networking/screens/routes.rs` and `route.rs` | The routes of a project, a new one, and one route with its hostname or publication |
| `src/storage/screens/databases.rs` | The managed databases of a project, a new one, and each one's connection to a service |
| `src/screens/change_dialog.rs` and `secret_dialog.rs` | The dialog that sends a change, and the one that shows a secret once |
| `tests/` | Tests of the whole window, without a display |
| `examples/snapshot/` | Draws a screen to a PNG file, for development |

## Session

The Console shares the profiles of the command line tool (see
[the SDK](../../sdk/rust/guide.md#profiles-and-the-shared-sign-in)) both ways: a person who ran
`canaveral login` is signed in when the Console starts, and a sign-in in the
Console signs the command in too. It reads the same settings, when it starts:

| Variable | Means | Without it |
| --- | --- | --- |
| `CANAVERAL_CORE_API` | The address of the installation | The profile's recorded origin, else `http://127.0.0.1:8080` |
| `CANAVERAL_CORE_CA_CERT` | The certificate authority for `https` | The profile's CA certificate, else required for `https` |
| `CANAVERAL_CORE_PROFILE` | The profile, by name | `default` |
| `CANAVERAL_CORE_SESSION_FILE` | A lone session file, without a profile | The profile's session |

`src/api/mod.rs` resolves them in this order, off the UI thread:

1. `CANAVERAL_CORE_SESSION_FILE` and `CANAVERAL_CORE_PROFILE` together are
   refused, as the command line tool refuses them.
2. A lone session file is used as it is, with `CANAVERAL_CORE_API` or the local
   default.
3. Otherwise the Console opens the named profile, or `default`, from the
   profiles the SDK shares (`ProfileStore::shared()`). An invalid name is
   refused. The address is `CANAVERAL_CORE_API`, else the profile's recorded
   origin, else `http://127.0.0.1:8080`; the certificate authority is
   `CANAVERAL_CORE_CA_CERT`, else the profile's copy.

Unlike the command line tool, which ignores the recorded origin of the unnamed
`default` profile, the Console uses the recorded origin of whichever profile it
opens, because a window has no `--api` flag (lead default, 15 December 2026).

While it uses a profile, the Console reads the profiles' generation number
(`ProfileStore::generation()`) once a second and connects again when another
program has changed it, unless it is already connecting. That is how
`canaveral login` or `canaveral logout` in a terminal reaches an open window.
A lone session file is not polled: Try again reads it again. The connection
screen and the foot of the navigation name the profile when it is not
`default`.

### Profiles

The connection screen lists every saved profile with its address and whether it
holds a session. The profile in use has a tone and a dot, as in the navigation.

- **Use** switches the Console to that profile: its address, certificate
  authority and session, ignoring the settings above, and connects again. The
  choice lasts for this run. The Console keeps no preference file, so the next
  start opens `CANAVERAL_CORE_PROFILE` or `default` again.
- **Add a profile** asks for a name (1 to 64 lowercase letters, digits, `-` or
  `_`), an address (`https`, or `http` on this computer) and, for `https`, the
  path of the certificate authority file, which is read and copied into the
  profile. A path field stands in for a file dialog, which needs a real window.
  The Console saves the profile without an account, switches to it and shows the
  sign-in form. A name that is in use is refused.
- **Remove** asks to confirm in place. A profile with a session is signed out
  first, as `canaveral logout` does; then the profile and its session are
  deleted. Removing the profile in use switches to `default`, and is refused
  while the Console still waits for that profile's installation.

The poll below also reads the list again, so a profile that another program
adds or removes appears or goes.

### Signing in and out

The sign-in form shows while nobody is signed in to the address in use, or the
session has ended. It takes the account ID from setup and the password. An
account ID that is not a UUID is refused before anything is sent. The Console
then does what `canaveral login` does: it sends `signIn` with a new session ID
and `delivery: "bearer"`, checks the token's form, saves the profile with its
origin, the account and the certificate authority that this sign-in trusted,
saves the session, and connects. The password field is emptied at every
attempt. After a lost answer the person signs in again: a second session does
no harm, and the API keeps no receipt of a sign-in to replay.

**Sign out** sends `signOut` with the session, treats an unknown session as
signed out, and then forgets only that session, so a newer sign-in by another
program stays.

### Setting up an account

**Set up an account** takes a setup credential, a name and a new password
twice, which must match. The Console sends `redeemSetup` without a session, as
`canaveral setup` does, then signs in to the new account with that password and
shows its account ID, which follows from the credential. When the answer to
`redeemSetup` is lost, it says that setup may have finished and names the
account ID to sign in with. A credential that is used, expired or unknown gets
the API's one refusal, and so does text that is not a setup credential.

### States

The Console uses the session when the file holds one for the same address, and
then asks the API who is signed in. The session model in
`src/model/session.rs` has these states:

| State | When | The screens show |
| --- | --- | --- |
| Connecting | Reading the file and asking the API | Loading |
| Signed in | The API answered who is signed in | The data |
| Signed out | No session, one for another address, or a file it cannot read | The sign-in form, the profiles and setup, and Try again |
| Session ended | The API refused the session | The sign-in form, the profiles and setup, and Try again |
| Connection lost | The API could not be reached or answered wrongly | What happened, and Try again |

A read that the API refuses for an ended session ends the session everywhere.
Other errors stay on the screen that read. Reads are not tried again on their
own: a person chooses Try again.

## Screens

Who sees an action follows the operation's `x-authorization` in the contract.

- **Account.** The details come from `getMe`, the organisations' names from
  `listOrganisations`. **Change name** sends `editMe` with the name and, as
  If-Match, the account's version from `getMe`; then the Console reads `getMe`
  again, so the navigation and the screen show the new name. **Accept an
  invitation** takes a setup credential that an owner issued to this account
  and sends `redeemSetup` with only the credential and the session, as
  `canaveral setup --accept` does; then it reads `getMe` and the organisations
  again, so the new membership shows. The API gives a used, an expired, an
  unknown credential and one meant to set up a new account the same refusal,
  `invalid_credentials`, and so does the Console, which empties the field. A
  refusal of the credential does not end the session. Text that is not a setup
  credential is refused before anything is sent, and a rate limit says how long
  to wait.
- **Installation.** Only an operator may read it, so anybody else is told so
  and nothing is read. The settings come from `getInstallation`: the name, the
  ID, when it was created and its revision. **Rename** sends
  `editInstallation` on that revision. The diagnostics come from
  `getInstallationDiagnostics`, with every field under a plain label. The
  control node that answers the request reports them, and the screen says so:
  another control node may report other values.
- **Organisations.** `listOrganisations`, every page, with each organisation's
  state and its member and project counts. **New organisation**, shown only to
  an operator, sends `createOrganisation` with a new organisation ID, a name
  and the account ID of its first owner, without issuing a setup credential.
  **Open** goes to the organisation's own screen, which reads
  `getOrganisation`. That screen is a route with the organisation's ID: the
  navigation highlights Organisations, and Back and Forward reach it like any
  other screen. The API cannot rename an organisation: `editOrganisation` only
  disables or enables one, which the Console does not offer yet.
- **Members, invitations and audit**, on the organisation's screen. Only an
  owner of the organisation may read or change them, so anybody else is told
  so and nothing is read; an owner's reads start once the organisation has
  been read. The members come from `listOrganisationMembers`, every page, with
  their role and whether their setup is pending. **Add a member** asks for a
  role and sends `createOrganisationMember` with a new member ID and a setup
  credential that the Console makes, as `canaveral member create` does; once
  the API answers, the one-time credential dialog shows the credential and when
  it expires, from the answer's `Canaveral-Expires-At`. **Change role** sends
  `editOrganisationMember` on the member's version, and **Remove** sends
  `deleteOrganisationMember` through a dialog that says what removal means; the
  last owner's refusal, `last_owner`, says to make another member an owner
  first. A member whose setup is pending gets **New setup credential**, which
  sends `issueSetupCredential` and replaces one that was not redeemed. An
  operator gets **First owner setup** while the organisation has no owner,
  which sends `issueFirstOwnerSetup`. The setup audit comes from
  `listSetupAudit`, every page, and **Details** reads one record with
  `getSetupAudit`: who issued it for whom, when, when it expires and whether it
  was redeemed. Each change reads the members, the audit, the organisation and
  the signed-in account again.
- **Nodes.** Only an operator may read any part of it, as on the installation
  screen. It reads `listNodes` (every page, shared with the node screen),
  `getNodeDefaults`, `listJoinTokens`, `getJoinMaterial` and `getControlSet`.
  Each node's row shows its state, roles and architecture, and **Open** goes to
  the node's own screen, a route with its ID below Nodes.
  - **Node.** `getNode`, every field under a plain label, and `getNodeUsage`,
    each budget beside what is reserved in it and what is free, in CPUs and
    binary units. **Edit** starts with the node's name, roles and budgets and
    sends `editNode` on the node's version with only what changed, as the
    command line tool sends only what it is given; an edit that changes nothing
    is refused before sending, and so is a role the API does not define. Roles
    are typed as `control` and host roles, separated by commas; a budget as CPU
    millicores, memory, disk and GPU memory, such as `4000, 8 GiB, 100 GiB, 0
    bytes`. The failover reserve and the volume budget are kept as read, and the
    tenancy is not offered yet. **Rotate identity** sends `rotateNodeIdentity`
    with a new mesh public key and endpoints. **Remove** and **Remove with
    reservations** send `removeNode` with `force` false or true. A refusal such
    as `role_has_reservations`, `node_has_reservations` or `last_control_node`
    is worded in the dialog.
  - **Defaults for joining nodes.** **Change defaults** sends `setNodeDefaults`
    on the defaults' version, with the roles and the three budgets typed as on
    the node.
  - **Join tokens.** The list shows each token's name, state, roles, expiry and
    the node that used it; an available token can be revoked with
    `revokeJoinToken`. **New join token** does what `canaveral node token
    create` does: it makes a join credential, composes the join string from the
    material read with `compose_join_string`, and sends `createJoinToken` with a
    new token ID, the credential and the optional name, roles and lifetime. Once
    the token is made, the one-time credential dialog shows the join string.
    Closing the dialog before the answer drops the join string; the token can
    then be revoked. The command's override of the enrolment addresses is not
    offered.
  - **Control set.** The committed voters, the leader and the position, the
    change waiting, if any, and the members that have not confirmed the
    committed set, with the position each last confirmed. **Prepare a change**
    takes the change as JSON, as `canaveral node membership` takes it in a
    file, and sends it against the committed position. **Apply**, **Archive
    checkpoint** (while the waiting change needs one) and **Withdraw** (before
    its joint step) are built from the waiting change and reuse its operation
    ID, as the contract asks.
  - **Placement.** **Explain placement** goes to a form for `explainPlacement`:
    architecture, host role, bucket, CPU millicores, memory, disk and GPU
    memory with binary units, and optionally an organisation, a simulated
    failover and a required node. The form is checked before anything is sent.
    The answer lists each node's decision, in the API's UUID order, and the
    node chosen, if any. It reserves nothing, and the screen says so.
- **Projects.** Projects belong to an organisation, so the screen first offers
  the organisations from `listOrganisations` as a choice, the first one chosen,
  then lists that organisation's projects with `listProjects`, every page. An
  owner of the organisation gets **New project**, which sends `createProject`
  with a new project ID and a new ID for the creator's own access as its first
  owner. **Open** goes to the project's own screen, a route with the
  organisation's and the project's IDs, which reads `getProject`. **Rename**
  sends `editProject` on the project's version, and **Delete** sends
  `deleteProject` through a dialog, then goes back to the projects; a project
  that still holds something is refused with `parent_not_empty`, which says
  so.
- **Access**, on the project's screen. `listProjectMembers` lists who has
  access and in which role. **Grant access** offers the organisation's members
  from `listGrantCandidates` and a role, then sends `createProjectMember`;
  **Change role** sends `editProjectMember` and **Remove** sends
  `deleteProjectMember`, both on the version that was read. The project member
  schema carries no ingress permission, so none is shown.
- **Keys**, on the project's screen. `listProjectKeys` lists them with what each
  may do, and **Details** reads one with `getProjectKey`. **New key** asks for a
  name and what the key may do, makes the key in the Console as
  `canaveral key create` does, and sends `createProjectKey` with exactly what
  the contract's request asks for: the name, the actions and the key itself,
  which the API keeps only as what it needs to check it. The key is shown once,
  and only after the API has answered: a refusal, or an outcome that stays
  unknown, never shows a key that the API may not know, and Try again after a
  lost answer sends the same key with the same operation ID. **Revoke** sends
  `deleteProjectKey` through a dialog that says programs using the key stop
  working.
- **Virtual machines.** Like the projects screen, it first offers the
  organisations and then that organisation's projects as choices, the first of
  each chosen, then lists the project's permanent virtual machines with
  `listVms`, every page, with each one's state, architecture and placement.
  **New virtual machine** asks for the name, the architecture, the platform,
  the image ID, the CPU millicores, memory and disk, and optionally the secret
  and volume IDs, checks them before sending, and sends `createVm` with a spec
  as `canaveral vm create` builds it. **New from JSON** takes a whole spec, as
  the tool takes a spec file, and refuses one that is not JSON or holds a field
  the tool does not know. **Open** goes to the machine's own screen, a route
  with the organisation's, the project's and the machine's IDs, which reads
  `getVm`: the spec under plain labels, the state, who manages it, its drift,
  its conditions and any reason its placement is blocked. **Edit** and **Edit
  as JSON** send `editVm` on the version that was read with the spec as read
  and only the edited fields changed, so a field the Console does not show is
  kept; an edit that changes nothing is refused before sending, and a version
  that changed meanwhile reads the machine again. **Change management** sends
  `manageVm` for direct changes or a stack by its ID, and **Delete** sends
  `deleteVm` through a dialog, then goes back to the list. The screen says
  what it does not offer: no operation starts or stops a machine, the
  installation does not start permanent machines yet, and they have no
  capability routes, so there is no screen, terminal or logs.
- **Queue.** An operator first sees how many requests wait in the whole
  installation, from `getEphemeralQueue`, which gives only that count. Then,
  for a chosen organisation and project, `listEphemeral` lists the project's
  ephemeral requests, every page, with each one's kind, image, state, size and
  lease end. **Open** goes to the request's own screen, which reads
  `getEphemeral` and `explainEphemeral`: what holds a waiting request back, or
  that nothing does. **Cancel request**, while it waits, sends
  `cancelEphemeral`; **Renew lease** takes a lifetime and sends
  `renewEphemeral`, and **Release lease** sends `releaseEphemeral`, both while
  the lease lasts. Each names the generation that was read. The project's
  policy comes from `getProjectEphemeralPolicy`, the organisation's from
  `getOrganisationEphemeralPolicy` for an owner, and the organisation's ceiling
  from `getOrganisationEphemeralCeiling` for an operator. A read that the API
  refuses is worded where the policy would be. The Console shows the policies
  and does not change them yet.
- **Routes.** With the same choices, `listRoutes` lists the project's routes,
  every page, with each one's listener, backend, state and publication. **New
  route** asks for the name, an HTTPS hostname or a TCP port, a service or an
  ephemeral request and its port, and the audience, checks them and sends
  `createRoute`; **New from JSON** works as for virtual machines. A route's own
  screen reads `getRoute` and shows its spec, state, management, drift and
  conditions, with **Edit**, **Edit as JSON**, **Change management** and
  **Delete** as for a virtual machine. An HTTPS route also reads its hostname
  claim with `getHostname`, and says when it has none. **Claim hostname** asks
  for the node IDs and sends `claimHostname` on the route's generation; the
  claim shows the TXT record to publish, and **Verify** sends `verifyHostname`
  and **Withdraw hostname** `withdrawHostname`, both on the claim's
  generation. A TCP route reads its publication with `getIngressPublication`.
  **Publish** asks for binds as `node@address`, separated by commas, groups
  them by node as the command line tool does, and sends `publishIngress` on
  the route's generation; **Withdraw publication** sends `withdrawIngress` on
  the claim's generation. Every refusal, such as `hostname_unavailable` or
  `ingress_port_taken`, is worded in the dialog.
- **Databases**, under Storage in the navigation. With the same choices,
  `listDatabases` lists the project's managed databases, every page, with each
  one's name, engine and the service it is connected to. The service is named
  from `listServices` across all pages. The picker offers only services in
  the desired state. When names repeat, both the picker and the database
  row include the service ID. Before the list loads or if the service is
  missing, the row shows the ID. **Refresh** reads both again, and a failed read of
  either is worded where it would show, with Try again. **New database** asks
  for a name, a DNS label of 1 to 63 lowercase letters, digits and hyphens, and
  an engine, PostgreSQL or SQLite, checks them before sending, and sends
  `createDatabase` with a new ID; it starts without a connection. The dialog
  says first that a database cannot be deleted yet, and that a project that
  holds one cannot be deleted either. **Connect**,
  or **Change service** for a database that is connected, offers the project's
  services by name, the current one chosen first, and sends `bindDatabase`
  with the service's ID on the version that was read; choosing the service it
  is already connected to is refused before sending. **Disconnect** sends
  `bindDatabase` with `serviceId` as an explicit null. A version that changed
  meanwhile refreshes the list and disables submission. Cancel the dialog
  and review the current connection before reopening it. Connect is disabled
  until the project has at least one eligible service. The contract lets an owner or a member
  of the project create and connect a database, and a viewer only read; the
  Console cannot learn a person's role in a project, so it offers the changes
  and words the API's `permission_denied`. A connection is saved intent, and
  the screen says so: it records which service the database is meant for, and
  the installation acts on it when it provisions the database and runs the
  service. The screen shows what the API keeps, never whether a database runs,
  is healthy or has been used by its service, and no credential: the contract
  carries none. It does not delete a database, which the contract does not
  offer yet.

## Theme

The Console follows the system appearance and has no switch of its own. The
colours are in `src/model/palette.rs`, with tests for their contrast, and
`src/kit/theme.rs` turns them into GPUI Kit tokens.

- Neutrals are warm, and none is pure black or white.
- The interface is monochrome. Colour is for meaning, such as an error.
- The selected row has a tone and a dot. Keyboard focus is a line, so the two
  stay apart when they fall on the same row.
- Space separates groups, not lines. In the dark theme, a raised surface is
  lighter.

## Keys

`Mod` is Command on macOS and Control elsewhere.

| Key | Does |
| --- | --- |
| `Mod`+`[` and `Mod`+`]` | Back and forward |
| `Alt`+`Left` and `Alt`+`Right` | The same, except on macOS |
| `Mod`+`1` to `Mod`+`9` | Go to a screen, in the order of the navigation |
| `Tab` and `Shift`+`Tab` | Move between controls |
| `Enter` in a text field | Sends its form, such as the sign-in |
| `Escape` in a dialog | Closes it, except the dialog that shows a secret once |
| `Mod`+`Q` | Quit |

## Build, run and test

Run these in `src/apps/console`. `rustup` installs the pinned toolchain the first
time.

```sh
cargo run                                          # opens a window
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked                                # opens no window
cargo deny check
```

The tests run GPUI without a display. They click, press keys and read the
accessibility tree, but they do not say how the window looks or what a screen
reader says. They reach the API only through the SDK's `testing::FakeApi`, and
keep the session in a temporary file, so no test uses the network or your own
session.

### See a screen without a display

`examples/snapshot` draws the real shell to a PNG file and opens no window:

```sh
cargo run --example snapshot -- nodes.png --route nodes --appearance dark
cargo run --example snapshot -- focus.png --size 900x600 --scale 2 --keys tab,down
cargo run --example snapshot -- account.png --route account --session signed-in
```

The default is the connection screen in light, 1280 by 800 points, with one
pixel for each point. `--scale 2` matches a Retina display. `--keys` presses keys
first, which shows the keyboard focus. `--session` picks the session of a fake
API, with invented data: `signed-out` (the default, with two made-up
profiles), `signed-in` (an operator, so the installation and nodes screens
have data too, with a project whose virtual machines, requests and routes the
`vm`, `request` and `route` screens show), `connecting`, `expired` or
`unreachable`. Look at both appearances when you change what a screen looks
like, and do not commit the images. A dialog opened with `--keys` is not drawn
yet: the image is taken before its entrance ends.

The image has the window's content, without the title bar that the system draws.
It is an example because Cargo builds examples with the development dependencies
and `cargo build --release` leaves them out, so neither the renderer nor GPUI's
test support reaches the application.

`tests/snapshot.rs` checks the size and the colours of two images on macOS. On
Linux the renderer needs a Vulkan or OpenGL driver. That has not been tried, so
the test does nothing there.

### Licences and advisories

The licence policy is `src/apps/console/deny.toml`. It repeats the root policy and
names each exception and each ignored advisory. An ignored advisory says why and
when to remove it. [The
notices](THIRD_PARTY_NOTICES.md) list what the application
must ship beyond the generated licence list.

The [`console` job](../../../docs/testing.md#full-validation-jobs) runs all of these on macOS
except `cargo run`.

## Plan

The Console includes sign-in, profiles, account setup, organisation and
project administration, nodes, placement, virtual machines, the queue,
routes and databases. See the [original delivery checklist](https://github.com/seventwo-studio/canaveral/blob/18541b1b44e590ebf21abfc5b38069e89e3663ae/src/apps/console/guide.md#plan)
for the order in which the screens landed. Maintainers track upcoming
work separately. The [API gaps](#gaps-in-the-api) below describe this
revision.

**Platforms.** macOS is first, then Linux. Windows follows when the SDK's private
storage supports it.

### What the web client had and this does not

- Use from a browser or a phone.
- Web addresses to share. `canaveral://` links can replace them later.
- Cookie sign-in and the gateway, which a native application does not need.

### Gaps in the API

- No operation starts or stops a virtual machine, and there is none for an image
  library or an overview.
- Permanent virtual machines have no capability routes.
- A database has no runtime state, credentials, deletion or a screen of its
  own in the contract: `DatabaseResource` is its name, engine and the service
  it is meant for.
- The Apple driver does not advertise the display capability.
- The daemon does not yet start permanent virtual machines or admit queued
  requests.
- `getEphemeralQueue` gives only how many requests wait, not which, so the
  installation queue is a count.
- The Console cannot learn a person's role in a project, so it offers a
  project's changes to every member of its organisation and words the API's
  refusal.
- An organisation cannot be renamed: `editOrganisation` only disables or
  enables one.
- The diagnostics describe only the control node that answers. No operation
  reads them from a chosen node.

### Open, for the owner

- **Another submitter's lease.** Who may view the screen or terminal of a machine
  that someone else leased? The API lets only the submitter claim a lease key,
  and only once.
- **A browser version.** GPUI can compile to WebAssembly, but without
  accessibility, credential storage or WebSockets, and at about 9 MB compressed.
  The recommendation is no for now. See the
  [open decision](../../../docs/architecture.md#open-decisions).
