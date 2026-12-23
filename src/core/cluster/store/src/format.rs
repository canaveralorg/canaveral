//! Coupled persistent and replication formats.
//!
//! Schema 58, `CNVSNP46` and `canaveral-store/34` are the first formats under
//! which only a project owner may build (CVRL-308). Apply decides that rule, so
//! a node on the earlier rule would accept commands this one refuses. The
//! formats change together, so earlier binaries refuse the store, its
//! snapshots and its peers instead of diverging from them.
//!
//! From schema 58 on, a command's log entry names the project rule it was
//! proposed under. An entry without one is from before and keeps the earlier
//! rule: it may have been answered while its rows were still unflushed. The
//! entry alone decides, so voters that applied different prefixes before the
//! upgrade still agree. Older entries are read as they are, so the log keeps
//! its format number.
pub(crate) const SCHEMA_VERSION: u32 = 58;
pub(crate) const RAFT_FORMAT: u32 = 47;
pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP46";
pub(crate) const FRAME_MAGIC: &[u8; 4] = b"CNVV";
pub(crate) const ALPN: &[u8] = b"canaveral-store/34";
/// The same protocol, offered by a peer that supports protected VM dispatch.
pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/34-vm-dispatch";

/// The newest formats of binaries that predate the old-reader gate. Each
/// accepts only its exact snapshot marker and ALPN and refuses any newer
/// schema.
#[cfg(test)]
pub(crate) mod before_gate {
    pub(crate) const SCHEMA_VERSION: u32 = 57;
    pub(crate) const SNAPSHOT_FORMAT: &str = "CNVSNP45";
    pub(crate) const ALPN: &[u8] = b"canaveral-store/33";
    pub(crate) const VM_DISPATCH_ALPN: &[u8] = b"canaveral-store/33-vm-dispatch";
}
