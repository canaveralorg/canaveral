use super::*;
use crate::tests::fixture;
use std::io::Read;
use std::os::unix::fs::{symlink, MetadataExt};
use std::sync::atomic::{AtomicBool, Ordering};

mod transfers;

fn op(value: u64) -> OperationId {
    OperationId::new(value).unwrap()
}

fn gguf() -> Vec<u8> {
    let mut bytes = GGUF_V3.to_vec();
    bytes.extend(1u64.to_le_bytes()); // tensor count
    bytes.extend(0u64.to_le_bytes()); // metadata count
    bytes.extend(1u64.to_le_bytes()); // tensor name length
    bytes.push(b'x');
    bytes.extend(1u32.to_le_bytes()); // rank
    bytes.extend(1u64.to_le_bytes()); // dimension
    bytes.extend(0u32.to_le_bytes()); // F32
    bytes.extend(0u64.to_le_bytes()); // data offset
    bytes.resize(64, 0); // 32-byte alignment
    bytes.extend(1f32.to_le_bytes());
    bytes
}

fn revision(version: &str, bytes: &[u8]) -> Result<ModelRevision, Error> {
    ModelRevision::new(
        Uuid::from_u128(1),
        version,
        Digest::of(bytes),
        bytes.len() as u64,
    )
}

#[tokio::test]
async fn local_import_rejects_unpinned_unsupported_and_changed_files() {
    let (temp, root) = fixture();
    let cache = ModelCache::create(&root, Limits::default()).unwrap();
    let local = temp.path().join("input");
    let bytes = gguf();
    let model = revision("v1.2.3", &bytes).unwrap();
    let cancellation = Cancellation::default();
    for version in ["", "LATEST", "main", ">=1.2.0", "v1/*", "../v1"] {
        assert_eq!(revision(version, &bytes), Err(Error::Invalid));
    }

    let mut invalid = bytes.clone();
    invalid[4] = 2;
    let unsupported = revision("v1", &invalid).unwrap();
    std::fs::write(&local, &invalid).unwrap();
    assert_eq!(
        cache
            .import_local(&unsupported, &local, op(1), &cancellation)
            .await,
        Err(Error::Invalid)
    );

    let mut changed = bytes.clone();
    *changed.last_mut().unwrap() ^= 1;
    std::fs::write(&local, &changed).unwrap();
    assert_eq!(
        cache
            .import_local(&model, &local, op(1), &cancellation)
            .await,
        Err(Error::BadDigest)
    );

    std::fs::write(&local, &bytes[..bytes.len() - 1]).unwrap();
    assert_eq!(
        cache
            .import_local(&model, &local, op(1), &cancellation)
            .await,
        Err(Error::Truncated)
    );
    let link = temp.path().join("symlink");
    symlink(&local, &link).unwrap();
    assert_eq!(
        cache
            .import_local(&model, &link, op(1), &cancellation)
            .await,
        Err(Error::Origin)
    );
    assert!(cache.cache.inspect().unwrap().observations.is_empty());

    std::fs::write(&local, &bytes).unwrap();
    cache
        .import_local(&model, &local, op(1), &cancellation)
        .await
        .unwrap();
    std::fs::write(&local, &changed).unwrap();
    assert_eq!(
        cache
            .import_local(&model, &local, op(1), &cancellation)
            .await,
        Err(Error::BadDigest)
    );
}

#[tokio::test]
async fn model_staging_refuses_insufficient_disk_space_and_can_retry() {
    let (temp, root) = fixture();
    let limits = Limits {
        fetch_bytes: u64::MAX,
        total_bytes: u64::MAX,
        per_project: crate::ProjectLimits {
            total_bytes: u64::MAX,
            ..Default::default()
        },
        ..Default::default()
    };
    let cache = ModelCache::create(&root, limits).unwrap();
    let bytes = gguf();
    let model = revision("v1", &bytes).unwrap();
    let cancellation = Cancellation::default();
    let mount = fs::statvfs(&root).unwrap();
    // More than the filesystem can ever provide, even if other files disappear.
    let larger_than_disk = Revision {
        size: mount.f_blocks * mount.f_frsize + 1,
        ..model.bytes
    };
    assert_eq!(
        cache
            .cache
            .fetch_with_stage(
                model.image(),
                larger_than_disk,
                op(1),
                Arc::new(LocalOrigin(Mutex::new(None))),
                &cancellation,
                Stage::Preallocated(None),
            )
            .await,
        Err(Error::DiskFull)
    );
    let recovery = cache.cache.inspect().unwrap();
    assert!(recovery.projects.is_empty());
    assert!(recovery.observations.is_empty());
    drop(cache);

    let (cache, recovery) = ModelCache::open(&root, limits).unwrap();
    assert!(recovery.observations.is_empty());
    let size = model.size();
    let observed = Arc::new(AtomicBool::new(false));
    let observed_at_stage = Arc::clone(&observed);
    cache.cache.at_point("fetch-stage", move || {
        let stages: Vec<_> = std::fs::read_dir(root)
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| crate::disk::Disk::stage_nonce(&entry.file_name()).is_some())
            .collect();
        assert_eq!(stages.len(), 1);
        let metadata = stages[0].metadata().unwrap();
        assert_eq!(metadata.len(), size);
        assert!(metadata.blocks() * 512 >= size);
        observed_at_stage.store(true, Ordering::Relaxed);
    });
    let local = temp.path().join("input");
    std::fs::write(&local, &bytes).unwrap();
    cache
        .import_local(&model, &local, op(1), &cancellation)
        .await
        .unwrap();
    assert!(observed.load(Ordering::Relaxed), "staging hook did not run");
    assert_eq!(
        cache.cache.inspect().unwrap().observations[0].state,
        Classification::Verified
    );
}

#[tokio::test]
async fn model_bytes_are_shared_and_collection_respects_recovered_pins() {
    let (temp, root) = fixture();
    let cache = ModelCache::create(&root, Limits::default()).unwrap();
    let bytes = gguf();
    let local = temp.path().join("input");
    std::fs::write(&local, &bytes).unwrap();
    let model = revision("v1", &bytes).unwrap();
    let alias = revision("v2", &bytes).unwrap();
    assert_eq!(alias.version(), "v2");
    let cancellation = Cancellation::default();
    cache
        .import_local(&model, &local, op(1), &cancellation)
        .await
        .unwrap();
    cache
        .import_local(&alias, &local, op(2), &cancellation)
        .await
        .unwrap();
    let recovery = cache.cache.inspect().unwrap();
    assert_eq!(
        recovery.projects[&model.image().project].bytes,
        model.size()
    );
    assert_eq!(recovery.observations.len(), 1);
    assert_eq!(recovery.observations[0].state, Classification::Verified);

    let one = Uuid::from_u128(2);
    let two = Uuid::from_u128(3);
    let pin = cache.pin(&model, one, Exposure::Descriptor, op(3)).unwrap();
    let other = cache.pin(&alias, two, Exposure::Descriptor, op(4)).unwrap();
    let mut actual = Vec::new();
    pin.file().read_to_end(&mut actual).unwrap();
    assert_eq!(actual, bytes);
    drop((pin, other, cache));

    let (cache, _) = ModelCache::open(&root, Limits::default()).unwrap();
    let floors = Floors {
        position: op(1),
        referenced: Default::default(),
    };
    cache.unpin(&model, one, op(5)).unwrap();
    assert_eq!(cache.collect(&model, op(6), &floors), Err(Error::Pinned));
    cache.unpin(&alias, two, op(7)).unwrap();
    cache.collect(&model, op(8), &floors).unwrap();
    assert_eq!(
        cache
            .import_local(&model, &local, op(1), &cancellation)
            .await,
        Err(Error::Missing)
    );
}
