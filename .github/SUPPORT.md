# Support

The [first release candidate](https://github.com/seventwo-studio/canaveral/releases/tag/v0.10.0-rc.1)
is available for testing. Support starts with the final 0.10.0 release
and covers the following configurations.

- A single-node install (the daemon and the CLI on one machine) on Linux
  x86-64 and on macOS on Apple silicon.
- Linux arm64 as its release notes say: supported when a trial run passed for
  that release, otherwise listed as builds, not trialled.
- Everything else, including clustering, joining machines, Canaveral OS,
  virtual machines, containers, the mesh and capabilities, is a preview with
  fixture evidence only. The [evidence](../docs/evidence.md) lists what each
  has been shown to do.
- State written by 0.10.0 or a later release is migrated forward by later
  releases.

The list lives in [`support.json`](../tools/release/support.json), which the
release candidate trials and the release notes both read.

| You want to | Do this |
| --- | --- |
| Report a security problem | Report it in private. See the [security policy](SECURITY.md). |
| Report a bug or propose a change | This repository takes no public issues. Open a pull request with the fix or a failing test, following the [contributing guide](CONTRIBUTING.md). |
| Understand how Canaveral works | Start with the [README](../README.md). The [last published design documents](https://github.com/seventwo-studio/canaveral/tree/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs) are in the repository's history. |
| Report behaviour that breaks the code of conduct | See the [code of conduct](CODE_OF_CONDUCT.md). |

Release 0.9 is no longer developed. Its source stays readable at the `v0.9.0`
tag.
