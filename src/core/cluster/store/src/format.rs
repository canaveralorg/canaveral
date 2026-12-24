//! Coupled persistent and replication formats.
//!
//! Schema 59 gates service volume destinations. An earlier reader would lose
//! the path on a typed create and reject it on a raw edit. Keep the store,
//! snapshot and peer gates together so the replicas cannot disagree.
//!
//! From schema 58 on, a command's log entry names the project rule it was
//! proposed under. An entry without one is from before and keeps the earlier
//! rule: it may have been answered while its rows were still unflushed. The
//! entry alone decides, so voters that applied different prefixes before the
//! upgrade still agree. Older entries are read as they are, so the log keeps
//! its format number.
pub(crate) const SCHEMA_VERSION: u32 = 59;
pub(crate) const RAFT_FORMAT: u32 = 47;
pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP47";
pub(crate) const FRAME_MAGIC: &[u8; 4] = b"CNVV";
pub(crate) const ALPN: &[u8] = b"canaveral-store/35";
/// The same protocol, offered by a peer that supports protected VM dispatch.
pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/35-vm-dispatch";

#[cfg(test)]
pub(crate) mod before_volume_destinations {
    pub(crate) const SCHEMA_VERSION: u32 = 58;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP46";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/34";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/34-vm-dispatch";
}

/// The newest formats of binaries that predate the project owner rule. Each
/// accepts only its exact snapshot marker and ALPN and refuses any newer
/// schema.
#[cfg(test)]
pub(crate) mod before_gate {
    pub(crate) const SCHEMA_VERSION: u32 = 57;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP45";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/33";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/33-vm-dispatch";
}
