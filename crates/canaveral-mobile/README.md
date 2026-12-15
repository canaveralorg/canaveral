# canaveral-mobile

The lease logic for Android emulators and iOS simulators, ported from the
release 0.9 providers. It decides what to create, launch, fence and remove;
the lease supervisor in `canaveral-mobile-native` enforces the deadline. No
real lease has run through it yet, and the daemon does not call it.

See the [mobile drivers](../../docs/core/mobile-drivers.md) document for the
rules and what is proven.
