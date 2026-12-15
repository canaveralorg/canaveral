# canaveral-mobile-native

The native helper for mobile devices. Its lease supervisor is a small process
per device that outlives the daemon and stops the device at its deadline; it
shares only records on disk and one request line with `canaveral-mobile`. The
same binary also offers descriptor-confined file and owned PTY modes over
bounded JSON-lines stdio.

See the [mobile drivers](../../docs/core/mobile-drivers.md) document.
