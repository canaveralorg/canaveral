# Build and validation tools

Use Node 24.11+ and the pinned Rust toolchain. From a source checkout, `npm ci`
runs `prepare`, which installs the independently locked coordination and dashboard
packages when missing and builds their JavaScript and assets. For CI with lifecycle
scripts disabled, run `npm ci --ignore-scripts`, `npm run setup`, then the required
build or test command. `npm run setup` always uses both subprojects' lockfiles.

`npm run build`, `npm run typecheck`, and `npm test` run coordination first,
dashboard second, and Rust last. `npm run check` also requires the dependency scan.
Cargo is limited to two jobs. These commands do not sign apps, start guests or
deploy services. Browser tests remain an explicit dashboard command.

`npm install -g .` builds a source checkout through `prepare` and installs the
`canaveral` CLI. `npm pack` includes the compiled CLI and SDK declarations, dashboard
assets and JSON contracts; an installed tarball needs no compiler or Rust toolchain.
The root SDK exports consumer-client, sdk, contracts, terminal-sdk, visual-sdk and
accessibility-sdk. The coordination package exposes the same subpaths. Build a
source checkout before importing either package.

- `node script/check_retention.mjs before.json after.json` compares saved metadata
  offline. Exit 0 means retained state matches, 1 means changed or unsafe, and 2
  means evidence was invalid or unreadable. It never changes the inputs.
- `npm run check:no-python` scans tracked and new files for forbidden extensions,
  interpreter entry points and embedded source. It intentionally fails while
  legacy reference sources remain in the checkout.
- `node script/package_model_runtime.mjs --inputs /absolute/prepared-engine --output /absolute/new-package --os linux --arch x86_64 --entrypoint bin/engine`
  assembles a complete, pinned model runtime package offline. It copies all regular
  single-linked assets, retains executable metadata and includes license files
  present in the input. Add `--base-url https://releases.example/engine/version/`
  to generate a downloadable package descriptor; otherwise the descriptor names
  the bundled output assets. It does not execute, download, install or publish
  an engine. Distribution maintainers must prepare a relocatable dependency
  closure, normalize upstream symlink layouts into regular assets, review license
  notices and include the descriptor in trusted Canaveral release configuration.
  An arbitrary existing runtime installation is not the user setup flow.
- `npm run test:remote-tls -- --url https://controller.example --token-file /private/operator.token --ca-file /private/ca.crt`
  is an optional operator-selected, read-only acceptance check. It verifies trusted
  TLS and authenticated inventory; it establishes no native runtime acceptance.
  The optional workflow input uses a public CA and the separately configured
  `CANAVERAL_ACCEPTANCE_TOKEN` Actions secret. No acceptance command deploys a service.

No release can be cut from `main` while [validation is suspended](../docs/core/testing.md#validation-is-suspended).
The 0.9 release procedure, its publisher and the deployment signature contract
are in the [0.9 tool guide](https://github.com/seventwo-studio/canaveral/blob/v0.9.0/script/README.md#release-procedure).

Container controllers bind a non-loopback interface and therefore require TLS.
Compose takes `CANAVERAL_TLS_DIRECTORY`, containing `server.crt`, `server.key`,
and `ca.crt`; the dashboard receives only the public CA. The server certificate
must cover the controller names clients actually use. Operator/enrollment
credentials remain a different volume. These inputs are examples requiring
operator provisioning, not deployment acceptance.

## Temporary dashboard audit exception

Approved by the project owner on 2026-11-17 for release v0.4.2, expiring at
**2026-11-24 00:00 UTC** (at most seven days).
`node script/check_dashboard_audit.mjs` still runs production and full npm audits.
It excepts only [GHSA-fc5q-39xc-vjpf](https://github.com/advisories/GHSA-fc5q-39xc-vjpf)
and its reviewed development-only chain: picomatch 4.0.7, fdir 6.5.0,
tinyglobby 0.2.17, Vite 7.3.7 and Vitest 4.1.12. This is risk acceptance, not a fix;
source-checkout builds and CI still execute the affected tools. Dashboard runtime
artifacts contain static output rather than these development dependencies.

The exception pins the entire dashboard lockfile SHA-256, installed versions,
lockfile development-only flags, node paths and advisory propagation edges. All
production advisories, unrelated advisories (including new ones on these packages),
audit failures, unknown reports, changed dependency evidence and expired use fail
closed. CI prints an explicit warning when the exception is used. No generic
package or development-dependency suppression is authorized.

When an official patched release is available, update and re-audit the tooling,
remove the exception and restore the direct full audit in CI. Do not refresh the
lock fingerprint or extend the expiry without a new review and owner approval.
The gate tests run with the existing `npm run test:tools` command.
