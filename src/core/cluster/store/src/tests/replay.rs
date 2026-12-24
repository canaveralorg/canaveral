//! First-release replay and format goldens for the SQLite store.
//!
//! The journal and its transcript come from
//! `canaveral_domain::testing::journal`; the memory store records the
//! transcript golden. The record, snapshot and Raft log goldens beside this
//! file are this store's persistent formats for that journal. The
//! first-release goldens are frozen at v0.10.0-rc.1. The recovery-format
//! snapshot records the expected result of upgrading the frozen image.

use super::*;
use crate::{raft::Payload, snapshot, SnapshotLimits};
use canaveral_domain::testing::journal::{
    self, check_golden, first_release_journal, load_transcript, read_first_release_state,
    record_transcript, replay_first_release_journal, Transcript,
};
use std::io::{Read, Seek};

/// Formats recorded by the frozen first-release goldens.
const SCHEMA: u32 = 50;
const RAFT: u32 = 47;
const SNAPSHOT: &str = "CNVSNP42";

/// The first-release snapshot must stay small enough to review and to keep
/// in the repository.
const SNAPSHOT_LIMIT: usize = 256 * 1024;

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/tests")
        .join(name)
}

fn options() -> OpenOptions {
    OpenOptions {
        installation_id: Some(journal::INSTALLATION_ID),
        node_id: Some(journal::NODE_ID),
    }
}

/// Logs commands as the first release did, without the project rule that
/// entries name from schema 58 on. The log and snapshot goldens depend on it:
/// a snapshot holds the digest of its last entry.
struct FirstRelease<'a>(&'a SqliteStore);

impl Store for FirstRelease<'_> {
    async fn ephemeral_clock_available(&self) -> StorageResult<bool> {
        self.0.ephemeral_clock_available().await
    }

    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        self.0
            .raft
            .client_write(project_roles::earlier_entry(command))
            .await
            .map_err(|_| StoreError::Unavailable)?
            .data
            .ok_or(StoreError::Corrupt)
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        self.0.read(query).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.0.changes(scope, cursor).await
    }
}

/// A store created with the journal's identity and the whole journal
/// applied, with the transcript it recorded.
async fn first_release_store(path: &Path) -> (SqliteStore, Transcript) {
    let store = SqliteStore::create(path, options()).await.unwrap();
    let transcript = record_transcript(&FirstRelease(&store), &first_release_journal()).await;
    (store, transcript)
}

async fn change_bounds(store: &SqliteStore) -> (Cursor, Cursor) {
    store
        .database
        .snapshot(|rows| rows.change_bounds())
        .await
        .unwrap()
}

#[test]
fn golden_formats_are_the_first_release_formats() {
    assert_eq!(crate::format::SCHEMA_VERSION, SCHEMA + 9);
    assert_eq!(crate::format::RAFT_FORMAT, RAFT);
    assert_eq!(crate::format::SNAPSHOT_FORMAT, "CNVSNP47");
    assert_eq!(crate::format::FRAME_MAGIC, b"CNVV");
    assert_eq!(crate::format::ALPN, b"canaveral-store/35");
}

/// The SQLite store reaches the memory store's transcript, keeps its state
/// across a restart, and answers every re-proposed command with the golden
/// replay outcome without appending a change.
#[tokio::test]
async fn sqlite_store_matches_the_first_release_transcript_across_restart() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.db");
    let golden = load_transcript();
    let (store, transcript) = first_release_store(&path).await;
    assert_eq!(transcript, golden);
    let bounds = change_bounds(&store).await;
    store.shutdown().await.unwrap();

    let store = SqliteStore::open(&path, options()).await.unwrap();
    assert_eq!(change_bounds(&store).await, bounds);
    assert_eq!(read_first_release_state(&store).await, golden.state);
    let journal = first_release_journal();
    let replays = replay_first_release_journal(&store, &journal).await;
    for (index, (replay, expected)) in replays.iter().zip(&golden.replays).enumerate() {
        assert_eq!(replay, expected, "step {index} replay after restart");
    }
    assert_eq!(replays.len(), golden.replays.len());
    assert_eq!(change_bounds(&store).await, bounds);
    assert_eq!(read_first_release_state(&store).await, golden.state);
    store.shutdown().await.unwrap();
}

/// The change bounds, then the records table sorted by line and the changes
/// table in cursor order, one JSON line per row carrying the stored
/// encodings verbatim.
async fn table_lines(store: &SqliteStore) -> Vec<u8> {
    let lines = store
        .database
        .run(|handle| {
            let mut records_lines = Vec::new();
            let mut records = handle
                .connection
                .prepare("SELECT key, data FROM records")
                .map_err(database::sql_error)?;
            let mut rows = records.query([]).map_err(database::sql_error)?;
            while let Some(row) = rows.next().map_err(database::sql_error)? {
                let key: Vec<u8> = row.get(0).map_err(database::sql_error)?;
                let data: Vec<u8> = row.get(1).map_err(database::sql_error)?;
                database::decode::<RecordKey>(&key)?;
                database::decode::<Record>(&data)?;
                let mut line = br#"{"table":"records","key":"#.to_vec();
                line.extend_from_slice(&key);
                line.extend_from_slice(br#","value":"#);
                line.extend_from_slice(&data);
                line.push(b'}');
                records_lines.push(line);
            }
            records_lines.sort();
            let mut change_lines = Vec::new();
            let mut changes = handle
                .connection
                .prepare("SELECT cursor, data FROM changes ORDER BY cursor")
                .map_err(database::sql_error)?;
            let mut rows = changes.query([]).map_err(database::sql_error)?;
            while let Some(row) = rows.next().map_err(database::sql_error)? {
                let cursor: i64 = row.get(0).map_err(database::sql_error)?;
                let data: Vec<u8> = row.get(1).map_err(database::sql_error)?;
                database::decode::<canaveral_domain::ChangeRecord>(&data)?;
                let mut line =
                    format!(r#"{{"table":"changes","cursor":{cursor},"value":"#).into_bytes();
                line.extend_from_slice(&data);
                line.push(b'}');
                change_lines.push(line);
            }
            let (floor, latest): (i64, i64) = handle
                .connection
                .query_row(
                    "SELECT floor, latest FROM change_bounds WHERE singleton = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(database::sql_error)?;
            let mut out =
                vec![
                    format!(r#"{{"table":"change_bounds","floor":{floor},"latest":{latest}}}"#)
                        .into_bytes(),
                ];
            out.extend(records_lines);
            out.extend(change_lines);
            Ok(out)
        })
        .await
        .unwrap();
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(&line);
        out.push(b'\n');
    }
    out
}

#[tokio::test]
async fn first_release_records_are_stable() {
    let directory = tempdir().unwrap();
    let (store, _) = first_release_store(&directory.path().join("store.db")).await;
    let lines = table_lines(&store).await;
    for line in lines
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        serde_json::from_slice::<serde_json::Value>(line).expect("each row is a JSON line");
    }
    check_golden(&golden("first-release-records.jsonl"), &lines);
    store.shutdown().await.unwrap();
}

// CRC-64/ECMA-182, as the snapshot footer computes it, so a test can build
// an image whose only defect is the one under test.
fn crc64(bytes: &[u8]) -> u64 {
    let mut crc = 0_u64;
    for byte in bytes {
        let mut value = ((crc >> 56) as u8 ^ byte) as u64;
        value <<= 56;
        for _ in 0..8 {
            value = if value >> 63 != 0 {
                (value << 1) ^ 0x42F0_E1EB_A9EA_3693
            } else {
                value << 1
            };
        }
        crc = (crc << 8) ^ value;
    }
    crc
}

/// Opening reseals a stored snapshot under the current marker, in the same
/// transaction as the schema: the 0.10.0-rc.1 image at schema 52 and the
/// same body under `CNVSNP43` at schema 55, `CNVSNP44` at schema 56 and
/// `CNVSNP45` at schema 57 and `CNVSNP46` at schema 58.
#[tokio::test]
async fn schema_upgrade_reseals_the_first_release_snapshot() {
    let legacy = fs::read(golden("first-release.snapshot")).unwrap();
    assert_eq!(&legacy[..8], SNAPSHOT.as_bytes());
    let mut before_gate = legacy[..legacy.len() - 16].to_vec();
    before_gate[..8].copy_from_slice(crate::format::before_gate::SNAPSHOT_FORMAT.as_bytes());
    let mut sealed_before_gate = Vec::new();
    sealed(&before_gate)
        .read_to_end(&mut sealed_before_gate)
        .unwrap();
    let prior = fs::read(golden("recovery-format.snapshot")).unwrap();
    let [sealed_schema_55, sealed_schema_56, sealed_schema_58] =
        [b"CNVSNP43", b"CNVSNP44", b"CNVSNP46"].map(|magic| {
            let mut body = prior[..prior.len() - 16].to_vec();
            body[..8].copy_from_slice(magic);
            let mut image = Vec::new();
            sealed(&body).read_to_end(&mut image).unwrap();
            image
        });
    for (schema, dropped, image) in [
        (
            52,
            "DROP TABLE recovery_approval; DROP TABLE recovery_approval_refusal;
             DROP TABLE recovery_public_key;
             DROP TABLE recovery_seed_chunks;",
            &legacy,
        ),
        (55, "", &sealed_schema_55),
        (56, "", &sealed_schema_56),
        (
            crate::format::before_gate::SCHEMA_VERSION,
            "",
            &sealed_before_gate,
        ),
        (58, "", &sealed_schema_58),
    ] {
        let directory = tempdir().unwrap();
        let path = directory.path().join("store.db");
        let (store, _) = first_release_store(&path).await;
        snapshot::build(&store.database).await.unwrap();
        store.shutdown().await.unwrap();

        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(&format!(
            "{dropped} DELETE FROM snapshot_chunks; PRAGMA user_version = {schema};"
        ))
        .unwrap();
        for (position, chunk) in image.chunks(64 * 1024).enumerate() {
            db.execute(
                "INSERT INTO snapshot_chunks (position, data) VALUES (?1, ?2)",
                rusqlite::params![i64::try_from(position).unwrap(), chunk],
            )
            .unwrap();
        }
        drop(db);

        let reopened = SqliteStore::open(&path, options()).await.unwrap();
        let mut snapshot = snapshot::current(&reopened.database)
            .await
            .unwrap()
            .unwrap();
        let mut migrated = Vec::new();
        snapshot.snapshot.read_to_end(&mut migrated).unwrap();
        let mut current = prior[..prior.len() - 16].to_vec();
        current[..8].copy_from_slice(crate::format::SNAPSHOT_FORMAT.as_bytes());
        let mut expected = Vec::new();
        sealed(&current).read_to_end(&mut expected).unwrap();
        assert_eq!(migrated, expected, "schema {schema}");
        reopened.shutdown().await.unwrap();
        let version: u32 = rusqlite::Connection::open(&path)
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, crate::format::SCHEMA_VERSION);
    }
}

/// `body` with a valid length and checksum footer.
fn sealed(body: &[u8]) -> fs::File {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(body).unwrap();
    file.write_all(&(body.len() as u64 + 16).to_be_bytes())
        .unwrap();
    file.write_all(&crc64(body).to_be_bytes()).unwrap();
    file.rewind().unwrap();
    file
}

fn refusal(mut image: fs::File, marker: StoreMarker) -> String {
    snapshot::validate(&mut image, marker, SnapshotLimits::default())
        .err()
        .expect("malformed snapshot accepted")
        .to_string()
}

#[tokio::test]
async fn first_release_snapshot_is_byte_stable() {
    let directory = tempdir().unwrap();
    let (store, _) = first_release_store(&directory.path().join("store.db")).await;
    let marker = store.marker();
    let mut image = snapshot::build(&store.database).await.unwrap();
    store.shutdown().await.unwrap();
    let mut bytes = Vec::new();
    image.snapshot.rewind().unwrap();
    image.snapshot.read_to_end(&mut bytes).unwrap();
    assert!(
        bytes.len() < SNAPSHOT_LIMIT,
        "the first-release snapshot is {} bytes",
        bytes.len()
    );
    assert_eq!(&bytes[..8], crate::format::SNAPSHOT_FORMAT.as_bytes());
    let previous = fs::read(golden("recovery-format.snapshot")).unwrap();
    let mut body = previous[..previous.len() - 16].to_vec();
    body[..8].copy_from_slice(crate::format::SNAPSHOT_FORMAT.as_bytes());
    let mut golden = Vec::new();
    sealed(&body).read_to_end(&mut golden).unwrap();
    assert_eq!(bytes, golden);

    // The reframed golden is a valid image for its installation.
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&golden).unwrap();
    file.rewind().unwrap();
    snapshot::validate(&mut file, marker, SnapshotLimits::default()).unwrap();
    let body = &golden[..golden.len() - 16];
    assert_eq!(crc64(body).to_be_bytes(), golden[golden.len() - 8..]);

    // Wrong magic, under a valid checksum.
    let mut foreign = body.to_vec();
    foreign[..8].copy_from_slice(b"XXXXXXXX");
    assert_eq!(
        refusal(sealed(&foreign), marker),
        "unsupported snapshot format"
    );
    // Older snapshot formats are refused by their magic alone.
    for older in [
        b"CNVSNP43",
        b"CNVSNP44",
        b"CNVSNP45",
        b"CNVSNP46",
        b"CNVSNP42",
        b"CNVSNP41",
        b"CNVSNP40",
        b"CNVSNP27",
    ] {
        let mut legacy = body.to_vec();
        legacy[..8].copy_from_slice(older);
        assert_eq!(
            refusal(sealed(&legacy), marker),
            "unsupported snapshot format"
        );
    }
    // An image from an older Raft format under the current magic.
    let mut current = snapshot::SnapshotFile::from(sealed(body));
    let older_raft = snapshot::rewrite_test_header(&mut current, marker, |header| {
        header["raft_format"] = serde_json::json!(RAFT - 1);
    });
    assert_eq!(
        refusal(older_raft, marker),
        "incompatible snapshot store format"
    );
    // Truncation breaks the footer.
    let mut cut = tempfile::tempfile().unwrap();
    cut.write_all(&golden[..golden.len() - 1]).unwrap();
    assert_eq!(refusal(cut, marker), "snapshot length or checksum mismatch");
    // Truncation inside the row frames, resealed, is still refused.
    let truncated = refusal(sealed(&body[..body.len() / 2]), marker);
    assert!(
        truncated.contains("snapshot"),
        "unexpected refusal {truncated}"
    );
    // So is an image too short to carry a footer.
    assert_eq!(refusal(sealed(b""), marker), "invalid snapshot size");
    // And one for another installation.
    let foreign_marker = StoreMarker {
        installation_id: Uuid::from_u128(0xFFFF),
        ..marker
    };
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&golden).unwrap();
    assert_eq!(
        refusal(file, foreign_marker),
        "snapshot belongs to another installation or epoch"
    );
}

/// The first blank, membership and normal entries of the journal's Raft log,
/// stored bytes verbatim.
#[tokio::test]
async fn first_release_raft_log_entry_is_byte_stable() {
    let directory = tempdir().unwrap();
    let (store, _) = first_release_store(&directory.path().join("store.db")).await;
    let entries: Vec<Vec<u8>> = store
        .database
        .run(|handle| {
            let mut statement = handle
                .connection
                .prepare("SELECT entry FROM raft_log ORDER BY position")
                .map_err(database::sql_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, Vec<u8>>(0))
                .map_err(database::sql_error)?;
            rows.map(|row| row.map_err(database::sql_error))
                .collect::<StorageResult<Vec<_>>>()
        })
        .await
        .unwrap();
    store.shutdown().await.unwrap();
    let first = |kind: &str| {
        entries
            .iter()
            .find(|bytes| {
                let entry: crate::raft::Entry = database::decode(bytes).unwrap();
                matches!(
                    (kind, &entry.payload),
                    ("blank", Payload::Blank)
                        | ("membership", Payload::Membership(_))
                        | ("normal", Payload::Normal(_))
                )
            })
            .unwrap_or_else(|| panic!("the journal log has no {kind} entry"))
            .clone()
    };
    let mut golden_bytes = b"{".to_vec();
    for (index, kind) in ["blank", "membership", "normal"].into_iter().enumerate() {
        let bytes = first(kind);
        // Each entry decodes and encodes back to its stored bytes.
        let entry: crate::raft::Entry = database::decode(&bytes).unwrap();
        assert_eq!(database::encode(&entry).unwrap(), bytes, "{kind} entry");
        if index > 0 {
            golden_bytes.push(b',');
        }
        golden_bytes.extend_from_slice(format!("\n  \"{kind}\": ").as_bytes());
        golden_bytes.extend_from_slice(&bytes);
    }
    golden_bytes.extend_from_slice(b"\n}\n");
    serde_json::from_slice::<serde_json::Value>(&golden_bytes).unwrap();
    check_golden(&golden("first-release-log.json"), &golden_bytes);
}
