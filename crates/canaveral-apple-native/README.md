# canaveral-apple-native

The Apple ownership helper, built as `apple-native-helper`. It removes an
instance directory only while its recorded identity and ownership receipt
still match, working relative to open descriptors, and fences legacy runner
processes. It starts no VM, and the Apple driver does not use it yet.

See the [ownership helper](../../docs/core/apple-vms.md#ownership-helper)
section of the Apple VMs document.
