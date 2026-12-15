# API fixtures

## The first-release exchange corpus

`exchanges/first-release.json` is the HTTP and watch traffic of one scenario
against the real daemon: setup and sign-in, the installation, two
organisations and a second person, a project with a member and a key, a
permanent service created and patched, housekeeping, a project watch, and the
refusals a client meets on the way (400, 401, 404 for a foreign and for a
missing organisation, 409, 412, 426, 428 and 429). It is first-release
evidence: from `0.10.0-rc.1` on it changes only on purpose.

`crates/canaverald/tests/http/exchanges.rs` records it from the daemon and
compares it with this file byte for byte. Clients replay it from a local
server, `sdk/rust/tests/support/replay.rs`: the SDK in
`sdk/rust/tests/exchanges.rs`, the CLI and its MCP server in
`apps/cli/tests/exchanges.rs`. Each checks that it sends exactly the recorded
requests and decodes the recorded responses.
`crates/canaverald/tests/durable.rs` drives the same scenario against a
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

- `name` is unique; `operationId` is the operation in `api/openapi.yaml`, or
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
