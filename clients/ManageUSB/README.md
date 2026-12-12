# Canaveral Manage

The iPhone and Mac app pairs directly with the Canaveral OS USB installer.
The SwiftUI view and protocol client also ship as a local Swift package.

## Build the app

From this directory, run `xcodegen generate` and open
`CanaveralManage.xcodeproj`. Choose your Apple Development team locally
and run the CanaveralManage scheme on iOS 17+ or macOS 14+. The app registers
the `canaveral` URL scheme and requests local network access. The generated
project and your signing settings stay outside version control.

On the same private network, scan the QR code with the iPhone camera or
enter the displayed address and pairing code in Manage. Use only a code
from the machine in front of you. Choose a disk, request installation and
check the model, capacity and serial on the target before confirming there.
See the [installer guide](../../docs/canaveral-usb.md) for what happens next.

The view accepts only private or link-local IPv4 addresses on port 9443.
The [ATS exceptions](https://developer.apple.com/documentation/bundleresources/information-property-list/nsapptransportsecurity/nsallowslocalnetworking)
cover only those four network ranges to allow manual server trust. They
also permit HTTP at the platform level. The client always constructs HTTPS
URLs, refuses redirects and pins the leaf before sending the bearer.
Keep pairing links out of logs, analytics and restoration state.
After a lost response the client polls status without resending
the install request. Only the local console can authorize the write.

For the headless tests, use Swift 6 or later and run `swift test`.

## Test against a QEMU installer

On the isolated Linux builder, run `tools/canaveral-os/usb/rehearse.sh --manage`
from the repository root. This starts a fresh USB installer at
`10.0.2.15:9443` and forwards the port to `127.0.0.1:9443` on the builder.
The VM has exactly one eligible disk with serial `CANAVERALTEST`.
The rehearsal cancels from the VM console after the
client requests installation.

Forward the builder's loopback port 9443 to the same loopback port on your
Mac. Copy the file at the path printed by the rehearsal over the private
VM connection to a temporary user-only file on the Mac. Never print its
contents. From this directory, run the test and remove the local file
afterwards.

```sh
MANAGE_USB_VM_PAIRING_FILE=/path/to/private/pairing \
  swift test --filter LiveInstallerTests
```

The test runs in debug builds and skips when the variable is unset.
It waits up to 30 seconds for the requested disk to reach the cancelled state.
