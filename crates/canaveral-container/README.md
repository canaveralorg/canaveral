# canaveral-container

The container replica runtime: one owned, journaled replica of Linux
containers that are created, started, stopped and replaced together on one
node. A trusted reconciler drives it, and the containerd adapter and the
portable fixtures share the same lifecycle controller.

See the [container replica runtime](../../docs/core/containers.md) contract.
