//! The keys of Cluster's protected-execution records.
//!
//! Only Cluster can build these keys: each newtype's field is private and its
//! constructor is visible inside `crate::cluster_records` only, so a handler of any
//! other owner cannot name a protected record, in this crate or another one.
//! The serde form is transparent, so the stored bytes, primary keys and
//! snapshot order are those of the inner value.
//!
//! Decoding a key from stored bytes is the persistence adapter's privilege:
//! it reads keys back through `canaveral_domain::persistence`, and the
//! boundary scanner forbids naming the record layout outside persistence.

use crate::apply::{OwnedKey, Owner};
use crate::{HostContact, LeaseLedger, Record, RecordKey, StorageResult, StoreError, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The key of an execution's lease ledger: its execution generation.
///
/// Another crate cannot build the key:
///
/// ```compile_fail
/// use canaveral_domain::persistence::{AdmissionId, RecordKey};
/// let key = RecordKey::LeaseAdmission(AdmissionId(uuid::Uuid::nil()));
/// ```
///
/// It can decode a stored key and read its value back:
///
/// ```
/// use canaveral_domain::persistence::RecordKey;
/// let json = r#"{"kind":"lease_admission","value":"00000000-0000-0000-0000-000000000001"}"#;
/// let key: RecordKey = serde_json::from_str(json).unwrap();
/// let RecordKey::LeaseAdmission(id) = &key else {
///     panic!("not an admission key");
/// };
/// assert_eq!(id.get(), uuid::Uuid::from_u128(1));
/// assert_eq!(serde_json::to_string(&key).unwrap(), json);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AdmissionId(Uuid);

/// The key that binds a permit to the execution it admitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PermitId(Version);

/// The key of a node's host contact: its node ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContactId(Uuid);

impl AdmissionId {
    pub(in crate::cluster_records) fn new(execution_generation: Uuid) -> Self {
        Self(execution_generation)
    }

    /// The execution generation.
    pub fn get(self) -> Uuid {
        self.0
    }
}

impl PermitId {
    pub(in crate::cluster_records) fn new(permit_id: Version) -> Self {
        Self(permit_id)
    }

    /// The permit ID.
    pub fn get(self) -> Version {
        self.0
    }
}

impl ContactId {
    pub(in crate::cluster_records) fn new(node_id: Uuid) -> Self {
        Self(node_id)
    }

    /// The node ID.
    pub fn get(self) -> Uuid {
        self.0
    }
}

impl OwnedKey for AdmissionId {
    const OWNER: Owner = Owner::Cluster;
    type Value = LeaseLedger;

    fn record_key(&self) -> RecordKey {
        RecordKey::LeaseAdmission(*self)
    }

    fn decode(record: Record) -> StorageResult<LeaseLedger> {
        match record {
            Record::LeaseLedger(ledger) => Ok(*ledger),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(value: LeaseLedger) -> Record {
        Record::LeaseLedger(Box::new(value))
    }
}

impl OwnedKey for PermitId {
    const OWNER: Owner = Owner::Cluster;
    /// The execution generation the permit admitted.
    type Value = Uuid;

    fn record_key(&self) -> RecordKey {
        RecordKey::LeasePermit(*self)
    }

    fn decode(record: Record) -> StorageResult<Uuid> {
        match record {
            Record::LeaseExecution(id) => Ok(id),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(value: Uuid) -> Record {
        Record::LeaseExecution(value)
    }
}

impl OwnedKey for ContactId {
    const OWNER: Owner = Owner::Cluster;
    type Value = HostContact;

    fn record_key(&self) -> RecordKey {
        RecordKey::HostContact(*self)
    }

    fn decode(record: Record) -> StorageResult<HostContact> {
        match record {
            Record::HostContact(contact) => Ok(contact),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(value: HostContact) -> Record {
        Record::HostContact(value)
    }
}

/// Test access to the sealed keys, for fixtures that read or corrupt rows.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    pub(crate) fn admission_key(execution_generation: Uuid) -> RecordKey {
        AdmissionId::new(execution_generation).record_key()
    }

    pub(crate) fn permit_key(permit_id: Version) -> RecordKey {
        PermitId::new(permit_id).record_key()
    }

    pub(crate) fn contact_key(node_id: Uuid) -> RecordKey {
        ContactId::new(node_id).record_key()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::OwnerView;
    use crate::store::MemoryTransaction;
    use crate::Cursor;

    #[test]
    fn owner_view_reads_staged_writes_over_the_reader() {
        let permit = PermitId::new(4);
        let committed = Uuid::from_u128(1);
        let tx = MemoryTransaction::from_rows([(permit.record_key(), PermitId::encode(committed))]);
        let view = OwnerView::reader(&tx);
        assert_eq!(view.get(&permit).unwrap(), Some(committed));
        assert!(view.contains(&permit).unwrap());
        assert_eq!(view.revision().unwrap(), Cursor(0));

        let staged_id = Uuid::from_u128(2);
        let mut staged = vec![(permit.record_key(), PermitId::encode(staged_id))];
        let view = OwnerView::new(&tx, &staged);
        assert_eq!(view.get(&permit).unwrap(), Some(staged_id));

        staged.push((permit.record_key(), Record::Pruned));
        let view = OwnerView::new(&tx, &staged);
        assert_eq!(view.get(&permit).unwrap(), None);
        assert!(!view.contains(&permit).unwrap());

        let missing = PermitId::new(5);
        assert_eq!(view.get(&missing).unwrap(), None);
        assert!(!view.contains(&missing).unwrap());
    }

    #[test]
    fn owner_view_refuses_a_record_of_another_type() {
        let admission = AdmissionId::new(Uuid::from_u128(3));
        let tx = MemoryTransaction::from_rows([(
            admission.record_key(),
            Record::LeaseExecution(Uuid::from_u128(3)),
        )]);
        assert_eq!(
            OwnerView::reader(&tx).get(&admission),
            Err(StoreError::Corrupt)
        );
        assert!(OwnerView::reader(&tx).contains(&admission).unwrap());
    }

    #[test]
    fn sealed_keys_keep_the_inner_encoding_and_order() {
        let low = Uuid::from_u128(1);
        let high = Uuid::from_u128(2);
        assert_eq!(
            serde_json::to_value(AdmissionId::new(low)).unwrap(),
            serde_json::to_value(low).unwrap()
        );
        assert_eq!(serde_json::to_value(PermitId::new(9)).unwrap(), 9);
        assert!(ContactId::new(low) < ContactId::new(high));
        assert!(
            RecordKey::LeasePermit(PermitId::new(1)) < RecordKey::LeasePermit(PermitId::new(2))
        );
        assert_eq!(AdmissionId::new(high).get(), high);
    }
}
