use super::*;
use crate::{fixtures::MemoryOrigin, tests::fixture, Classification, Floors, Limits};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Seek, SeekFrom};

const PROJECT: Uuid = Uuid::from_u128(42);
const MEDIA: &[u8] = b"install media fixture";
const CHANGED: &[u8] = b"INSTALL MEDIA FIXTURE";

fn op(value: u64) -> OperationId {
    OperationId::new(value).unwrap()
}

async fn import(cache: &Cache, file: File, operation: u64) -> Result<ImageId, Error> {
    cache
        .import_local_install_media(
            PROJECT,
            file,
            Digest::of(MEDIA),
            MEDIA.len() as u64,
            op(operation),
            &Cancellation::default(),
        )
        .await
}

#[tokio::test]
async fn local_install_media_requires_a_regular_file_with_exact_nonempty_bytes() {
    let (temp, root) = fixture();
    let cache = Cache::create(&root, Limits::default()).unwrap();
    let path = temp.path().join("input");

    for (bytes, error) in [
        (CHANGED, Error::BadDigest),
        (&MEDIA[..MEDIA.len() - 1], Error::Truncated),
        (b"install media fixture plus more", Error::Oversize),
    ] {
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            import(&cache, File::open(&path).unwrap(), 1).await,
            Err(error)
        );
    }
    assert_eq!(
        import(&cache, File::open(temp.path()).unwrap(), 1).await,
        Err(Error::Invalid)
    );
    fs::write(&path, MEDIA).unwrap();
    assert_eq!(
        cache
            .import_local_install_media(
                PROJECT,
                File::open(&path).unwrap(),
                Digest::of(b""),
                0,
                op(1),
                &Cancellation::default(),
            )
            .await,
        Err(Error::Invalid)
    );
    assert!(cache.inspect().unwrap().projects.is_empty());
}

#[tokio::test]
async fn local_install_media_checks_the_cache_limit_and_cancellation_before_import() {
    let (temp, root) = fixture();
    let cache = Cache::create(
        &root,
        Limits {
            fetch_bytes: MEDIA.len() as u64 - 1,
            ..Limits::default()
        },
    )
    .unwrap();
    let path = temp.path().join("input");
    fs::write(&path, MEDIA).unwrap();
    assert_eq!(
        import(&cache, File::open(&path).unwrap(), 1).await,
        Err(Error::Oversize)
    );
    let cancellation = Cancellation::default();
    cancellation.cancel();
    assert_eq!(
        cache
            .import_local_install_media(
                PROJECT,
                File::open(&path).unwrap(),
                Digest::of(MEDIA),
                MEDIA.len() as u64 - 1,
                op(1),
                &cancellation,
            )
            .await,
        Err(Error::Cancelled)
    );
    assert!(cache.inspect().unwrap().projects.is_empty());
}

#[tokio::test]
async fn local_install_media_rechecks_each_source_on_deduplication_and_replay() {
    let (temp, root) = fixture();
    let cache = Cache::create(&root, Limits::default()).unwrap();
    let path = temp.path().join("input");
    fs::write(&path, MEDIA).unwrap();
    let mut source = File::open(&path).unwrap();
    source.seek(SeekFrom::End(0)).unwrap();
    let id = import(&cache, source, 1).await.unwrap();
    assert_eq!(id, ImageId::new(PROJECT, Digest::of(MEDIA)).unwrap());
    assert_eq!(
        cache.lock().unwrap().journal.entries[0].revision.media,
        MediaKind::InstallMedia
    );

    fs::write(&path, CHANGED).unwrap();
    for operation in [1, 2] {
        assert_eq!(
            import(&cache, File::open(&path).unwrap(), operation).await,
            Err(Error::BadDigest)
        );
    }
    fs::write(&path, &MEDIA[..MEDIA.len() - 1]).unwrap();
    assert_eq!(
        import(&cache, File::open(&path).unwrap(), 1).await,
        Err(Error::Truncated)
    );
    assert_eq!(
        import(&cache, File::open(temp.path()).unwrap(), 2).await,
        Err(Error::Invalid)
    );
    assert_eq!(cache.inspect().unwrap().projects[&PROJECT].receipts, 1);
    fs::write(&path, MEDIA).unwrap();
    for operation in [1, 2] {
        assert_eq!(
            import(&cache, File::open(&path).unwrap(), operation).await,
            Ok(id)
        );
    }
    let inventory = cache.inspect().unwrap();
    assert_eq!(inventory.projects[&PROJECT].receipts, 2);
    assert_eq!(inventory.projects[&PROJECT].bytes, MEDIA.len() as u64);
    assert_eq!(inventory.observations.len(), 1);
    assert_eq!(inventory.observations[0].state, Classification::Verified);
}

#[tokio::test]
async fn local_install_media_replay_requires_a_current_verified_install_revision() {
    let (temp, root) = fixture();
    let cache = Cache::create(&root, Limits::default()).unwrap();
    let path = temp.path().join("input");
    fs::write(&path, MEDIA).unwrap();
    let id = import(&cache, File::open(&path).unwrap(), 1).await.unwrap();
    cache
        .collect(
            id,
            op(2),
            &Floors {
                position: op(1),
                referenced: Default::default(),
            },
        )
        .unwrap();
    assert_eq!(
        import(&cache, File::open(&path).unwrap(), 1).await,
        Err(Error::Missing)
    );

    cache
        .fetch(
            id,
            Revision {
                digest: id.digest,
                size: MEDIA.len() as u64,
                media: MediaKind::Opaque,
            },
            op(3),
            Arc::new(MemoryOrigin(BTreeMap::from([(id, MEDIA.to_vec())]))),
            &Cancellation::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        import(&cache, File::open(&path).unwrap(), 1).await,
        Err(Error::OperationConflict)
    );
}
