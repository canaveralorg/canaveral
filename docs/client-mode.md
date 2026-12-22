# Client mode

Status: accepted direction, 22 December 2026. The owner decided the
direction (D126) and the five questions it raised (D127 to D131) in the
[architecture](architecture.md#decision-log). The rest is the lead's design
and may change in review. Nothing of it is built yet.

## What it is

A person's laptop, phone or CI runner reaches what runs on the cluster from
outside it, the way a device on a Tailscale network reaches its peers. It
connects to a container's port, a service by name, a permanent VM or an
environment, after signing in, without becoming part of the cluster.

The owner's wording (D126): "a full client mode that is not part of the node
network perhaps but more a 'outsider' that needs to consume things running on
it but in an authenticated fashion".

## What a client is not

A client is not a node. It holds no cluster state, takes no part in Raft,
leases or fencing, and never appears in a node's peer plan. Losing a client,
or a thousand clients, changes nothing about the cluster's safety. Its access
can be taken away at once without a recovery epoch, a revocation journal or
read-back from every host. This keeps the [fencing](architecture.md#fencing)
and [mesh](architecture.md#mesh) proofs of phase 1 unchanged.

## The picture

```text
  Your device                          Cluster
 ┌──────────────────┐   TLS   ┌──────────────────────┐ mesh ┌──────────────────┐
 │ cvl connect      │────────▶│ API node             │─────▶│ host of workload │
 │  127.0.0.1:5432  │ stream  │ authorises the grant │      │ dials the        │
 │  ↳ db.project    │         │ relays the stream    │      │ workload address │
 └──────────────────┘         └──────────────────────┘      └──────────────────┘
        │  later: one tunnel interface, many names
        ▼
 ┌──────────────────┐ WireGuard ┌──────────────────────┐ mesh ┌──────────────────┐
 │ cvl up           │──────────▶│ access gateway node  │─────▶│ project network  │
 │ web.project.cvl  │ client key│ client address pool, │      │ (per-project /20)│
 │ any granted port │           │ per-client filter    │      │                  │
 └──────────────────┘           └──────────────────────┘      └──────────────────┘
```

## Identity

A **client** is a credential bound to one person, or to one automation's
project key, and to one device. A signed-in member enrols a device with
`cvl client enrol`, or in the Console. Enrolment creates a client resource in
the member's organisation that names the device, its public key and an
expiry. The member can list and revoke their clients, and an organisation
owner can revoke any client in the organisation.

A project key can also act as a client, but only when its allowlist
carries the new `client:connect` action (D128). Existing keys gain nothing.

A device stays valid for 30 days after a signed-in session last used it,
and is renewed by use (D131). Revocation takes effect at once either way.

A client grants nothing by itself. It proves who is connecting. What the
client may reach is decided per connection by the person's project role and
the target's exposure, below.

## What a client may reach

A target is reachable from clients only where the project says so:

- A **service port** named in the service spec, marked with a new field
  `clients: true` on that port (D129). Exposure is declared where the port
  is, needs no route and stays apart from public ingress.
- A **permanent VM port**, once permanent VM targets exist (D102 keeps them
  out of 0.10).
- An **environment port**, through the existing `network.tunnel` capability,
  for the lease holder. Watching someone else's lease stays with the open
  decision "Viewing a lease you did not submit".

A connection is authorised when the client is valid, its person or key holds
the project owner or member role (D127; a viewer may not connect), or is a
project key with `client:connect`, and the target port is exposed to clients. Each authorised
connection is recorded with the client, the target and the time, so that an
organisation can see who reached what.

`mesh_only` keeps its meaning: reachable by nodes only. It never admits a
client.

## Transports

Two transports carry the same grants. The first works everywhere and needs no
privileges on the device. The second gives the Tailscale experience of
names and any granted port without per-port commands.

### Phase A: streams through the API

`cvl connect <target> <port> [--local 127.0.0.1:PORT]` opens a local
listener. Each accepted connection opens one TCP stream through the API's
existing WebSocket stream transport, the same framing, credit and limits as
`network.tunnel` (`canaveral.network.v1`). The API node authorises it and
relays it over the mesh to the target's host, which dials the workload's
project address.

- Works from any device that can reach the API, with no VPN, root or kernel
  extension.
- Reuses the capability stream code, the SDK's `network_tunnel` and its
  bounds.
- Needs: a client credential type, a target key for service replicas (and
  later VMs) beside the lease key, a cross-node hop for network streams
  (today a stream must arrive at the lease's own node, `capability_remote`),
  and a host-side dialer into the project network.
- The Console gets the same as an "Open port" action that prints the local
  address.

### Phase B: an access gateway

`cvl up` starts a userspace WireGuard tunnel to one or more **access
gateway** nodes, a host role chosen by the operator like ingress. The
gateway gives each client an address from a client pool that does not
overlap any project /20, and forwards only to targets the client's grants
allow, filtered per client on the gateway. A resolver on the gateway answers
`<service>.<project>.cvl` with addresses the client may reach.

- The device sees names and ports as if it were on the network, which is the
  Tailscale experience.
- Client keys live in their own key space, enrolled and revoked through the
  API. A gateway is the only node that knows them, so a client still never
  appears in a node's peer plan.
- Needs: the gateway role, the client address pool, a per-client forwarding
  filter, readable service names (today only `svc-<uuid>` resolves), and a
  client app per platform with a tunnel extension on macOS, iOS and Android.

## Order

The first release ships phase A only (D130).

1. Client identity and enrolment, with revocation, expiry and the audit
   record.
2. The `clients` field on service ports.
3. Phase A for service ports, then environments, in the CLI and the Console.
4. Readable service names in the project resolver.
5. Phase B, after phase A has run on real hardware.

## Decisions

| # | Question | Answer |
| --- | --- | --- |
| D127 | Who may connect | Project owners and members. Viewers may not. |
| D128 | Project keys as clients | Yes, with a `client:connect` action in the key's allowlist. |
| D129 | How a port is exposed | Per port in the spec, `clients: true`. |
| D130 | Transparent tunnel in the first release | No. API streams (`cvl connect`) first; the gateway tunnel follows. |
| D131 | Device validity | 30 days after last use by a signed-in session, renewed on use. |
