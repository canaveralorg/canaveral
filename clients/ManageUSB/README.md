# Manage USB

`ManageUSB` is a standalone Swift package for a future Canaveral app on
iOS 17+ or macOS 14+. It talks directly to the booted USB installer.

1. Add this directory as a local Swift package in the host app and link the
   `ManageUSB` library. Import ManageUSB and SwiftUI in the host app, then
   present `ManageInstallationView` in a navigation container.
2. Register the `canaveral` URL scheme in the host app’s URL Types. Keep the
   view in the active scene’s hierarchy so it can receive
   `canaveral://usb/192.168.1.20:9443#CODE` through SwiftUI’s `onOpenURL`.
   Users can also paste the link or enter the address and code from the
   target console.
3. Give the app local network access. Set `NSLocalNetworkUsageDescription`
   to explain that the app connects to a USB installer on the local network.
   Enable `NSAllowsLocalNetworking` in the host’s ATS configuration for the
   literal IP connection, and enable outgoing network connections if the Mac
   app is sandboxed.

```swift
NavigationStack {
    ManageInstallationView()
}
```

The view requires a private IPv4 address on port 9443 and uses the pairing
code to pin the TLS leaf before sending the bearer. Keep pairing links out
of app analytics and restoration state. After the user chooses a disk, the
view sends one install request. The target console authorizes the erase and
installation. If the connection drops, the view continues checking status
and directs the user to the console.

Run the headless parsing and state tests on a Mac with Swift 6 or later from
this directory.

```sh
(
  scratch=$(mktemp -d /private/tmp/manage-usb.XXXXXX) || exit 1
  trap 'rm -rf -- "$scratch"' EXIT
  swift test --scratch-path "$scratch"
)
```
