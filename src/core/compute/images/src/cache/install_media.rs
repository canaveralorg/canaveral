use super::{stamp, Cache, CHUNK};
use crate::{
    Cancellation, Digest, Error, ImageId, MediaKind, OperationId, Origin, OriginStream, Revision,
};
use sha2::{Digest as _, Sha256};
use std::cmp::Ordering;
use std::fs::File;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use uuid::Uuid;

impl Cache {
    /// Import an already-open regular local file using the caller's exact byte pin.
    /// The caller opens the trusted input and gives this operation its file cursor.
    pub async fn import_local_install_media(
        &self,
        project: Uuid,
        source: File,
        digest: Digest,
        size: u64,
        operation: OperationId,
        cancellation: &Cancellation,
    ) -> Result<ImageId, Error> {
        let id = ImageId::new(project, digest)?;
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if size == 0 || !source.metadata()?.is_file() {
            return Err(Error::Invalid);
        }
        if size > self.0.limits.fetch_bytes {
            return Err(Error::Oversize);
        }
        let expected = Revision {
            digest,
            size,
            media: MediaKind::InstallMedia,
        };
        let before = stamp(&source)?;
        match before.len.cmp(&size) {
            Ordering::Less => return Err(Error::Truncated),
            Ordering::Greater => return Err(Error::Oversize),
            Ordering::Equal => {}
        }

        // A shared fetch or an old receipt can skip opening the origin. Read
        // this caller's input before admitting the operation in every case.
        let mut file = tokio::fs::File::from_std(source.try_clone()?);
        tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(Error::Cancelled),
            result = tokio::time::timeout(self.0.limits.fetch_time, verify_source(&mut file, expected)) => {
                result.map_err(|_| Error::TimedOut)??;
            }
        }
        if stamp(&source)? != before {
            return Err(Error::Origin);
        }
        self.fetch(
            id,
            expected,
            operation,
            Arc::new(LocalOrigin(Mutex::new(Some(file)))),
            cancellation,
        )
        .await?;

        // A successful receipt can outlive collection. Check the current
        // verified entry and its media kind while the cache holds it open.
        let cache = self.clone();
        tokio::task::spawn_blocking(move || {
            let (state, _file) = cache.open_for_use(cache.lock()?, id, false)?;
            let current = state
                .journal
                .entries
                .iter()
                .find(|entry| entry.id == id)
                .ok_or(Error::Missing)?;
            if current.revision != expected {
                return Err(Error::OperationConflict);
            }
            drop(state);
            if stamp(&source)? != before {
                return Err(Error::Origin);
            }
            Ok(id)
        })
        .await
        .map_err(|_| Error::Io)?
    }
}

async fn verify_source(file: &mut tokio::fs::File, expected: Revision) -> Result<(), Error> {
    file.rewind().await?;
    let mut remaining = expected.size;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    loop {
        let limit = remaining.saturating_add(1).min(CHUNK as u64) as usize;
        let read = file.read(&mut buffer[..limit]).await?;
        if read == 0 {
            break;
        }
        remaining = remaining.checked_sub(read as u64).ok_or(Error::Oversize)?;
        hash.update(&buffer[..read]);
    }
    if remaining != 0 {
        return Err(Error::Truncated);
    }
    if Digest(hash.finalize().into()) != expected.digest {
        return Err(Error::BadDigest);
    }
    file.rewind().await?;
    Ok(())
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
