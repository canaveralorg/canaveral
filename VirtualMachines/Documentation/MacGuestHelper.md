# macOS guest helpers

Two apps run inside a macOS guest and share their services from
`CanaveralVMCore` and `CanaveralGuestDesktop`:

| App | Credential | Listener |
| --- | --- | --- |
| `CanaveralGuest` (manual) | A bearer credential kept in the guest's login Keychain | Loopback HTTP on 127.0.0.1:8767 |
| `CanaveralAssignedGuest` | Per-launch credential and TLS key read from launch media | TLS 1.3 on the guest's private address, port 8767 |

Both refuse to run outside a virtual guest and hold one exclusive service lock
on their state directory for the life of the process. The assigned app never
reads the manual app's Keychain credential and never falls back to it.

Nothing in the new core issues launch media or calls these helpers yet. Release
0.9 did; its host side is at tag `v0.9.0` under `coordination/src/guest` and
`coordination/src/providers`. No record shows either helper accepted in a real
macOS guest. The sections below state what the Swift code does and what its
fixture tests cover.

## Launch media

The assigned helper looks for exactly one mounted read-only `cd9660` volume
labelled `CANAVERAL_BOOT` that contains only `assignment.json`. Reads are bounded
to 4096 bytes and refuse symbolic links, extra files, duplicate JSON keys and any
substitution during the read. The content is exactly:

```json
{"version":2,
 "assignment":{"version":1,"machineId":"…","leaseId":"…","fingerprint":"…","launchId":"…"},
 "credential":"…",
 "tls":{"pkcs12":"<canonical unpadded base64url>"}}
```

Version 1 media is refused. UUIDs are lowercase and canonical, and `fingerprint`
is 64 lowercase hexadecimal digits. A desktop without a lease carries its machine
ID as `leaseId`; release 0.9 accepted that only for an unleased desktop
machine.

In release 0.9, at tag `v0.9.0`, the host's `LaunchMediaPin` (version 2)
recorded the ISO's path, owner, mode 0400, single link, size, SHA-256, device
and inode with the assignment, and the runner checked the pin around attachment and
attached the media as a read-only virtio disk after the system disk. The Apple
VM driver does not attach launch media yet. Those checks detected ordinary
substitution, not a same-user swap restored between two checks.

The media stays readable to other processes in the guest, so it must hold only
that launch's secrets.

A startup marker makes each launch single use. After a helper restart or a guest
reboot the same media is refused, so the host must issue a new launch.

## TLS listener

`GuestTLSIdentity` imports the PKCS12 into memory. It requires a P-256 key that
matches the leaf, the single DNS name `<launch UUID>.canaveral.invalid`,
`CA:false`, digital signature and server authentication usage, and trust in
that leaf alone. A guest clock outside the certificate's validity refuses TLS.
There is no renewal.

The helper waits up to 20 seconds for exactly one active non-loopback interface
with the MAC address derived from the machine ID and exactly one RFC 1918 IPv4
address. It consumes the startup marker and binds only that address.

| `BoundTLSServer` limit | Value |
| --- | --- |
| Connections, total / not yet authenticated | 32 / 8 |
| Handshake and request head, each | 5 seconds |
| Request body / handler / response write | 15 / 30 / 15 seconds |
| Request head, and all bytes read before authentication | 4 KiB |
| Request body | 1,000,000 bytes |

Closing a socket cancels its task. It does not prove that a native operation
stopped.

## Identity challenge

An assigned helper accepts only `Canaveral-Binding-v2`; plain bearer
authentication is refused. The manual helper accepts only its bearer credential.

A client sends `GET /v1/identity` with a fresh 32-byte nonce:

```text
Authorization: Canaveral-Binding-v2 <nonce>.<identity-request MAC>
```

The response holds `version`, `machineId`, `leaseId`, `fingerprint`, `launchId`,
`incarnation`, `nonce` and `proof`. The helper creates a new incarnation UUID
each time it starts. Every other request sends
`Authorization: Canaveral-Binding-v2 <request MAC>`, which is bound to that
incarnation.

MACs are HMAC-SHA256 keyed by the credential's UTF-8 bytes. Nonces and MACs are
canonical unpadded base64url of 32 bytes. The message is UTF-8 lines, each ending
in LF:

```text
Canaveral-Binding-v2
<purpose>
1
<machineId>
<leaseId>
<fingerprint>
<launchId>
```

`identity-request` appends the nonce, `identity-response` appends the nonce and
the incarnation, and `request` appends the incarnation.
`Tests/CanaveralVMCoreTests/Fixtures/guest-binding-v2.json` pins the exact bytes;
`guest-binding-v1.json` is kept to test that the old form is refused.

The proof shows that a holder of the credential answered this challenge. It does
not prove where the endpoint runs, and the request MAC covers neither method,
path nor body. A client therefore still pins the launch certificate.

## Files

Requests use `POST /v1/files/<operation>` with exact JSON fields. Unknown fields
and queries are refused. Paths are absolute guest paths under the app's own
filesystem permissions.

| Operation | Fields | Result |
| --- | --- | --- |
| `list` | `path` | Sorted entries, with explicit truncation after 2,000 |
| `upload/begin` | `id`, `path`, `size` | A receiving state bound to this request |
| `upload/chunk` | `id`, `offset`, base64 `data` | Next byte offset |
| `upload/finish` | `id`, `bytes`, `sha256` | First verification step, or completed publication |
| `upload/verify` | `id` | Next verification step, or completed publication |
| `download/begin` | `id`, `path` | Pinned regular file and its size |
| `download/check` | `id` | Source identity check without reading bytes |
| `download/chunk` | `id`, `offset` | Next chunk and offset |
| `download/finish`, `download/verify` | `id` | Second-pass verification, then byte count and digest |
| `status` | `id` | Journal state, size and any known digest |
| `abort` | `id` | Confirmed cleanup where ownership is known, or a refusal |

A chunk holds at most 512 KiB. Total file size has no limit of its own.
Directories open through pinned descriptors without following links, and a
download refuses a source that changed identity or metadata.

An upload writes a private staging file beside the destination, checks length and
digest, reads the staged bytes again, then synchronizes a `publishing` receipt,
renames, synchronizes the directory and records `committed`. Only that result
reports `durable: true`. Repeating a completed finish returns its receipt without
a second rename. A publication with a lost response or a failed synchronization
is not repeated automatically.

A restarted helper never resumes a transfer. `abort` removes only the staging
file that its receipt identifies and never a published destination. Another
process under the same guest account can still race these operations.

## Shells

| `POST /v1/shell/` | Fields |
| --- | --- |
| `open` | `session`, `cols`, `rows` |
| `read` | `session`, `offset` |
| `write` | `session`, `text` |
| `resize` | `session`, `cols`, `rows` |
| `close` | `session` |

Each session is an interactive `/bin/zsh` with its own POSIX session and
controlling terminal, and a fixed environment instead of the helper's own.
Dimensions are 1 through 500. A control body is at most 16 KiB.

Output drains into a 64 KiB ring for each session. A slow reader gets explicit
truncation and the new offset; lost bytes are gone. A successful write means that
the PTY accepted the bytes, not that a command ran. Input is never replayed.

A `starting` receipt is synchronized before the process starts. Opening a live
session again returns it, and changed original dimensions conflict. A closed or
interrupted session never reopens under its UUID, and a restarted helper never
signals a PID from disk.

Close signals the foreground job through the PTY and the leader's process group
while the leader is an unreaped child, so a reused process ID is never signalled.
On Darwin a group with only zombies can answer `EPERM`; the helper accepts that
only after it has seen the child exit and no live member remain. Close is
acknowledged after the child is reaped, the PTY is closed and the receipt is
synchronized. Quitting the app waits for this, and an unconfirmed result keeps
the app running.

This cleans up a terminal, not the guest. Jobs in other groups or sessions end
only when the VM stops.

## Display and held input

| Route | Request | Response |
| --- | --- | --- |
| `GET /v1/display/frame` | No body | `frame` (PNG), `displayID`, logical `bounds` |
| `POST /v1/display/take` | `streamId` | `streamId`, `sequence`, `state: owned` |
| `POST /v1/display/input` | `streamId`, `sequence`, `frameId`, `event` | `posted: true` |
| `POST /v1/display/action` | A semantic action in the owning stream | A pending, then completed, receipt |
| `POST /v1/display/release` | `streamId` | `released: true` after reset and synchronized closure |

An event is `key` (`keysym`, `down`), `pointer` (captured pixel `x`, `y` and
`buttons`) or `text`. Frames are at most 4096 pixels on each side, and input
must name a frame captured less than 15 seconds ago on the suspend-aware clock.
Changed display geometry, clock rollback or an intervening control change refuses
dispatch.

One stream owns held input, and a person in control or an uncertain native state
cannot be overridden. Sequences start at one. Replaying the last acknowledged
sequence returns that acknowledgement without posting again; older, changed or
skipped sequences are refused.

Keys resolve once, on key-down, so a layout change does not strand a held key.
Modifier sides and mouse buttons are tracked separately. Before each post the
helper saves the union of the old and the next possible held state. If posting or
saving fails, input stays blocked until an explicit reset, which posts releases
only. Recovered state never replays a press.

Posting checks the guest guard and the Accessibility permission without
prompting. Caps Lock is refused. Input methods, dead keys, every keyboard layout
and coordinate scaling are not validated.

## Accessibility

`GET /v1/accessibility` returns a `canaveral-accessibility-v1` snapshot: a flat
ordered list of nodes with parents, native roles, states, bounds in screen points
and properties. Capture stops at 2,000 nodes, depth 30, three seconds or 6 MiB and
reports truncation and unreadable nodes. Secure fields and their descendants are
redacted. Reading never takes control of input.

`POST /v1/accessibility/action` names a snapshot, a node and an action that the
node advertises; `click` maps to `AXPress`. A snapshot lasts 15 seconds. Before
acting, the helper captures again and requires the same native element,
attributes, geometry and ancestors. Any attempt retires the snapshot, even when
its outcome is uncertain.

Accessibility and desktop actions bind each request UUID to a fingerprint of the
request. The pending record is synchronized before dispatch. A completed replay
returns its receipt, and an uncertain one is never repeated.

## What is not verified

The Swift tests use fake devices, temporary files, disposable child processes
and socket fixtures. They do not cover a booted guest, privacy permissions, ISO
automount, Local Network permission, real display and input, or the assigned TLS
identity and listener end to end. The gaps are tracked with the driver in
[Apple VM driver](../../docs/core/apple-vms.md#fixture-evidence-only), and the
image to run the assigned helper in is described in
[macOS desktop image](MacGuestImage.md).
