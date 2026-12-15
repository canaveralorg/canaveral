use crate::ErrorCode;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(pub u64);

/// Transport, transaction or pre-append admission failure. When status is
/// uncertain, retry the same operation ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreError {
    Unavailable,
    Corrupt,
    /// Rejected before append because a loss prefix is holding log space.
    LossRetentionFull,
}

pub type StorageResult<T> = Result<T, StoreError>;
pub type ReadResult<T> = StorageResult<Result<T, ErrorCode>>;
