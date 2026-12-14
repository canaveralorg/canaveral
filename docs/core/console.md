# Canaveral Console

Canaveral Console is the native desktop application for Canaveral, written in
Rust with GPUI ([D73](../architecture.md#decision-log)). It lives in
`apps/console`, and its package and binary are called `canaveral-console`.

**It does not connect to anything yet.** Today it is one window with the
navigation, the history and the theme. Every screen except the connection screen
says only that it is not built. There is no release, bundle or installer, and the
application has not been accepted in a real window on any platform.

## Rules

- **Only the Rust SDK reaches the API.** The Console contains no HTTP client and
  no wire types of its own. The SDK is added with the first change that needs it.
- **It is its own workspace**, with its own `Cargo.lock` and
  `rust-toolchain.toml`. GPUI 0.3 needs Rust 1.100, because `gpui-macros` 0.3.0
  uses `trim_prefix`, which 1.99.1 does not have as a stable function. The core
  stays on 1.99.1, and its lockfile does not carry a user interface library.
- **GPUI Kit stays behind `src/kit/`.** Only that module names its components, so
  an upgrade or a replacement is one module's work. The Kit pins GPUI exactly, so
  the two are upgraded together. Keep its default backend, the official GPUI. The
  optional `gpui-fast` is a fork.
- **`src/model/` does not use GPUI.** Screens, history, formatting, colours and
  text are plain Rust with plain unit tests.
- **No code from Zed's own crates.** GPUI is Apache-2.0, but `ui`, `terminal` and
  most other crates of the Zed editor are GPL-3.0. Do not copy from them or
  depend on them.
- **Every control has a role and a name, and works from the keyboard.** Text that
  a screen reader should read goes through `src/kit/`: GPUI leaves a plain string
  out of the accessibility tree.
- **No invented data.** A screen that has nothing to show says so.

`tests/boundaries.rs` checks the two module rules.

## Layout

| Path | Contains |
| --- | --- |
| `src/main.rs` | Starts the application |
| `src/lib.rs` | The window and its options |
| `src/shell.rs` | Navigation, history, keys, menu and the current screen |
| `src/model/` | Routes, history, session, palette and every string |
| `src/kit/` | The controls and the theme, on GPUI Kit |
| `tests/` | Tests of the whole window, without a display |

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
| `Mod`+`Q` | Quit |

## Build, run and test

Run these in `apps/console`. `rustup` installs the pinned toolchain the first
time.

```sh
cargo run                                          # opens a window
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked                                # opens no window
cargo deny check
```

The tests run GPUI without a display. They click, press keys and read the
accessibility tree, but they do not show what the window looks like or what a
screen reader says.

The licence policy is `apps/console/deny.toml`. It repeats the root policy and
names each exception. [The notices](../../apps/console/NOTICES.md) list what the
application must ship beyond the generated licence list.

The [`console` job](testing.md#full-validation-jobs) runs all of these on macOS
except `cargo run` and `cargo deny check`.

## Plan

Each step is one change, in this order.

- [x] Workspace, window and tests
- [x] Theme, shell and navigation
- [ ] Tokio bridge, a fake client and error text
- [ ] Profiles, sign-in, setup and sign-out
- [ ] Live-data entity and the account screen
- [ ] Mutation and one-time credential dialogs, profile edit and invitations
- [ ] Installation, organisations and diagnostics
- [ ] Organisation members, invitations and audit
- [ ] Project, grants and keys
- [ ] Nodes, capacity and configuration
- [ ] Node defaults, control set, join tokens and placement
- [ ] Virtual machines
- [ ] Queue and routes. This reaches parity with the deleted web client.
- [ ] macOS bundle, signing and notarisation
- [ ] Linux package and desktop entry

Later:

- [ ] Logs
- [ ] Terminal, with `alacritty_terminal` and our own element
- [ ] Live screen: verified PNG frames drawn with `paint_image`, which drops the
  previous image each time
- [ ] The block editor, as a separate project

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
- The Apple driver does not advertise the display capability.
- The daemon does not yet start permanent virtual machines or admit queued
  requests.

### Open, for the owner

- **Another submitter's lease.** Who may view the screen or terminal of a machine
  that someone else leased? The API lets only the submitter claim a lease key,
  and only once.
- **A browser version.** GPUI can compile to WebAssembly, but without
  accessibility, credential storage or WebSockets, and at about 9 MB compressed.
  The recommendation is no for now. See the
  [open decision](../architecture.md#open-decisions).
