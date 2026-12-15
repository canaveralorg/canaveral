# canaveral-boot-bundle

Assembles Linux boot bundles from operator-built inputs: a kernel, a
read-only root filesystem with the guest agent, an initrd with the bootstrap
and a manifest that pins them. It also builds `canaveral-bootstrap`, the PID 1
that mounts the root and hands over to the agent. It is bounded local
authoring, not a distro builder.

See the [Linux boot bundle](../../docs/linux-boot-bundle.md) contract.
