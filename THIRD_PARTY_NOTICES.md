# Third-party notices

Canaveral Console has [its own notices](src/apps/console/THIRD_PARTY_NOTICES.md).

## Container runtime fixtures

The container fixtures and the lab download Linux executables from the upstream releases of
[containerd](https://github.com/containerd/containerd/blob/v2.4.2/LICENSE)
and [runc](https://github.com/opencontainers/runc/blob/v1.5.3/LICENSE).
Both projects are licensed under the Apache License, Version 2.0. See the
[containerd notices](https://github.com/containerd/containerd/blob/v2.4.2/NOTICE)
and [runc notices](https://github.com/opencontainers/runc/blob/v1.5.3/NOTICE).

## Rust standard library in canaverald and canaveral

Both binaries also contain the Rust standard library, which `cargo metadata`
does not list. Each release archive has a `RUST_STD_NOTICES.html` with its
licences and those of the packages it includes. It is the
`share/doc/rust/COPYRIGHT-library.html` that the Rust toolchain pinned in
`rust-toolchain.toml` installs, and packaging fails when the installed
toolchain is another version or lacks that file. The bill of materials of each
archive lists the library as `rust-std` with the digest of that file.

## Rust packages in canaverald and canaveral

Each release archive has a `THIRD_PARTY_LICENSES.txt` with the licence and
source of every Rust package linked into its binaries. The release tooling
generates it from the dependency versions in `Cargo.lock`. Packages that need
more than the licence file they were published with are listed here.

### [gotatun 0.10.3]

The macOS build of `canaverald` contains
[GotaTun](https://github.com/mullvad/gotatun), unmodified, under the
[Mozilla Public License 2.0](https://mozilla.org/MPL/2.0/). Its source code is
available from [crates.io](https://crates.io/crates/gotatun/0.10.3) and from
[commit c541472b](https://github.com/mullvad/gotatun/tree/c541472b40ec489ba7bdfd048512e89e556c7a3c).

Copyright (c) Mullvad VPN AB. All rights reserved.

GotaTun includes earlier work under these terms:

> Copyright (c) 2019 Cloudflare, Inc. All rights reserved.
>
> Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:
>
>     1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.
>     2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.
>     3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.
>
> THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
