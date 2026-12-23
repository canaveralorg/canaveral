//! Compute: the daemon side of a permanent virtual machine. It turns a
//! committed domain VM spec into a host `canaveral_vm::VmSpec` through two
//! small ports, media and attachments, and drives a local VM driver for the
//! reconciler and for a supervised protected launch.
//!
//! Nothing in `serve` calls this module yet. Routing VM dispatch to Compute
//! and binding the real Storage and Network adapters belong to composition.

pub mod ios;
mod journal;
pub mod media;
#[cfg(any(target_os = "linux", test))]
pub mod microvm;
pub mod protected;
pub mod spec;
mod vm_driver;

/// In-memory port fakes for tests. CVRL-108 moves such items behind a
/// testing feature.
#[doc(hidden)]
pub mod fake;

pub use media::{MediaRefusal, ResolvedBoot, VmAttachments, VmMedia};
pub use vm_driver::VmWorkloadDriver;
