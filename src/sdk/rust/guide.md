# SDK

The Canaveral SDK is the Rust crate [`canaveral-sdk`](.). It is the
only way a first-party program reaches the API. The CLI, the MCP server and the
Console use it. None of them builds its own requests. The
architecture sets this rule under [clients and the API](../../../docs/architecture.md#clients-and-the-api).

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

Calls and responses are typed. A generated method returns a `Call<R>` whose
`R` is the operation's response type from `canaveral_sdk::types`: `()` when
the operation answers without a body, and `serde_json::Value` when its
successes have no single type. Awaiting it gives an `ApiResponse<R>`, and:

- `value()` reads the body into `R` and returns a `Decoded<R>`, whose
  `unknown_fields` holds the JSON Pointers of the fields that `R` does not
  declare, such as those a newer installation added.
- `json()` (and the `data` field) is the body as the API sent it, so a field
  that this version does not know is still there.
- `decode` and `decode_checked` read the body into a type of your own, as
  before, and `Decoded::from_json` does the same for any JSON, such as the
  resource of a watch message.

A method that takes a JSON body takes `impl Into<Body<T>>`, where `T` is the
operation's request type: pass the generated type itself, or `Body::raw(value)`
to send JSON as it is, field for field and without a check against `T`.
`Body` leaves its content out of `Debug` and clears its memory when dropped.

Two paths, then. The typed path is for programs that build a request or read a
response: the compiler checks the names. The raw path is for editing: an
editor that sends a whole resource back starts from `json()` and sends it with
`Body::raw`, so that fields this version does not know are never dropped;
one that edits the typed value should refuse to save while `unknown_fields`
is not empty. The CLI's `edit` commands and its other JSON input take the raw
path. Nothing checks a body against the schema.

`Call::untyped` (and `ApiResponse::untyped`) forget the type, for code that
keeps calls of several operations together, such as a store of pending
changes; the call keeps its operation ID, body, version and credentials, so it
is still the same operation. `collect_pages` and `pages` take calls of any
type.

The client runs on your tokio runtime. It starts no runtime and no task, and it
never blocks a thread. Its clones are cheap and share their connections. Calls
and streams are `Send + 'static`, so a program with an executor of its own can
run them on a small tokio runtime and pass the results back. The few methods that
borrow a client or session need a clone inside such a task.

## Trust and credentials

The API address is an HTTPS origin or a loopback HTTP origin. For HTTPS, pass
the installation's CA certificate. The client trusts no other authority, and it
ignores proxy settings and redirects. A cleartext `localhost` origin connects
only to `127.0.0.1` and `::1`, whatever a resolver or a hosts file says.

`Credentials` holds a session token, a project key or a lease key. `Debug`
output of credentials, calls, capability calls and responses leaves secrets
out. `Secret`, `Credentials` and request bodies clear their memory when they
are dropped. These copies can still hold a secret after use:

- the buffers in which the HTTP and WebSocket libraries assemble and send a
  request, including its `Authorization` header;
- response bodies, such as a new project key or lease key, and the values
  decoded from them;
- the arguments of a `CapabilityCall` that you keep, such as text typed into a
  terminal;
- anything you copy out of a `Secret` with `expose`.

### Profiles and the shared sign-in

With the feature `stored-credentials`, `stored::ProfileStore` keeps one profile
per installation that a person uses. A profile has a name, an API origin, the
account of its latest sign-in, a copy of the installation's CA certificate and
a session of its own:

```text
<state>/profiles/.generation          grows with every change
<state>/profiles/<name>/profile.json  name, origin, account
<state>/profiles/<name>/ca.pem        CA certificate, for HTTPS
<state>/profiles/<name>/session.json  the session token and its origin
```

`<state>` is `~/Library/Application Support/Canaveral Core/state` on macOS and
`$XDG_STATE_HOME/canaveral-core` on Linux, by default below `~/.local/state`.
A profile name is 1 to 64 lowercase letters, digits, `-` or `_`.

`SessionStore::shared()` is the session of the profile `default`, which a
program uses when the person names no profile. The first call of
`ProfileStore::shared()` moves the single `session.json` of earlier versions
into that profile, once, while the profile does not exist. A file that is not a
valid session stays where it is.

- Every change holds an exclusive lock on the `profiles` directory, and every
  read a shared one. A program waits up to five seconds for another one, and
  then reports `StoreError::Busy`.
- `SessionStore::forget` removes a session only if the file still holds the
  one that was signed out. Another program's newer sign-in stays.
- `ProfileStore::generation` is one small file read. Poll it, for example once
  a second, and read the profiles again when it changes. There is no file
  watcher.
- `ProfileStore::remove` deletes a profile with its session without signing it
  out. Sign out first.

These functions block for a short file operation, so call them outside a UI
thread. The client itself never reads a file.

### What the store checks

A session, profile or credential file is read only if, checked on the opened
file:

- it is a regular file and not a symbolic link;
- the user who runs the program owns it;
- its group and others have no permission;
- it has one name, so no hard link elsewhere can change it;
- on macOS, it carries no extended access control list.

The directory that holds a session or profile file must belong to that user or
to root, and no other user may change it, unless its sticky bit stops others
from replacing a file they do not own, as on `/tmp`. Writes create directories
with mode `0700` and files with mode `0600`, remove the ACL entries that a new
file inherits on macOS, and replace a file in one step.

The store does not check:

- directories above the one that holds the file;
- the access control lists of directories;
- on Linux, POSIX ACLs: a file's mode `0600` masks every named user and group;
- CA certificate files, which are public; a profile's copy is checked like
  the other profile files.

### Windows

The module is built only on Unix, and neither the stored sign-in nor the CLI is
supported on Windows in the first release (owner decision, 15 December 2026).
Supporting it later would need:

- an access control list that grants the user alone access, set on each file
  and directory and checked on read in place of mode bits and the owner;
- or the Windows Credential Manager or DPAPI for the session token;
- `%LOCALAPPDATA%\Canaveral Core` as the state directory;
- a lock on a file of its own with `LockFileEx`, because a directory cannot be
  locked;
- a replacement of a file in one step with `MoveFileEx` or `ReplaceFile`, and a
  removal of a profile that tolerates files that another program has open.

## Errors and repeated requests

`Error` is an enum that can be cloned. It holds no text for people to read.
`code`, `status`, `retry_after` and `current_version` return what the API
reported.

A mutation that was sent and got no definite answer may have taken effect.
The client then reports `Error::UncertainMutation`, and never a definite error,
until the API settles the outcome. A 408 or a 5xx is no definite answer, except
`ssh_host_key_changed`, a 5xx that the API returns only before it starts a
change. `refused_before_change` tells which refusals are definite.

`retry` sends the same operation ID, version and body again, so it returns the
outcome instead of making the change twice.
After a new sign-in, `retry_with` does this with the new session. The API
keeps a receipt per account, so name the account that the original session
belonged to: the client asks the API whom the new session belongs to and
sends nothing else unless that is the account. A project key's receipts belong
to that key, so only `retry` with the original key can replay them. Naming the
operation ID that a call already has keeps what its earlier sends showed.

A `Retry-After` header asks for at most an hour: a longer one counts as an
hour.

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
| `CapabilitySession::network_forward` | The tickets of connections to a port that the target listens on |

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
with the one you have. A change without its resource version, or a
message of another protocol version, ends the watch with an error instead, so
the cursor never moves past a change that the SDK could not read. So does a
message over 128 KiB, with `Error::ResponseTooLarge`: it would arrive again
after a reconnect.

A `CapabilityConnection` carries one call at a time. A call that stops
waiting before its whole reply arrived, because its future was dropped, its
time ran out or the reply was unreadable, closes the connection, because a
later call would read that reply as its own. Open another connection then.

A display stream checks the size, digest and dimensions of each image against
the API's manifest, and asks for the next image only when you do. It checks
the PNG signature and the width and height in its header, but it does not
decode the image. A program that shows it must handle a decoder that refuses
the image.

The API has no stream for service output. Read it with `get_service`.

[Network access](../../core/access/capabilities/guide.md) to a lease uses `canaveral.network.v1`, one
WebSocket per TCP connection, pinned to the target's loopback address.
`CapabilitySession::network_tunnel` dials a port of the target and returns a
`NetworkStream` once the API confirms it is open. `network_forward` listens
on a port and returns a `NetworkListener`, a `Stream` of opaque tickets, one
per incoming connection: `accept` attaches a ticket to a new `NetworkStream`
on a new socket, and `reject` refuses it. A `NetworkStream` reads binary frames
of 1 to 32768 bytes and writes only within the send credit that the API
announced, waiting for more when it is used up. `half_close` ends this side's
direction and the peer's `half_close` event ends only its own. A problem frame
is `Error::Api` with its code, and a close of the connection without a `close`
event is `Error::Closed`. A lease holds at most four sockets, so a fifth is
refused with `capability_busy`; a stream and each ticket's stream take one
each. These streams have no Operation-Id, cursor or replay: after an error,
open another. A `NetworkStream` carries one call at a time, so alternate
`read` and `write` instead of waiting on both. They are not exposed as an MCP
tool.

## Tests of a program

With the feature `testing`, `testing::FakeApi` answers requests and streams from
memory. Nothing it answers needs a network. A wait between two attempts still
needs a tokio context.

## Transport

Only `src/sdk/rust/src/transport/http.rs` uses an HTTP or WebSocket library or
opens a connection. `npm run check:boundaries` enforces this. Outside its
tests, no other client may:

- depend on an HTTP or WebSocket client library, such as reqwest, ureq,
  hyper, h2 or a tungstenite crate, or an extension of one;
- name such a library, or open a connection with `std::net`, `tokio::net` or
  `std::os::unix::net`. Address types such as `std::net::SocketAddr` stay
  allowed.

The SDK exports neither its transport module nor a library type. The check
also reads `src/apps/console/Cargo.toml` and the Console's `src` and `examples`,
because the Console is a workspace of its own: it may not name such a library
or `std::net` at all. It keeps the SDK free of Canaveral's server crates.

The SDK links no workspace crate, and the CLI none but the SDK: neither build
has a store, driver or apply dependency (D72). Development dependencies are
not part of a build, so the SDK's tests link `canaveral-domain` to compare the
credentials it generates with the daemon's, and the CLI's tests link it to
compare the CLI's copy of the output escape with the host's. The check refuses
a normal or build dependency of either on any other workspace crate.

## Open points

- A reply on a capability stream names no call, so a connection carries one
  call at a time, and the SDK closes a connection whose call stopped waiting
  before its whole reply arrived. A correlation ID in each request and reply
  would let a connection survive that and carry calls side by side. It needs a
  change of the `canaveral.capability.v1` protocol.

## Generated code

The crate `canaveral-sdk-codegen` (`tools/build/sdk-codegen`) writes
`src/sdk/rust/src/generated/` from the assembled contract,
[`src/core/api/openapi.yaml`](../../core/api/openapi.yaml), which
[the API contract guide](../../../docs/api-contract.md) describes:

- `routes.rs`: one route per operation (method, path, query parameters,
  whether it takes `If-Match` and a body) and the table that `routes()`
  returns.
- Each product area’s `operations.rs`: one method of `CanaveralClient` per operation, named after
  its `operationId` in snake case (`getOpenApi` is `get_open_api`). Its
  arguments are the path parameters in the order of the path template, each a
  `Uuid`; then `version` when the operation takes `If-Match`; then the query
  options; then the JSON body as `impl Into<Body<T>>`, `T` being the request
  body's type. It returns `Call<R>`, `R` being the type of every successful
  response body: `()` when none has a body, and `serde_json::Value` when the
  successes differ or the contract names no generated type. The doc comment is
  the operation's summary and its request line. The compiler also checks each
  signature against its route.
- `options.rs`: the query options. An operation whose only query parameters
  are the shared `ListCursor` and `Limit` takes `ListOptions`; any other
  operation with query parameters takes its own `<OperationId>Options`, one
  field per parameter in snake case. A required parameter is a plain field and
  an optional one an `Option`, except an array, which is a `Vec` that is left
  out when empty. An ID is a `Uuid`, an integer whose maximum fits a `u16` a
  `u16` and any other integer a `u64`. A string enum is the component's type
  when the parameter refers to one, and otherwise an enum of its own named
  `<OperationId><Parameter>`, with the same `Unknown(String)` fallback as the
  wire types. Options derive `Default` unless a required field is an enum.
- The operations that answer over WebSocket (`watchResources`,
  `streamCapabilities`) and the one whose path names a capability rather than
  an ID (`invokeCapability`) get no generated method: `watch`,
  `watch_once`, `capability_session` and `invoke_capability` build them by
  hand, as do the helpers for pages.
- `error_codes.rs`: `ErrorCode`, one variant per code of the contract's
  `ErrorCode`, sorted.
- `types.rs`: the wire types, public as `canaveral_sdk::types`.

The SDK does not depend on the generator (D72): the output is committed. After
a contract change, run `cargo run --locked -p canaveral-sdk-codegen`.
`cargo run --locked -p canaveral-sdk-codegen -- --check` writes nothing and
fails, naming each stale or missing file, when the committed output differs
from what the contract gives; `cargo test -p canaveral-sdk-codegen` runs the
same check.

### How a schema becomes a type

- Every component schema keeps its name. An inline request or response body
  is named `<OperationId>Request` or `<OperationId>Response`, with the status
  code appended when an operation has several inline responses, and a nested
  inline object `<Parent><Property>`, all in PascalCase. A name used twice
  fails the generator.
- An object becomes a struct with a serde rename on every field. The client
  tolerates unknown fields whatever `additionalProperties` says, so a newer
  server does not break it; an object with `additionalProperties: true` keeps
  them in `extra`. `allOf` merges its parts into one struct.
- A field the contract does not require is an `Option`. One that may also be
  `null` is an `Option<Option<_>>`, so an absent field and `null` both
  survive a round trip. A nullable component is an alias of `Option`.
- A string enum becomes an enum with an `Unknown(String)` fallback for values
  this version does not know. The component `ErrorCode` is the SDK's own
  `ErrorCode`.
- A `oneOf` or `anyOf` becomes an enum with one variant per alternative.
  Decoding takes the first alternative that decodes, matches every value the
  contract fixes (`const`), holds no unknown enum value and encodes back to the
  same JSON; failing that, the first that decodes and matches; failing that,
  the first that decodes. The contract uses no `discriminator`, and the
  generator refuses one until it supports it.
- `format: uuid` becomes `Uuid`. An integer with a minimum of zero or more is
  a `u64`, any other integer an `i64`, a number an `f64`, and a schema without
  a type `serde_json::Value`. The contract has no `date-time` field. Lengths,
  patterns and bounds are the server's to check.

### Names that changed when the methods were generated

Every method kept its name and arguments. Four option types took the name the
rule above gives them. Their old names were deprecated aliases while the callers
moved, and are now removed, together with the untyped signatures (CVRL-106):

| Before | Now |
| --- | --- |
| `ServiceOptions` | `GetServiceOptions` |
| `ServiceOutput` | `GetServiceOutput` |
| `PlacementOptions` | `ExplainPlacementOptions` |
| `GrantCandidateOptions` | `ListGrantCandidatesOptions` |

Some fields changed type with the rule and have no alias:
`RemoveNodeOptions::force` is an `Option<bool>` (it was a `bool`);
`GetServiceOutput` is a string enum with an `Unknown` variant and is no
longer `Copy`; in `ExplainPlacementOptions`, `role` is a `types::HostRoleV1`,
`bucket` an `ExplainPlacementBucket` and `workload_kind` an
`Option<ExplainPlacementWorkloadKind>` (they were strings), and the type no
longer implements `Default`.

### Reading the contract from a daemon

`get_open_api` calls `GET /api/v1/openapi.json`. A daemon answers a signed-in
caller with the contract it was built with, byte for byte the
`src/core/api/openapi.json` of its build: the same document as `canaverald --openapi`.
It describes the build, not the node. Without a valid session the daemon
answers 401, and a project or lease key gets 403. See
[the API contract guide](../../../docs/api-contract.md#discovery).

`cargo test -p canaveral-sdk --test types` decodes every example in the
contract and every body of the first-release exchange corpus
([`src/core/api/fixtures/exchanges/first-release.json`](../../core/api/fixtures/exchanges/first-release.json))
into its type, and checks that it fits and encodes back to the same JSON. A
request body counts only when the server accepted it, since the corpus also
records requests that are malformed on purpose.

## Operations

`cargo test -p canaveral-sdk --test contract` compares every method with
[`src/core/api/openapi.yaml`](../../core/api/openapi.yaml): its HTTP method, path, query
parameters, version and body. It also sends a real request of every operation,
including the watch and capability requests that the SDK builds by hand,
through the in-memory transport. Each path parameter gets a value derived from
its name, so a parameter in the wrong place, an undescribed or missing query
parameter, a repeated name where the description says `explode: false`, or a
missing version or body fails the test. It also compares the error codes.

[The API reference](../../../docs/api-reference.md) lists every operation with its SDK entry
point, parameters, bodies, responses, error codes and WebSocket subprotocols,
and maps each schema to its type. `canaveral-sdk-codegen` writes it with the
generated code, and `canaveral-sdk-codegen --check` fails when it is stale. A
test of the codegen crate checks that it names the same operation IDs as the
SDK's route table.
