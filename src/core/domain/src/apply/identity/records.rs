//! Identity's typed view of its own record families: grants, passwords,
//! memberships, access revisions, sessions, setup credentials, project-key
//! bindings and lease credentials.
//!
//! Identity reads these records through [`OwnerView`] and stages them through
//! [`Plan::stage`] only. Each key below is built inside Identity, so no other
//! owner can name one of these records through a typed key; other owners use
//! `authorize`, `Grant`, `project_membership` and Identity's queries.
//!
//! Identity's subjects (accounts, organisations, members, projects, project
//! keys and setup credentials) are still read and written as subjects.

use super::lease_key::LeaseCredential;
use super::*;
use crate::apply::scope::{OwnedKey, Owner, OwnerView, Staged};

/// A grant row: the subject it points at, or the tombstone left when the
/// grant was withdrawn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) enum GrantRow {
    Grant(Object),
    Tombstone,
}

/// A session row and whether it was signed out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::apply) struct SessionRow {
    pub session: Session,
    pub revoked: bool,
}

/// The installation's bootstrap setup: pending until it is redeemed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) enum BootstrapRow {
    Pending(Verifier),
    Redeemed,
}

/// The values Identity's records hold, each with its one stored encoding.
trait IdentityValue: Sized {
    fn decode(record: Record) -> StorageResult<Self>;
    fn encode(self) -> Record;
}

impl IdentityValue for GrantRow {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::Grant(object) => Ok(Self::Grant(object)),
            Record::Tombstone => Ok(Self::Tombstone),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        match self {
            Self::Grant(object) => Record::Grant(object),
            Self::Tombstone => Record::Tombstone,
        }
    }
}

impl IdentityValue for PasswordHash {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::Password(value) => Ok(value),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::Password(self)
    }
}

impl IdentityValue for Vec<Object> {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::Memberships(value) => Ok(value),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::Memberships(self)
    }
}

impl IdentityValue for Cursor {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::AccessRevision(value) => Ok(value),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::AccessRevision(self)
    }
}

impl IdentityValue for SessionRow {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::Session { session, revoked } => Ok(Self { session, revoked }),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::Session {
            session: self.session,
            revoked: self.revoked,
        }
    }
}

/// The session ID index holds a marker only.
impl IdentityValue for () {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::Tombstone => Ok(()),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::Tombstone
    }
}

impl IdentityValue for BootstrapRow {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::PendingSetup(verifier) => Ok(Self::Pending(verifier)),
            Record::Tombstone => Ok(Self::Redeemed),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        match self {
            Self::Pending(verifier) => Record::PendingSetup(verifier),
            Self::Redeemed => Record::Tombstone,
        }
    }
}

impl IdentityValue for SetupRecord {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::Setup(value) => Ok(value),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::Setup(self)
    }
}

/// A member's pending setup names the setup verifier.
impl IdentityValue for Verifier {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::PendingSetup(value) => Ok(value),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::PendingSetup(self)
    }
}

impl IdentityValue for LeaseCredential {
    fn decode(record: Record) -> StorageResult<Self> {
        match record {
            Record::LeaseCredential(value) => Ok(value),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(self) -> Record {
        Record::LeaseCredential(self)
    }
}

/// Declares a sealed Identity key over one [`RecordKey`] variant.
macro_rules! identity_key {
    ($(#[$doc:meta])* $name:ident($($field:ident: $inner:ty),*) => $variant:ident, $value:ty) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(in crate::apply) struct $name { $($field: $inner),* }

        impl $name {
            pub(in crate::apply::identity) fn new($($field: $inner),*) -> Self {
                Self { $($field),* }
            }
        }

        impl OwnedKey for $name {
            const OWNER: Owner = Owner::Identity;
            type Value = $value;

            fn record_key(&self) -> RecordKey {
                RecordKey::$variant($(self.$field),*)
            }

            fn decode(record: Record) -> StorageResult<Self::Value> {
                <$value as IdentityValue>::decode(record)
            }

            fn encode(value: Self::Value) -> Record {
                <$value as IdentityValue>::encode(value)
            }
        }
    };
}

/// Declares a sealed Identity key over a variant without fields.
macro_rules! identity_unit_key {
    ($(#[$doc:meta])* $name:ident => $variant:ident, $value:ty) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(in crate::apply) struct $name;

        impl OwnedKey for $name {
            const OWNER: Owner = Owner::Identity;
            type Value = $value;

            fn record_key(&self) -> RecordKey {
                RecordKey::$variant
            }

            fn decode(record: Record) -> StorageResult<Self::Value> {
                <$value as IdentityValue>::decode(record)
            }

            fn encode(value: Self::Value) -> Record {
                <$value as IdentityValue>::encode(value)
            }
        }
    };
}

identity_key!(
    /// An account's membership of an organisation.
    OrganisationGrantKey(organisation_id: Uuid, account: Uuid) => OrganisationGrant, GrantRow
);
identity_key!(
    /// An organisation member's grant on a project.
    ProjectGrantKey(project: ProjectScope, member: Uuid) => ProjectGrant, GrantRow
);
identity_key!(
    /// The project key a verifier is bound to.
    ProjectKeyKey(verifier: Verifier) => ProjectKey, GrantRow
);
identity_key!(
    /// An account's password hash.
    PasswordKey(account: Uuid) => Password, PasswordHash
);
identity_key!(
    /// The organisation member objects an account holds.
    MembershipsKey(account: Uuid) => AccountMemberships, Vec<Object>
);
identity_key!(
    /// When an account's membership of an organisation last changed.
    MembershipRevisionKey(organisation_id: Uuid, account: Uuid) => MembershipRevision, Cursor
);
identity_key!(
    /// When an account's watch of an organisation was last invalidated.
    OrganisationWatchRevisionKey(organisation_id: Uuid, account: Uuid)
        => OrganisationWatchRevision, Cursor
);
identity_key!(
    /// When an account's watch of a project was last invalidated.
    ProjectWatchRevisionKey(account: Uuid, project: ProjectScope) => ProjectWatchRevision, Cursor
);
identity_key!(
    /// When an organisation's access last changed.
    OrganisationRevisionKey(organisation_id: Uuid) => OrganisationRevision, Cursor
);
identity_key!(
    /// A session, by its verifier.
    SessionKey(verifier: Verifier) => Session, SessionRow
);
identity_key!(
    /// The index that keeps a session ID unique per account.
    SessionIdKey(account: Uuid, session: Uuid) => SessionId, ()
);
identity_unit_key!(
    /// The installation's bootstrap setup.
    BootstrapSetupKey => BootstrapSetup, BootstrapRow
);
identity_key!(
    /// A setup credential, by its verifier.
    SetupKey(verifier: Verifier) => Setup, SetupRecord
);
identity_key!(
    /// The setup an organisation member waits on.
    PendingSetupKey(member: Object) => PendingSetup, Verifier
);
identity_key!(
    /// The credential a lease key is issued from, by request object.
    LeaseCredentialKey(object: Object) => LeaseCredential, LeaseCredential
);

/// Reads one of Identity's records as committed in `reader`.
pub(in crate::apply::identity) fn get<K: OwnedKey>(
    reader: &impl Reader,
    key: K,
) -> StorageResult<Option<K::Value>> {
    OwnerView::reader(reader).get(&key)
}

/// Whether any row is held under one of Identity's keys in `reader`.
pub(in crate::apply::identity) fn contains<K: OwnedKey>(
    reader: &impl Reader,
    key: K,
) -> StorageResult<bool> {
    OwnerView::reader(reader).contains(&key)
}

/// Stages a write of one of Identity's records.
pub(in crate::apply::identity) fn stage<K: OwnedKey>(plan: &mut Plan, key: K, value: K::Value) {
    plan.stage(Staged::new(key, value));
}

/// Stages the removal of one of Identity's records.
pub(in crate::apply::identity) fn stage_prune<K: OwnedKey>(plan: &mut Plan, key: K) {
    let key = key.record_key();
    #[cfg(any(test, feature = "testing"))]
    plan.ported.push(key.clone());
    plan.put(key, Record::Pruned);
}

/// Removes one of Identity's records from `tx` directly, as maintenance does.
pub(in crate::apply::identity) fn prune_now<K: OwnedKey>(
    tx: &mut impl Transaction,
    key: K,
) -> StorageResult<()> {
    tx.put(key.record_key(), Record::Pruned)
}
