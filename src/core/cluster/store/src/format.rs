//! Coupled persistent and replication formats.
//!
//! Schema 57, `CNVSNP45` and `canaveral-store/33` are the first formats
//! that carry managed database declarations and bindings. Earlier binaries
//! refuse them before they read replicated commands, records or receipts.
pub(crate) const SCHEMA_VERSION: u32 = 57;
pub(crate) const RAFT_FORMAT: u32 = 47;
pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP45";
pub(crate) const FRAME_MAGIC: &[u8; 4] = b"CNVV";
pub(crate) const ALPN: &[u8] = b"canaveral-store/33";
/// The same protocol, offered by a peer that supports protected VM dispatch.
pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/33-vm-dispatch";

/// The newest formats of binaries that predate the old-reader gate. Each
/// accepts only its exact snapshot marker and ALPN and refuses any newer
/// schema.
#[cfg(test)]
pub(crate) mod before_gate {
    pub(crate) const SCHEMA_VERSION: u32 = 56;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP44";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/32";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/32-vm-dispatch";
}
