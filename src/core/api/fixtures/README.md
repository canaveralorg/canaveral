# API fixtures

## The first-release exchange corpus

`exchanges/first-release.json` is the HTTP and watch traffic of one scenario
against the real daemon: setup and sign-in, the installation, two
organisations and a second person, a project with a member and a key, a
permanent service created and patched, housekeeping, a project watch, and the
refusals a client meets on the way (400, 401, 404 for a foreign and for a
missing organisation, 409, 412, 426, 428 and 429). It is first-release
evidence: from `0.10.0-rc.1` on it changes only on purpose.

`src/apps/daemon/tests/http/exchanges.rs` records it from the daemon and
compares it with this file byte for byte. Clients replay it from a local
server, `src/sdk/rust/tests/support/replay.rs`: the SDK in
`src/sdk/rust/tests/exchanges.rs`, the CLI and its MCP server in
`src/apps/cli/tests/exchanges.rs`. Each checks that it sends exactly the recorded
requests and decodes the recorded responses.
`src/apps/daemon/tests/durable.rs` drives the same scenario against a
daemon process, kills it with SIGKILL and replays every committed change,
which must answer with the same status, body and ETag. A watch cursor from
before the restart is refused once with close code 4409, because cursors are
sealed with a key that lives as long as the process; the watch then resumes
from a relisted cursor without repeating a message.

Rewrite the corpus after an intended change with:

```sh
CANAVERAL_UPDATE_FIXTURES=1 cargo test -p canaverald --test http exchanges::
```

### Format

The file is a JSON array of exchanges in the order the scenario sent them:

```json
{
  "name": "editServiceStale",
  "operationId": "editService",
  "request": {"method": "PATCH", "path": "/organisations/…", "query": null,
              "headers": {"if-match": "\"1\"", "operation-id": "…"}, "body": {}},
  "response": {"status": 412, "headers": {"etag": "\"2\""}, "body": {}},
  "frames": []
}
```

- `name` is unique; `operationId` is the operation in `src/core/api/openapi.yaml`, or
  `watch` for the WebSocket watch.
- `request.path` is below `/api/v1`; `request.query` is the raw query string
  or null.
- Request headers are limited to `operation-id`, `if-match`, `content-type`,
  `origin` and `sec-websocket-protocol`. The Authorization header is never
  recorded, and neither is Host, which carries the test's port.
- Response headers are limited to `content-type`, `etag`, `retry-after`,
  `cache-control`, `vary`, `www-authenticate`, `sec-websocket-protocol` and
  every `canaveral-*` header.
- Bodies are JSON, or null when empty.
- `frames` appears on a watch that switched protocols: the messages it
  received, in order, with a close frame written as `{"close": code}`.

Header names are lower case.

### Normalisation

Values that differ between runs become placeholders. One run maps the same
value to the same placeholder wherever it appears: in a path, a query, a
header, a body or a frame.

- IDs the scenario chooses are below 2^64 and stay as they are. Any other
  ID, such as an account ID, becomes `ffffffff-ffff-4fff-bfff-…` numbered in
  order of first appearance.
- Credentials, the string values of `token` fields, become `credential-N`.
- Cursors, the values of `cursor`, `nextCursor` and `watchCursor` and the
  `cursor` query parameter, become `cursor-N`.
- Clock readings, numbers under keys ending in `At`, `at` and `logicalTime`,
  and the `canaveral-logical-time` and `canaveral-expires-at` headers, become
  `1000000000`.
- `uptimeSeconds` becomes `0` and `daemonVersion` becomes `daemon-version`.

The node reports a fixed inventory, so the corpus does not depend on the
machine that records it. ETags are resource versions, which the scenario
determines, so they stay as they are.

## The client conformance corpus

`conformance/*.json` holds the cases of client behaviour that a recorded
daemon run cannot produce: how a client encodes a request and what it
returns for an answer that the daemon would give only by accident or never.
One file covers one theme: `paths_and_queries`, `payloads`, `errors`,
`conditional_requests`, `credential_scope`, `operation_ids`, `retry_after`
and `watch_reconnect`. A case never repeats an exchange of
`exchanges/first-release.json`.

`src/sdk/rust/tests/conformance.rs` runs every case through `testing::FakeApi`.
Each case is a test named after its file and case, for example
`conformance::paths_and_queries::list_nodes_escapes_a_cursor_and_sends_the_limit`,
and a test fails when a file and the test list disagree. A later runner can
replay the same cases against `canaverald`, which is how CVRL-90 can check
that a client and the daemon agree. That runner does not exist yet.

### Format

A file is `{"theme": "...", "cases": [...]}`. A case has a unique `name` in
`snake_case` and a `kind`: `request` (the default), `retry` or `watch`.

A `request` case:

```json
{
  "name": "a_stale_version_reports_the_current_one",
  "operationId": "editNode",
  "pathParams": ["00000000-0000-4000-8000-000000000004"],
  "query": {},
  "headers": {"If-Match": "3", "Operation-Id": "…"},
  "body": {"name": "mac-1"},
  "credential": "session",
  "sent": {"path": "/nodes/…", "query": [], "ifMatch": 3, "operationId": "generated", "body": {"name": "mac-1"}},
  "response": {"status": 412, "headers": {"ETag": "\"7\""}, "body": {}},
  "expect": {"outcome": "api_error", "code": "version_conflict", "status": 412, "currentVersion": 7}
}
```

- `operationId` names the operation in `src/core/api/openapi.yaml`. `pathParams` are
  its path parameters in the order of the path; `query` maps each query
  parameter to its value, an array for an array parameter; `headers` holds
  `If-Match` as the bare version number and `Operation-Id` when the case
  chooses one. A runner maps the operation to its client call.
- `credential` is `session`, `project_key`, `lease_key` or `anonymous`. A
  fake API does not record the credential, so a runner against a daemon
  checks the `Authorization` header as well.
- `sent` is what the client must put on the wire: `path` below `/api/v1`
  with the IDs filled in, the decoded `query` pairs in order (an array goes
  into one pair, joined with commas, because the contract says
  `explode: false`), the `ifMatch` version or null, the `operationId`
  (a UUID, `generated` for any UUID, or null for a read) and the JSON `body`
  or null.
- `response` is what the API answers: `status`, `headers` and a JSON `body`
  (null when empty), or `{"disconnect": true}` for a connection that is lost.
  `responses` lists the answers to successive attempts when the client
  repeats the request by itself, with `retries` (`read`, `mutation`) set
  and `sentCount` the number of requests the client sends. Every repeat must
  be the same request.
- `expect.outcome` is `ok` (with `status` and optionally `data`),
  `api_error` (with `code` and `status`, and `currentVersion` from the ETag
  or `retryAfterSeconds` where the case is about them), `uncertain` (the
  mutation may have committed: `reason` is `transport`, `server`, `refused`,
  `timeout` or `interrupted`, with the problem's `code` if there was one, and
  `retryAtAfterSeconds` for a Retry-After) or `invalid_response` (with
  `status`).

A `retry` case adds `steps`: the first sends the call and each later one asks
for the same operation again. A step is `{"via": "send" | "retry" |
"retry_with", "response": …, "expect": …}`; `retry_with` adds `account`, the
account of the session that replays. Every step sends the same request,
operation ID included.

A `watch` case follows a scope across connections: `scope`, the starting
`cursor` (null for none), `connections` in the order the client opens them,
the expected `events` and `connectionCursors`, the `cursor` query of each
connection attempt (null for none). A connection is `{"frames": […]}`, with
a message, `{"problem": …}` for a problem frame or `{"close": code}` for a
close; `"lost": true` drops it after its frames. `{"refuse": response}`
answers the upgrade in HTTP instead. An event is `relist`, `live`,
`reconnecting`, `signed_out`, `access_lost`, `end`, `<kind>:<cursor>` for a
message of the kind `upsert`, `delete` or `checkpoint`, or `error:<code>`.
