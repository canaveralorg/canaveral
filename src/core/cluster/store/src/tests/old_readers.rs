//! The old-reader gate for recovery publication and maintenance activation.
//!
//! A store of a noninitial epoch, and replicated maintenance activations,
//! exist only at schema 56, `CNVSNP44` and `canaveral-store/32`. A binary
//! from before the gate checks each with the code pinned here: it refuses a
//! newer schema at open, accepts only its exact snapshot marker, and
//! negotiates only its own ALPN. So it fails closed instead of opening the
//! new epoch's store or dropping activation history it cannot represent.

use super::epoch::set_fixture_epoch;
use super::*;
use crate::format::{
    before_gate, ALPN, RAFT_FORMAT, SCHEMA_VERSION, SNAPSHOT_FORMAT, VM_DISPATCH_ALPN,
};
use std::io::{Read, Seek};

/// What a binary from before the gate does with a store's schema: the same
/// check as this build's, against its own newest schema.
fn earlier_binary_opens(version: u32) -> Result<(), OpenError> {
    database::require_supported_schema(version, before_gate::SCHEMA_VERSION)
}

/// What a binary from before the gate does with a snapshot or an offered
/// protocol: it accepts only its exact marker and its own ALPNs.
fn earlier_binary_installs(image: &[u8]) -> bool {
    image.starts_with(before_gate::SNAPSHOT_FORMAT.as_bytes())
}

fn earlier_binary_negotiates(offered: &[u8]) -> bool {
    offered == before_gate::ALPN || offered == before_gate::VM_DISPATCH_ALPN
}

#[test]
fn the_formats_change_together_at_the_old_reader_gate() {
    assert_eq!(SCHEMA_VERSION, before_gate::SCHEMA_VERSION + 1);
    assert_ne!(SNAPSHOT_FORMAT, before_gate::SNAPSHOT_FORMAT);
    assert_eq!(SNAPSHOT_FORMAT.len(), before_gate::SNAPSHOT_FORMAT.len());
    for offered in [ALPN, VM_DISPATCH_ALPN] {
        assert!(!earlier_binary_negotiates(offered));
    }
    // The Raft log entry encoding is unchanged; the schema alone refuses.
    assert_eq!(RAFT_FORMAT, 47);
    assert_eq!(
        earlier_binary_opens(SCHEMA_VERSION),
        Err(OpenError::NewerSchema {
            found: SCHEMA_VERSION,
            supported: before_gate::SCHEMA_VERSION,
        })
    );
}

/// Every store this build writes, including one that has moved to a new
/// epoch, is at the gated schema, and every image it builds carries the
/// gated marker. Earlier binaries refuse both before reading any state.
#[tokio::test]
async fn an_earlier_binary_refuses_a_store_and_snapshot_of_a_new_epoch() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let next = StoreMarker {
        epoch: 2,
        ..store.marker()
    };
    store.shutdown().await.unwrap();
    set_fixture_epoch(&path, 2, Some(2));
    let reopened = Database::open(path.clone(), OpenMode::Existing(next.into()), false).unwrap();
    let mut image = snapshot::build(&reopened).await.unwrap();
    reopened.close().await.unwrap();

    let version: u32 = Connection::open(&path)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert!(matches!(
        earlier_binary_opens(version),
        Err(OpenError::NewerSchema { .. })
    ));

    let mut bytes = Vec::new();
    image.snapshot.rewind().unwrap();
    image.snapshot.read_to_end(&mut bytes).unwrap();
    assert!(bytes.starts_with(SNAPSHOT_FORMAT.as_bytes()));
    assert!(!earlier_binary_installs(&bytes));
}
