# Capability contract definitions

The capability contract is part of the API. [`src/core/api/openapi.yaml`](../../api/openapi.yaml)
holds the only definition of each operation, owned by Access. That file is
generated from `src/core/api/root.yaml` and the owner fragments; the
[API contract](../../../../docs/api-contract.md) says how. This document
says where to find each part and how it differs from the release 0.9
[capability contracts](https://github.com/seventwo-studio/canaveral/blob/v0.9.0/docs/capability-contracts.md), which it replaces for the
new core. [Target capabilities](guide.md) describes how targets behave, and
[Extending the core](../../../../docs/extending.md#a-capability-or-a-vm-driver) lists the steps to add one.

| Part | Definition in `src/core/api/openapi.yaml` |
| --- | --- |
| Operation names | `CapabilityOperation` |
| Request, arguments and mutation number of each operation | `CapabilityRequest` |
| Result of each operation and transfer step | `x-capability-results` on `invokeCapability` ([extension keys](../../../../docs/api-contract.md#extension-keys)) |
| Errors | `CapabilityError` |
| Advertised operations and limits | `TargetCapabilities`, `NetworkLimits` |
| Display and network streams | `DisplaySubscribe`, `DisplayControl`, `DisplayEvent`, `NetworkOpen`, `NetworkControl`, `NetworkEvent` |

The Rust types in `src/core/access/capabilities` are written by hand, because
the repository generates no Rust from the API. The tests in that crate's
`tests/api` compare both sides and fail on a difference in operations, fields,
types, bounds, errors or results. To change the contract, edit the API source
and regenerate it as the [API contract](../../../../docs/api-contract.md#change-the-contract)
describes, then change the Rust types, and run:

```sh
cargo run --locked -p canaveral-api-gen -- write
cargo test -p canaveral-capability --locked
```

Adapters enforce some API bounds after decoding, such as a nonzero port. The
test names each one by operation and field. The private node-to-agent envelope (`Reply`, the channel
frames and `managed_staging`) is not part of the API.

## Limits the schema leaves to the target

| Limit | Where it applies |
| --- | --- |
| Bytes of a path (4,096) and segment (255) in UTF-8 | Every target. The schema counts characters, so a longer non-ASCII path can match it and still return `invalid_path`. |
| Backslashes and colons in a path, including drive prefixes | Windows targets refuse them. Other targets treat them as part of a name. |
| Advertised limits, such as `list_entries` and `timeout_ms` | The target's advertisement. |
| 32 key codes per call, mapped codes only | [RFB adapter](guide.md#display-and-input) |
| 64 printable ASCII characters per text call | RFB adapter |
| A display request up to 1280 by 1024 | RFB adapter |
| Pointer buttons up to 127 and coordinates inside the display | RFB adapter |

An adapter can set a lower limit than the contract, and another adapter can
allow more than RFB does.

## What changed from release 0.9

The architecture sets the operations
([D15](../../../../docs/architecture.md#reaching-into-a-target)) and drops 0.x compatibility
(D19). The contract therefore keeps all nine capabilities and uses the
operations the new core already serves.

### Carried over

| Release 0.9 | Now | Difference |
| --- | --- | --- |
| `files` list, read, write, stat, delete | Same names | Paged by cursor instead of truncated. Reads and writes carry at most 32 KiB of data with an offset. Writes state `replace` and `mode`. Entries have `bytes` and no `modifiedAt`. Symlinks are reported as `other`. |
| `files` transfer | `files.upload`, `files.download` | The `steps` model, with an intent of path, length, SHA-256 and `replace`. The `stream` mode and the durable transfer resource are gone. An unconfirmed publication returns `capability_publish_uncertain` (503) instead of `upload_publication_uncertain` (409) or a `publication_unknown` step receipt. Repeat the same request on the same channel with the same mutation number, as [managed file transfer routing](guide.md#managed-file-transfer-routing) describes. It returns the recorded outcome if the host has one and otherwise stays uncertain, without sending the publish again. |
| `terminal` open and its session controls | `terminal.open`, `attach`, `resize`, `write`, `reconnect`, `close` | Each control is an operation. Output resumes from a byte cursor. Rows and columns go up to 65,535 instead of 500. |
| `commands` run and cancel | `commands.run`, `inspect`, `cancel` | `run` returns a handle, and `inspect` reports state, exit code, signal and output. `argv` became `program` and `args`, with `env`, `cwd` and `stdin`. |
| `display` view | `display.open`, `frames`, `close` | Verified PNG frames on credit instead of a raw RFB session. |
| `input` tap and swipe | `input.pointer`, `input.gestures` | One pointer state or a list of timed touch points. |
| `input` key and text | `input.keys`, `input.text` | Keys are DOM key codes with an explicit press or release. |
| `accessibility` tree and act | `accessibility.tree`, `query`, `act` | Nodes have `id`, `parent`, `role` and `name`. Trees are paged. An action names a node and has no `snapshotId`. |
| `apps` list, install, launch, terminate | Same names | `install` takes a workspace path instead of an artifact ID. List entries have only `app`. |
| `lifecycle` start, stop | `lifecycle.start`, `stop`, `restart` | Each takes an `Operation-Id` and keeps a receipt. |
| Error `capability_unsupported` | `CapabilityError` | Same refusal before dispatch, with status 422 instead of 409. The other codes replace per-route status messages. |
| Descriptor `version`, `operations`, `limits` | `TargetCapabilities.advertisement` | One flat set of limits for the target. |

### Not carried over

| Release 0.9 | Reason |
| --- | --- |
| `display` record and live | Recording and live view are set aside (D33). |
| `network` tunnel and list with `adb` port mapping | Set aside as built (D33). `network.tunnel` and `network.forward` are the target design's own operations and reach guest loopback ports. |
| `lifecycle` park, restore, park-abort, restore-abort, delete-parked | Cold storage of parked machines is not in the target design. `lifecycle.restore` now means restoring a snapshot. |
| `lifecycle` snapshot without arguments | Set aside as built (D33). `lifecycle.snapshot` and `restore` are defined and return `capability_unsupported` until a driver provides them. |
| `lifecycle` power-off, delete, abandon | They act on the machine resource, not inside a target, and are not operations in D15. |
| `display` screenshot | Not an operation in D15. One frame from `display.frames` gives the same image. |
| `input` rotate, location; `accessibility` raw; `apps` uninstall, open-url, permission, logs | Not operations in D15. No equivalent exists yet. |
| `apps` upload, inspect-install and artifact receipts | `files.upload` delivers the package. No equivalent to `inspect-install` exists yet. |
| `app` argument and the `absolute` and `container` path namespaces | Every target has one workspace root with relative paths. |
| Descriptor `kind`, `platform`, `isolation`, `state`, `ready` and `extensions` | The lease and node resources describe the target. One contract has no per-platform extensions. |
| Target strings (`machine:`, `lease:`) and host offers keyed by image | The lease route names the target, and the target advertises for itself. |
| Operation receipts with a caller UUID and stored result | Ordered mutation numbers on a channel, kept by the target. Lifecycle uses `Operation-Id` receipts. |
| Stream session views, generations and the relay | Each stream is a WebSocket on the lease route, authorized by the lease key. |
| Per-host, per-credential and per-owner session quotas | The daemon limits sockets per lease, per organisation and in total. |

### Decided for later changes

The owner decided on 14 December 2026 (D70, D71 in the
[architecture](../../../../docs/architecture.md#decision-log)):

| Gap | Decision |
| --- | --- |
| `apps` uninstall, open-url, permission, logs and inspect-install; `input` rotate and location; `accessibility` raw hierarchy | They return as contract operations when the mobile drivers are bound to the core, as their own reviewed change. Until then they do not exist. |
| `accessibility` nodes without bounds, states or actions, and `act` without a snapshot check | A version 2 of the accessibility contract adds them before the first accessibility adapter is written. No adapter is built against version 1. |
