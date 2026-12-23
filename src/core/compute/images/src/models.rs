//! Local model files backed by a dedicated image cache root.

use crate::{
    cache::Stage, Cache, Cancellation, Classification, Digest, Error, Exposure, Floors, ImageId,
    Limits, MediaKind, OperationId, Origin, OriginStream, Pin, Recovery, Revision,
};
use rustix::fs::{self, Mode, OFlags};
use sha2::{Digest as _, Sha256};
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::watch;
use uuid::Uuid;

mod transfer;
use transfer::ResumingOrigin;
pub use transfer::{ModelSource, ModelSourceResponse};

const GGUF_V3: [u8; 8] = *b"GGUF\x03\0\0\0";
const HEADER_BYTES: u64 = 24;

/// Metadata supplied by the caller for one exact local release. The published
/// checksum is the immutable byte identity and the release label is for callers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelRevision {
    version: String,
    image: ImageId,
    bytes: Revision,
}

impl ModelRevision {
    pub fn new(project: Uuid, version: &str, digest: Digest, size: u64) -> Result<Self, Error> {
        if size <= HEADER_BYTES
            || version.len() > 128
            || !version.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-+".contains(&byte))
            || ["latest", "main", "master", "head"]
                .iter()
                .any(|alias| version.eq_ignore_ascii_case(alias))
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            version: version.into(),
            image: ImageId::new(project, digest)?,
            bytes: Revision {
                digest,
                size,
                media: MediaKind::Opaque,
            },
        })
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn image(&self) -> ImageId {
        self.image
    }

    pub fn size(&self) -> u64 {
        self.bytes.size
    }
}

#[derive(Clone)]
pub struct ModelCache {
    cache: Cache,
    fetch_bytes: u64,
}

impl ModelCache {
    /// Initialize an empty private directory reserved for model files.
    pub fn create(path: &Path, limits: Limits) -> Result<Self, Error> {
        Ok(Self {
            cache: Cache::create(path, limits)?,
            fetch_bytes: limits.fetch_bytes,
        })
    }

    /// Reopen a model directory and reconcile its cache journal.
    pub fn open(path: &Path, limits: Limits) -> Result<(Self, Recovery), Error> {
        let (cache, recovery) = Cache::open(path, limits)?;
        Ok((
            Self {
                cache,
                fetch_bytes: limits.fetch_bytes,
            },
            recovery,
        ))
    }

    /// Import a regular local GGUF v3 file. The caller supplies the published
    /// size and checksum. The runtime remains responsible for tensor parsing.
    pub async fn import_local(
        &self,
        model: &ModelRevision,
        source: &Path,
        op: OperationId,
        cancellation: &Cancellation,
    ) -> Result<(), Error> {
        if model.size() > self.fetch_bytes {
            return Err(Error::Oversize);
        }
        let revision = model.bytes;
        let file = verify_source(source, revision, cancellation).await?;

        // Verify the source even on deduplication hits. On a miss, the cache
        // hashes the same open file again as it stages and publishes the bytes.
        self.cache
            .fetch_with_stage(
                model.image(),
                revision,
                op,
                Arc::new(LocalOrigin(Mutex::new(Some(file)))),
                cancellation,
                Stage::Preallocated(None),
            )
            .await?;
        self.verify_cached(model.image()).await
    }

    /// Fetch one pinned model through a trusted, range-capable source. Use a
    /// fresh progress sender for each call. Success means verified publication
    /// or verified reuse, even if progress had already reached the byte count.
    pub async fn acquire_from<S: ModelSource>(
        &self,
        model: &ModelRevision,
        source: S,
        op: OperationId,
        cancellation: &Cancellation,
        progress: &watch::Sender<u64>,
    ) -> Result<(), Error> {
        progress.send_replace(0);
        self.cache
            .fetch_with_stage(
                model.image(),
                model.bytes,
                op,
                Arc::new(ResumingOrigin {
                    model: model.clone(),
                    source: Arc::new(source),
                }),
                cancellation,
                Stage::Preallocated(Some(progress)),
            )
            .await?;
        self.verify_cached(model.image()).await?;
        progress.send_replace(model.size());
        Ok(())
    }

    async fn verify_cached(&self, image: ImageId) -> Result<(), Error> {
        let cache = self.cache.clone();
        // A replayed fetch receipt can outlive the file. Reuse an up-to-date
        // verification stamp and scrub only if the cache cannot verify it.
        tokio::task::spawn_blocking(move || {
            if cache
                .inspect()?
                .observations
                .iter()
                .any(|entry| entry.image == Some(image) && entry.state == Classification::Verified)
            {
                return Ok(());
            }
            cache.scrub(image)
        })
        .await
        .map_err(|_| Error::Io)?
    }

    pub fn pin(
        &self,
        model: &ModelRevision,
        execution: Uuid,
        exposure: Exposure,
        op: OperationId,
    ) -> Result<Pin, Error> {
        self.cache.pin(model.image(), execution, exposure, op)
    }

    pub fn unpin(
        &self,
        model: &ModelRevision,
        execution: Uuid,
        op: OperationId,
    ) -> Result<(), Error> {
        self.cache.unpin(model.image(), execution, op)
    }

    pub fn retire(&self, project: Uuid, through: OperationId) -> Result<(), Error> {
        self.cache.retire(project, through)
    }

    pub fn collect(
        &self,
        model: &ModelRevision,
        op: OperationId,
        floors: &Floors,
    ) -> Result<(), Error> {
        self.cache.collect(model.image(), op, floors)
    }
}

async fn verify_source(
    path: &Path,
    expected: Revision,
    cancellation: &Cancellation,
) -> Result<tokio::fs::File, Error> {
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let path = path.to_owned();
    let file = tokio::task::spawn_blocking(move || {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        fs::open(path, flags, Mode::empty())
            .map(File::from)
            .map_err(|_| Error::Origin)
    })
    .await
    .map_err(|_| Error::Io)??;
    let mut file = tokio::fs::File::from_std(file);
    let meta = file.metadata().await?;
    if !meta.is_file() {
        return Err(Error::Invalid);
    }
    match meta.len().cmp(&expected.size) {
        std::cmp::Ordering::Less => return Err(Error::Truncated),
        std::cmp::Ordering::Greater => return Err(Error::Oversize),
        std::cmp::Ordering::Equal => {}
    }
    let mut prefix = [0; GGUF_V3.len()];
    file.read_exact(&mut prefix).await?;
    if prefix != GGUF_V3 {
        return Err(Error::Invalid);
    }

    let mut sha = Sha256::new();
    sha.update(prefix);
    let mut remaining = expected.size - prefix.len() as u64;
    let mut buffer = vec![0; 64 * 1024];
    while remaining > 0 {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let count = buffer.len().min(remaining.try_into().unwrap_or(usize::MAX));
        let read = file.read(&mut buffer[..count]).await?;
        if read == 0 {
            return Err(Error::Truncated);
        }
        sha.update(&buffer[..read]);
        remaining -= read as u64;
    }
    if file.read(&mut prefix[..1]).await? != 0 {
        return Err(Error::Oversize);
    }
    if Digest(sha.finalize().into()) != expected.digest {
        return Err(Error::BadDigest);
    }
    file.rewind().await?;
    Ok(file)
}

struct LocalOrigin(Mutex<Option<tokio::fs::File>>);

impl Origin for LocalOrigin {
    async fn open(&self, _: ImageId, _: Revision) -> Result<OriginStream, Error> {
        let file = self.0.lock().unwrap().take().ok_or(Error::Origin)?;
        Ok(Box::new(file))
    }
}

#[cfg(test)]
mod tests;
