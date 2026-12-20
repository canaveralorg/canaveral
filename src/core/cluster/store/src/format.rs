//! Coupled persistent and replication formats.
//!
//! Schema 56, `CNVSNP44` and `canaveral-store/32` are the first formats that
//! may carry a noninitial installation epoch or replicated maintenance
//! activations. They change together so that every earlier binary refuses
//! such a store, snapshot or peer before it reads any state, instead of
//! ignoring the epoch record or silently dropping activations.
pub(crate) const SCHEMA_VERSION: u32 = 56;
pub(crate) const RAFT_FORMAT: u32 = 47;
pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP44";
pub(crate) const FRAME_MAGIC: &[u8; 4] = b"CNVV";
pub(crate) const ALPN: &[u8] = b"canaveral-store/32";
/// The same protocol, offered by a peer that supports protected VM dispatch.
pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/32-vm-dispatch";

/// The newest formats of binaries that predate the old-reader gate. Each
/// accepts only its exact snapshot marker and ALPN and refuses any newer
/// schema.
#[cfg(test)]
pub(crate) mod before_gate {
    pub(crate) const SCHEMA_VERSION: u32 = 55;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP43";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/31";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/31-vm-dispatch";
}
